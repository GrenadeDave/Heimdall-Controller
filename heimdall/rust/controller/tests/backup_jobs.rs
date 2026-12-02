use heimdall_authority::ClusterId;
use heimdall_controller::AuthorityStore;
use heimdall_controller::backup_jobs::{
    BackupJobStore, JobError, JobRequest, LEASE_MS, MAX_ATTEMPTS,
};
use heimdall_controller::cleanup::CleanupPolicy;
use heimdall_controller::cleanup_jobs::CleanupJobSet;
use heimdall_controller::cleanup_observation::CleanupObservation;
use heimdall_controller::commands::store::CommandStore;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::num::NonZeroU128;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

const T0: u64 = 1_760_200_000_000;
static NEXT: AtomicU32 = AtomicU32::new(0);

struct Lab(PathBuf);

impl Lab {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "heimdall-backup-jobs-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        drop(
            AuthorityStore::open(
                &path.join("authority.db"),
                ClusterId(NonZeroU128::new(1).unwrap()),
            )
            .unwrap(),
        );
        Self(path)
    }

    fn db(&self) -> PathBuf {
        self.0.join("authority.db")
    }

    fn store(&self) -> BackupJobStore {
        BackupJobStore::open(&self.db()).unwrap()
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn fixture(name: &str) -> String {
    std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../verification/fixtures")
            .join(name),
    )
    .unwrap()
}

fn policy(archive_first: bool) -> CleanupPolicy {
    let mut policy: Value =
        serde_json::from_str(&fixture("cleanup-policy.f19-live-all.v1.json")).unwrap();
    policy["archiveBeforeRemoval"] = json!(archive_first);
    serde_json::from_value(policy).unwrap()
}

fn request(value: Value) -> JobRequest {
    serde_json::from_value(value).unwrap()
}

fn capture(node: &str) -> JobRequest {
    request(json!({"kind": "capture", "node": node, "entityId": "84844223111426725"}))
}

#[test]
fn requests_are_validated_before_queueing() {
    let lab = Lab::new("validate");
    let mut store = lab.store();
    for (bad, why) in [
        (
            json!({"kind": "capture", "node": "Bad Node", "entityId": "1"}),
            "node",
        ),
        (
            json!({"kind": "capture", "node": "alpha", "entityId": "12x"}),
            "entityId",
        ),
        (
            json!({"kind": "capture", "node": "alpha", "entityId": "1", "linkType": "Glue"}),
            "linkType",
        ),
        (
            json!({"kind": "restore", "node": "alpha", "archiveId": "../x"}),
            "archiveId",
        ),
        (
            json!({"kind": "restore", "node": "alpha", "archiveId": "a", "placement": "near-player"}),
            "player",
        ),
        (
            json!({"kind": "restore", "node": "alpha", "archiveId": "a", "placement": "teleport"}),
            "placement",
        ),
        (
            json!({"kind": "restore", "node": "alpha", "archiveId": "a", "placement": "near-position"}),
            "position",
        ),
    ] {
        match store.create(&request(bad), "operator", None, T0) {
            Err(JobError::Invalid(field)) => assert_eq!(field, why),
            other => panic!("{why}: {other:?}"),
        }
    }
    let apply_without_archive = JobRequest::Cleanup {
        node: "alpha".into(),
        policy: policy(false),
        mode: "apply".into(),
        max_removals: None,
        run_id: None,
    };
    assert!(matches!(
        store.create(&apply_without_archive, "operator", None, T0),
        Err(JobError::ArchiveFirstRequired)
    ));
    for cap in [0, 51] {
        let job = JobRequest::Cleanup {
            node: "alpha".into(),
            policy: policy(true),
            mode: "apply".into(),
            max_removals: Some(cap),
            run_id: None,
        };
        assert!(matches!(
            store.create(&job, "operator", None, T0),
            Err(JobError::Invalid("maxRemovals"))
        ));
    }
    // A dry run does not need archive-first.
    let dry = JobRequest::Cleanup {
        node: "alpha".into(),
        policy: policy(false),
        mode: "dry-run".into(),
        max_removals: None,
        run_id: None,
    };
    assert!(store.create(&dry, "operator", None, T0).is_ok());
}

#[test]
fn idempotency_key_replays_the_same_job_and_refuses_a_different_one() {
    let lab = Lab::new("idempotent");
    let mut store = lab.store();
    let (first, replayed) = store
        .create(&capture("alpha"), "operator", Some("k-1"), T0)
        .unwrap();
    assert!(!replayed);
    assert_eq!(first.state, "queued");
    assert_eq!(first.job_id.len(), 36);
    let (again, replayed) = store
        .create(&capture("alpha"), "operator", Some("k-1"), T0 + 5)
        .unwrap();
    assert!(replayed);
    assert_eq!(again.job_id, first.job_id);
    assert!(matches!(
        store.create(&capture("beta"), "operator", Some("k-1"), T0),
        Err(JobError::IdempotencyConflict)
    ));
}

#[test]
fn claims_are_per_node_leased_and_retried_then_failed() {
    let lab = Lab::new("claim");
    let mut store = lab.store();
    let (job, _) = store
        .create(&capture("alpha"), "operator", None, T0)
        .unwrap();
    assert!(
        store.claim("beta", "s-beta", T0).unwrap().is_none(),
        "another node never sees it"
    );
    let claimed = store.claim("alpha", "s1", T0 + 1).unwrap().unwrap();
    assert_eq!(claimed.job_id, job.job_id);
    assert_eq!(claimed.state, "claimed");
    assert_eq!(claimed.lease_until_unix_ms, Some(T0 + 1 + LEASE_MS));
    assert!(
        store.claim("alpha", "s1", T0 + 2).unwrap().is_none(),
        "one claim at a time"
    );

    // The lease runs out: the job comes back, up to MAX_ATTEMPTS, then fails.
    let mut now = T0 + 1;
    for attempt in 2..=MAX_ATTEMPTS {
        now += LEASE_MS + 1;
        let again = store.claim("alpha", "s2", now).unwrap().unwrap();
        assert_eq!(again.attempts, attempt);
    }
    now += LEASE_MS + 1;
    assert!(store.claim("alpha", "s3", now).unwrap().is_none());
    let failed = store.get(&job.job_id).unwrap();
    assert_eq!(failed.state, "failed");
    assert_eq!(failed.outcome.as_deref(), Some("lease-expired"));
}

#[test]
fn only_the_claiming_session_reports_and_a_replay_is_accepted() {
    let lab = Lab::new("complete");
    let mut store = lab.store();
    let (job, _) = store
        .create(&capture("alpha"), "operator", None, T0)
        .unwrap();
    store.claim("alpha", "s1", T0).unwrap();
    let result = json!({"archiveId": "j-1", "verified": true});
    assert!(matches!(
        store.complete(&job.job_id, "s-other", true, "captured", &result, T0 + 1),
        Err(JobError::NotClaimedBySession)
    ));
    let (done, replayed) = store
        .complete(&job.job_id, "s1", true, "captured", &result, T0 + 2)
        .unwrap();
    assert!(!replayed);
    assert_eq!(done.state, "succeeded");
    assert_eq!(done.result, Some(result.clone()));
    let (_, replayed) = store
        .complete(&job.job_id, "s1", true, "captured", &result, T0 + 3)
        .unwrap();
    assert!(replayed);
    assert!(
        store
            .complete(&job.job_id, "s1", false, "other", &result, T0 + 4)
            .is_err()
    );
    // Cancel only works while queued.
    assert!(matches!(
        store.cancel(&job.job_id, T0 + 5),
        Err(JobError::NotCancellable)
    ));
    let (queued, _) = store
        .create(&capture("alpha"), "operator", None, T0)
        .unwrap();
    assert_eq!(
        store.cancel(&queued.job_id, T0 + 6).unwrap().state,
        "cancelled"
    );
}

fn observation(manifests: bool, archives: &[(&str, &str)]) -> CleanupObservation {
    let mut value: Value = serde_json::from_str(
        fixture("cleanup-observation.f20.v1.json").trim_start_matches('\u{feff}'),
    )
    .unwrap();
    if manifests {
        for group in value["snapshot"]["gridGroups"].as_array_mut().unwrap() {
            let id = group["id"].as_str().unwrap().to_owned();
            group["manifestSha256"] = json!(format!("{:0>64}", id.trim_start_matches("group-")));
        }
    }
    value["snapshot"]["archives"] = json!(archives
        .iter()
        .map(|(subject, archive)| json!({
            "subjectId": subject, "archiveId": archive, "verified": true, "archivedAtUnixMs": T0 + 10,
            "manifestSha256": format!("{:0>64}", subject.trim_start_matches("group-")),
        }))
        .collect::<Vec<_>>());
    serde_json::from_value(value).unwrap()
}

#[test]
fn cleanup_plan_is_capped_claimed_and_archive_first() {
    let lab = Lab::new("plan");
    let mut store = lab.store();
    let apply = |cap| JobRequest::Cleanup {
        node: "alpha".into(),
        policy: policy(true),
        mode: "apply".into(),
        max_removals: Some(cap),
        run_id: None,
    };
    let (job, _) = store.create(&apply(2), "operator", None, T0).unwrap();
    store.claim("alpha", "s1", T0).unwrap();
    let pass1 = store
        .plan(&job.job_id, "s1", 1, &observation(true, &[]), T0 + 1)
        .unwrap();
    assert_eq!(pass1["mode"], "archive");
    let picked: Vec<String> = pass1["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["subjectId"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(picked.len(), 2, "capped at maxRemovals");
    assert_eq!(store.get(&job.job_id).unwrap().plan_subjects, picked);

    // A second apply job on the same node sees those subjects as claimed.
    let (other, _) = store.create(&apply(50), "operator", None, T0).unwrap();
    let mut second = BackupJobStore::open(&lab.db()).unwrap();
    // Claimed by a different session (another node would be refused outright).
    second.claim("alpha", "s2", T0 + 2).unwrap();
    let other_plan = second
        .plan(&other.job_id, "s2", 1, &observation(true, &[]), T0 + 3)
        .unwrap();
    let theirs: Vec<String> = other_plan["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["subjectId"].as_str().unwrap().to_owned())
        .collect();
    assert!(
        picked.iter().all(|subject| !theirs.contains(subject)),
        "no subject is planned twice"
    );

    // Pass 2: only claimed subjects with a matching verified archive are released.
    let archives = [(picked[0].as_str(), "cl-a"), (theirs[0].as_str(), "cl-b")];
    let pass2 = store
        .plan(&job.job_id, "s1", 2, &observation(true, &archives), T0 + 4)
        .unwrap();
    assert_eq!(pass2["mode"], "remove");
    let released: Vec<&str> = pass2["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["subjectId"].as_str().unwrap())
        .collect();
    assert_eq!(
        released,
        vec![picked[0].as_str()],
        "the other job's subject and the unarchived one stay"
    );
    assert_eq!(pass2["candidates"][0]["archiveId"], "cl-a");
    assert_eq!(pass2["candidates"][0]["action"], "archive-before-removal");

    // Wrong session, wrong kind, wrong cluster.
    assert!(matches!(
        store.plan(&job.job_id, "s9", 1, &observation(true, &[]), T0),
        Err(JobError::NotClaimedBySession)
    ));
    let mut foreign = observation(true, &[]);
    foreign.cluster_id = "00000000000000000000000000000002".into();
    foreign.snapshot.cluster_id = foreign.cluster_id.clone();
    assert!(matches!(
        store.plan(&job.job_id, "s1", 1, &foreign, T0),
        Err(JobError::ClusterMismatch)
    ));
    let (cap_job, _) = store
        .create(&capture("beta"), "operator", None, T0)
        .unwrap();
    store.claim("beta", "sb", T0).unwrap();
    assert!(matches!(
        store.plan(&cap_job.job_id, "sb", 1, &observation(true, &[]), T0),
        Err(JobError::WrongKind)
    ));

    // Completing releases the claims.
    store
        .complete(&job.job_id, "s1", true, "cleaned", &json!({}), T0 + 5)
        .unwrap();
    assert!(store.get(&job.job_id).unwrap().plan_subjects.is_empty());
}

/// L2-24: only player grids are archived. A group with no player owner is planned in
/// pass 1 (nothing to archive) and released in pass 2 with no archive at all.
fn npc_owned(mut observation: CleanupObservation, subject: &str) -> CleanupObservation {
    let mut value = serde_json::to_value(&observation).unwrap();
    for group in value["snapshot"]["gridGroups"].as_array_mut().unwrap() {
        if group["id"] == subject {
            for member in group["members"].as_array_mut().unwrap() {
                member["owner"] =
                    json!({"kind": "npc", "id": "9101", "source": "engine.BigOwners"});
            }
        }
    }
    observation = serde_json::from_value(value).unwrap();
    observation
}

#[test]
fn l2_24_an_npc_grid_is_removed_without_an_archive() {
    let lab = Lab::new("npc");
    let mut store = lab.store();
    let probe = observation(true, &[]);
    let npc = probe.snapshot.grid_groups[0].id.clone();
    let (job, _) = store
        .create(
            &JobRequest::Cleanup {
                node: "alpha".into(),
                policy: policy(true),
                mode: "apply".into(),
                max_removals: Some(50),
                run_id: None,
            },
            "operator",
            None,
            T0,
        )
        .unwrap();
    store.claim("alpha", "s1", T0).unwrap();
    let pass1 = store
        .plan(
            &job.job_id,
            "s1",
            1,
            &npc_owned(observation(true, &[]), &npc),
            T0 + 1,
        )
        .unwrap();
    let entry = pass1["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["subjectId"] == npc.as_str())
        .expect("the NPC group is planned in pass 1");
    assert_eq!(entry["action"], "remove");
    assert!(entry["reasons"].to_string().contains("not-a-player-grid"));
    let players: Vec<&Value> = pass1["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["subjectId"] != npc.as_str())
        .collect();

    // Pass 2 with no archives at all: only the NPC group is released.
    let pass2 = store
        .plan(
            &job.job_id,
            "s1",
            2,
            &npc_owned(observation(true, &[]), &npc),
            T0 + 2,
        )
        .unwrap();
    let released: Vec<&str> = pass2["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["subjectId"].as_str().unwrap())
        .collect();
    assert_eq!(released, vec![npc.as_str()]);
    assert!(
        pass2["candidates"][0]
            .get("archiveId")
            .is_none_or(Value::is_null)
    );
    assert!(players.iter().all(|c| c["action"] != "remove"));
}

#[test]
fn a_subject_that_already_has_a_matching_archive_is_still_planned() {
    let lab = Lab::new("pre-archived");
    let mut store = lab.store();
    let apply = || JobRequest::Cleanup {
        node: "alpha".into(),
        policy: policy(true),
        mode: "apply".into(),
        max_removals: Some(50),
        run_id: None,
    };
    let subjects = |plan: &Value| -> Vec<String> {
        plan["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["subjectId"].as_str().unwrap().to_owned())
            .collect()
    };
    let (first, _) = store.create(&apply(), "operator", None, T0).unwrap();
    store.claim("alpha", "s1", T0).unwrap();
    let all = subjects(
        &store
            .plan(&first.job_id, "s1", 1, &observation(true, &[]), T0 + 1)
            .unwrap(),
    );
    assert!(!all.is_empty());
    store
        .complete(&first.job_id, "s1", true, "cleaned", &json!({}), T0 + 2)
        .unwrap();

    // The evaluator now reports all[0] archive-before-removal, not held.
    // Pass 1 must still plan it alongside the others.
    let (second, _) = store.create(&apply(), "operator", None, T0 + 3).unwrap();
    store.claim("alpha", "s2", T0 + 3).unwrap();
    let archived = [(all[0].as_str(), "old-archive")];
    let planned = subjects(
        &store
            .plan(
                &second.job_id,
                "s2",
                1,
                &observation(true, &archived),
                T0 + 4,
            )
            .unwrap(),
    );
    assert!(planned.contains(&all[0]), "{planned:?}");
    assert_eq!(planned.len(), all.len());
}

#[test]
fn unattended_cleanup_needs_archive_first_and_claims_each_slot_once() {
    let lab = Lab::new("unattended");
    let mut set: CleanupJobSet =
        serde_json::from_str(&fixture("cleanup-jobs.f20.v1.json")).unwrap();
    {
        let mut authority =
            AuthorityStore::open(&lab.db(), ClusterId(NonZeroU128::new(1).unwrap())).unwrap();
        authority.cleanup_apply_job_set(&set, T0).unwrap();
    }
    let mut store = lab.store();
    // None of the fixture policies is archive-first: every due run fails, no job.
    assert!(store.unattended_tick("alpha", 5, T0).unwrap().is_empty());
    let connection = Connection::open(lab.db()).unwrap();
    let failed: i64 = connection
        .query_row(
            "SELECT count(*) FROM cleanup_runs WHERE state = 'failed'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(failed, 3);

    // Make the grid policy archive-first (a new revision) and tick at its next slot.
    for policy in &mut set.policies {
        if policy.id == "policy-f19-live-all" {
            policy.archive_before_removal = true;
            policy.revision = 2;
        }
    }
    for job in &mut set.jobs {
        if job.id == "job-f20-grids" {
            job.policy_revision = 2;
        }
    }
    {
        let mut authority =
            AuthorityStore::open(&lab.db(), ClusterId(NonZeroU128::new(1).unwrap())).unwrap();
        authority.cleanup_apply_job_set(&set, T0 + 1).unwrap();
    }
    let slot = T0 + 1_200_000;
    let jobs = store.unattended_tick("alpha", 3, slot).unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].requested_by, "unattended");
    assert_eq!(jobs[0].request["mode"], "apply");
    assert_eq!(jobs[0].request["maxRemovals"], 3);
    let run = jobs[0].request["runId"].as_i64().unwrap();

    // A second scheduler (another node, or a restart) gets nothing for the same slot.
    let mut rival = BackupJobStore::open(&lab.db()).unwrap();
    assert!(rival.unattended_tick("beta", 3, slot).unwrap().is_empty());
    assert!(
        store.claim("beta", "sb", slot).unwrap().is_none(),
        "the job is bound to alpha"
    );

    // The node runs it; the F20 run completes with it.
    store.claim("alpha", "s1", slot).unwrap();
    store
        .plan(&jobs[0].job_id, "s1", 1, &observation(true, &[]), slot)
        .unwrap();
    let claims: i64 = connection
        .query_row(
            "SELECT count(*) FROM cleanup_subject_claims WHERE run_id = ?1",
            [run],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(claims, 3, "pass 1 recorded the F20 subject claims");
    store
        .complete(&jobs[0].job_id, "s1", true, "cleaned", &json!({}), slot + 1)
        .unwrap();
    let state: String = connection
        .query_row(
            "SELECT state FROM cleanup_runs WHERE run_id = ?1",
            [run],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(state, "completed");
    let claims: i64 = connection
        .query_row(
            "SELECT count(*) FROM cleanup_subject_claims WHERE run_id = ?1",
            [run],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(claims, 0);
}

fn audit(lab: &Lab, request_id: &str, node: &str, actor: &str, command: &str, decision: &str) {
    drop(CommandStore::open(&lab.db()).unwrap());
    let connection = Connection::open(lab.db()).unwrap();
    connection
        .execute(
            "INSERT INTO command_audit (request_id, at_unix_ms, node, session, actor, actor_rank, command, arguments, decision, reason, outcome)
             VALUES (?1, 1, ?2, 's', ?3, 'player', ?4, '[]', ?5, 'test', 'pending')",
            rusqlite::params![request_id, node, actor, command, decision],
        )
        .unwrap();
}

#[test]
fn player_restore_requires_an_allowed_audited_command_and_ownership() {
    let lab = Lab::new("player");
    let me = "76561190000000001";
    let them = "76561190000000002";
    audit(
        &lab,
        &"a".repeat(32),
        "alpha",
        me,
        "backup.restore",
        "allowed",
    );
    audit(
        &lab,
        &"b".repeat(32),
        "alpha",
        me,
        "backup.restore",
        "denied",
    );
    audit(
        &lab,
        &"c".repeat(32),
        "beta",
        me,
        "backup.restore",
        "allowed",
    );
    audit(
        &lab,
        &"d".repeat(32),
        "alpha",
        them,
        "backup.restore.any",
        "allowed",
    );
    audit(&lab, &"e".repeat(32), "alpha", me, "kick", "allowed");
    let mut store = lab.store();
    let mine = format!("steam:{me}");

    let (job, _) = store
        .player_restore("alpha", &"a".repeat(32), "s-red-1", Some(&mine), None, T0)
        .unwrap();
    assert_eq!(job.requested_by, format!("player:{me}"));
    assert_eq!(job.request["placement"], "near-player");
    assert_eq!(job.request["player"], mine);
    // Own-grid restores follow the player rules in the Backup plugin (L2-10).
    assert_eq!(job.request["limit"], "player");
    // The same command request replays the same job.
    let (again, replayed) = store
        .player_restore("alpha", &"a".repeat(32), "s-red-1", Some(&mine), None, T0)
        .unwrap();
    assert!(replayed && again.job_id == job.job_id);

    assert!(matches!(
        store.player_restore(
            "alpha",
            &"a".repeat(32),
            "s-red-1",
            Some("steam:9"),
            None,
            T0
        ),
        Err(JobError::IdempotencyConflict) | Err(JobError::NotOwner)
    ));
    assert!(matches!(
        store.player_restore("alpha", &"b".repeat(32), "s-red-1", Some(&mine), None, T0),
        Err(JobError::CommandNotAuthorized("denied"))
    ));
    assert!(matches!(
        store.player_restore("alpha", &"c".repeat(32), "s-red-1", Some(&mine), None, T0),
        Err(JobError::CommandNotAuthorized("other-node"))
    ));
    assert!(matches!(
        store.player_restore("alpha", &"e".repeat(32), "s-red-1", Some(&mine), None, T0),
        Err(JobError::CommandNotAuthorized("other-command"))
    ));
    assert!(matches!(
        store.player_restore("alpha", &"f".repeat(32), "s-red-1", Some(&mine), None, T0),
        Err(JobError::CommandNotAuthorized("no-audit-row"))
    ));

    // Admin: any archive, restored near the named player.
    let (admin, _) = store
        .player_restore(
            "alpha",
            &"d".repeat(32),
            "s-red-1",
            Some(&mine),
            Some(me),
            T0,
        )
        .unwrap();
    assert_eq!(admin.request["player"], mine);
    assert_eq!(admin.requested_by, format!("player:{them}"));
    // backup.restore.any is an admin's: no player limit.
    assert_eq!(admin.request["limit"], "admin");
}

#[test]
fn own_grid_restore_refuses_someone_elses_archive() {
    let lab = Lab::new("not-owner");
    audit(
        &lab,
        &"a".repeat(32),
        "alpha",
        "76561190000000001",
        "backup.restore",
        "allowed",
    );
    let mut store = lab.store();
    assert!(matches!(
        store.player_restore(
            "alpha",
            &"a".repeat(32),
            "s-red-1",
            Some("steam:76561190000000002"),
            None,
            T0
        ),
        Err(JobError::NotOwner)
    ));
}

/// L2-15: a repeated claim key replays only a job still leased to the same
/// session of the same node; finished, expired or foreign jobs never replay.
#[test]
fn a_claim_replays_only_a_live_lease_of_the_same_session() {
    let lab = Lab::new("replay");
    let mut store = lab.store();
    let (first, _) = store
        .create(&capture("alpha"), "operator", None, T0)
        .unwrap();
    let (second, _) = store
        .create(&capture("alpha"), "operator", None, T0 + 1)
        .unwrap();
    let claimed = store.claim("alpha", "s1", T0 + 2).unwrap().unwrap();
    assert_eq!(claimed.job_id, first.job_id);

    let replay = store
        .replay_claim(&first.job_id, "alpha", "s1", T0 + 3)
        .unwrap()
        .unwrap();
    assert_eq!(replay.job_id, first.job_id);
    assert_eq!(replay.attempts, 1, "a replay is not another attempt");
    for (node, session, now, why) in [
        ("alpha", "s2", T0 + 3, "another session"),
        ("beta", "s1", T0 + 3, "another node"),
        ("alpha", "s1", T0 + 2 + LEASE_MS + 1, "the lease ran out"),
    ] {
        assert!(
            store
                .replay_claim(&first.job_id, node, session, now)
                .unwrap()
                .is_none(),
            "{why}"
        );
    }
    assert!(
        store
            .replay_claim(&second.job_id, "alpha", "s1", T0 + 3)
            .unwrap()
            .is_none(),
        "still queued"
    );

    let result = json!({"archiveId": "j-1", "verified": true});
    store
        .complete(&first.job_id, "s1", true, "captured", &result, T0 + 4)
        .unwrap();
    assert!(
        store
            .replay_claim(&first.job_id, "alpha", "s1", T0 + 5)
            .unwrap()
            .is_none(),
        "finished"
    );
}
