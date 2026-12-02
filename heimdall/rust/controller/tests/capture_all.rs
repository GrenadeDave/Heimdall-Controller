//! L2-25: the `capture-all` job kind (BACKUP-SCHEDULES.md sections 2, 3, 5 and 6).

use heimdall_authority::ClusterId;
use heimdall_controller::AuthorityStore;
use heimdall_controller::backup_jobs::{
    BackupJobStore, CaptureAllRetention, JobError, JobRequest, is_run_id,
};
use heimdall_controller::backup_schedule::{CaptureQueue, JobStoreQueue, QueueOutcome, Trigger};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::num::NonZeroU128;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

const T0: u64 = 1_760_300_000_000;
const RUN: &str = "0123456789abcdef0123456789abcdef";
static NEXT: AtomicU32 = AtomicU32::new(0);

struct Lab(PathBuf);

impl Lab {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "heimdall-capture-all-{name}-{}-{}",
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

fn raw(value: Value) -> Result<JobRequest, serde_json::Error> {
    serde_json::from_value(value)
}

fn capture_all(node: &str, trigger: &str, scope: &str) -> Value {
    json!({"kind": "capture-all", "node": node, "trigger": trigger, "scope": scope, "runId": RUN,
           "retention": {"keepCount": 5, "keepDays": 14, "vaultCapGiB": 0}})
}

fn field(store: &mut BackupJobStore, value: Value) -> Option<&'static str> {
    match store.create(&raw(value).unwrap(), "operator", None, T0) {
        Err(JobError::Invalid(field)) => Some(field),
        Ok(_) => None,
        Err(other) => panic!("unexpected {other:?}"),
    }
}

#[test]
fn a_capture_all_request_is_validated() {
    let lab = Lab::new("validate");
    let mut store = lab.store();
    let mut bad = capture_all("alpha", "manual", "players");
    bad["trigger"] = json!("crash");
    assert_eq!(field(&mut store, bad), Some("trigger"));
    let mut bad = capture_all("alpha", "manual", "players");
    bad["scope"] = json!("owner:steam:1");
    assert_eq!(field(&mut store, bad), Some("scope"));
    for run in [
        "",
        "0123",
        "0123456789ABCDEF0123456789ABCDEF",
        "g123456789abcdef0123456789abcdef",
    ] {
        let mut bad = capture_all("alpha", "manual", "players");
        bad["runId"] = json!(run);
        assert_eq!(field(&mut store, bad), Some("runId"), "{run}");
    }
    for (key, value, name) in [
        ("keepCount", 0, "retention.keepCount"),
        ("keepCount", 101, "retention.keepCount"),
        ("keepDays", 366, "retention.keepDays"),
        ("vaultCapGiB", 10_001, "retention.vaultCapGiB"),
    ] {
        let mut bad = capture_all("alpha", "manual", "players");
        bad["retention"][key] = json!(value);
        assert_eq!(field(&mut store, bad), Some(name), "{key}={value}");
    }
    // An unknown retention field is not a capture-all request at all.
    let mut bad = capture_all("alpha", "manual", "players");
    bad["retention"]["keepForever"] = json!(true);
    assert!(raw(bad).is_err());
    // Without retention the defaults apply (5, 14 days, no cap).
    let mut plain = capture_all("alpha", "before-restart", "players");
    plain.as_object_mut().unwrap().remove("retention");
    let JobRequest::CaptureAll { retention, .. } = raw(plain.clone()).unwrap() else {
        panic!("capture-all");
    };
    assert_eq!(retention, CaptureAllRetention::default());
    assert_eq!(
        (
            retention.keep_count,
            retention.keep_days,
            retention.vault_cap_gib
        ),
        (5, 14, 0)
    );
    let (job, _) = store
        .create(&raw(plain).unwrap(), "operator", None, T0)
        .unwrap();
    assert_eq!(job.kind, "capture-all");
    assert_eq!(job.request["retention"]["vaultCapGiB"], 0);
    assert_eq!(job.request["runId"], RUN);
}

#[test]
fn one_capture_all_per_server_at_a_time() {
    let lab = Lab::new("one");
    let mut store = lab.store();
    let retention = CaptureAllRetention {
        keep_count: 3,
        keep_days: 0,
        vault_cap_gib: 20,
    };
    let (first, replayed) = store
        .queue_capture_all(
            "alpha", "manual", "players", retention, "operator", None, T0,
        )
        .unwrap();
    assert!(!replayed);
    let run = first.request["runId"].as_str().unwrap().to_owned();
    assert!(is_run_id(&run));
    assert_eq!(first.request["trigger"], "manual");
    assert_eq!(first.request["retention"]["keepCount"], 3);
    assert_eq!(first.request["retention"]["vaultCapGiB"], 20);

    // Queued: a second one on alpha (any trigger or scope) is refused with its job id.
    for (trigger, scope) in [("manual", "players"), ("schedule", "retention-only")] {
        let refused = store
            .queue_capture_all("alpha", trigger, scope, retention, "operator", None, T0 + 1)
            .unwrap_err();
        assert_eq!(refused.status_code(), (409, "capture-all-running"));
        assert!(matches!(&refused, JobError::CaptureAllRunning(job) if *job == first.job_id));
    }
    // Other kinds on alpha and a capture-all on beta are not affected.
    store
        .create(
            &raw(json!({"kind": "capture", "node": "alpha", "entityId": "1"})).unwrap(),
            "operator",
            None,
            T0 + 2,
        )
        .unwrap();
    let (beta, _) = store
        .queue_capture_all(
            "beta",
            "manual",
            "players",
            retention,
            "operator",
            None,
            T0 + 3,
        )
        .unwrap();
    assert_ne!(beta.request["runId"], first.request["runId"]);
    assert_eq!(
        store
            .capture_all_running("alpha")
            .unwrap()
            .map(|j| j.job_id),
        Some(first.job_id.clone())
    );

    // Claimed: still running.
    let claimed = store.claim("alpha", "s-1", T0 + 10).unwrap().unwrap();
    assert_eq!(claimed.job_id, first.job_id);
    assert!(matches!(
        store.queue_capture_all(
            "alpha",
            "manual",
            "players",
            retention,
            "operator",
            None,
            T0 + 11
        ),
        Err(JobError::CaptureAllRunning(_))
    ));
    assert!(store.capture_all_last("alpha").unwrap().is_none());

    // Finished: the next one queues, and the last run is the finished one.
    let result = json!({"captureAll": {"scope": "players", "groups": 4, "captured": 3,
        "skipped": {"occupied": 1, "unchanged": 0, "hologram": 1, "notPlayer": 2}, "failed": 0,
        "pruned": 0, "vaultBytes": 1000, "capBlocked": false}});
    store
        .complete(&first.job_id, "s-1", true, "captured-all", &result, T0 + 20)
        .unwrap();
    assert!(store.capture_all_running("alpha").unwrap().is_none());
    let last = store.capture_all_last("alpha").unwrap().unwrap();
    assert_eq!(last.job_id, first.job_id);
    assert_eq!(last.result.unwrap()["captureAll"]["captured"], 3);
    let (next, _) = store
        .queue_capture_all(
            "alpha",
            "schedule",
            "retention-only",
            retention,
            "scheduler",
            None,
            T0 + 30,
        )
        .unwrap();
    assert_ne!(next.job_id, first.job_id);
    assert_eq!(next.request["scope"], "retention-only");

    // A cancelled one frees the server too.
    store.cancel(&next.job_id, T0 + 31).unwrap();
    assert!(store.capture_all_running("alpha").unwrap().is_none());
    assert_eq!(
        store.capture_all_last("alpha").unwrap().unwrap().job_id,
        first.job_id,
        "a cancelled job is not a run"
    );
}

#[test]
fn an_idempotency_key_replays_the_first_capture_all() {
    let lab = Lab::new("idempotent");
    let mut store = lab.store();
    let retention = CaptureAllRetention::default();
    let (first, replayed) = store
        .queue_capture_all(
            "alpha",
            "manual",
            "players",
            retention,
            "operator",
            Some("k-1"),
            T0,
        )
        .unwrap();
    assert!(!replayed);
    // A replay gets a new runId and newer settings, and still answers the first job.
    let edited = CaptureAllRetention {
        keep_count: 9,
        ..retention
    };
    let (again, replayed) = store
        .queue_capture_all(
            "alpha",
            "manual",
            "players",
            edited,
            "operator",
            Some("k-1"),
            T0 + 5,
        )
        .unwrap();
    assert!(replayed);
    assert_eq!(again.job_id, first.job_id);
    assert_eq!(again.request["runId"], first.request["runId"]);
    assert_eq!(again.request["retention"]["keepCount"], 5);
    // A different trigger, scope, node or requester under the key is refused.
    for (node, trigger, scope, by) in [
        ("alpha", "schedule", "players", "operator"),
        ("alpha", "manual", "retention-only", "operator"),
        ("beta", "manual", "players", "operator"),
        ("alpha", "manual", "players", "someone-else"),
    ] {
        assert!(
            matches!(
                store.queue_capture_all(node, trigger, scope, retention, by, Some("k-1"), T0 + 6),
                Err(JobError::IdempotencyConflict)
            ),
            "{node} {trigger} {scope} {by}"
        );
    }
}

#[test]
fn the_scheduler_queue_carries_the_effective_settings() {
    let lab = Lab::new("queue");
    {
        use heimdall_controller::backup_schedule::{BackupSettings, save};
        let mut connection = Connection::open(lab.db()).unwrap();
        let mut settings = BackupSettings::defaults();
        settings.keep_count = 7;
        settings.keep_days = 30;
        settings.vault_cap_gib = 50;
        save(
            &mut connection,
            Some("alpha"),
            0,
            Some(&settings),
            "test",
            T0,
        )
        .unwrap();
        settings.keep_count = 2;
        settings.keep_days = 0;
        settings.vault_cap_gib = 0;
        save(&mut connection, None, 0, Some(&settings), "test", T0).unwrap();
    }
    let mut queue = JobStoreQueue { database: lab.db() };
    let QueueOutcome::Queued { job } = queue.queue("alpha", Trigger::Schedule, T0) else {
        panic!("queued");
    };
    assert_eq!(
        queue.queue("alpha", Trigger::Retention, T0 + 1),
        QueueOutcome::Running { job: job.clone() }
    );
    let QueueOutcome::Queued { job: beta } = queue.queue("beta", Trigger::Retention, T0 + 2) else {
        panic!("queued");
    };
    let store = lab.store();
    let alpha = store.get(&job).unwrap();
    assert_eq!(alpha.requested_by, "scheduler");
    assert_eq!(alpha.request["trigger"], "schedule");
    assert_eq!(alpha.request["scope"], "players");
    assert_eq!(
        alpha.request["retention"],
        json!({"keepCount": 7, "keepDays": 30, "vaultCapGiB": 50}),
        "alpha's own row"
    );
    let beta = store.get(&beta).unwrap();
    assert_eq!(beta.request["trigger"], "schedule");
    assert_eq!(beta.request["scope"], "retention-only");
    assert_eq!(
        beta.request["retention"],
        json!({"keepCount": 2, "keepDays": 0, "vaultCapGiB": 0}),
        "the cluster row"
    );
}

#[test]
fn an_l2_12_job_table_gains_the_capture_all_kind_and_keeps_its_rows() {
    let lab = Lab::new("upgrade");
    {
        let connection = Connection::open(lab.db()).unwrap();
        // The table as L2-12 created it: 'refresh' but no 'capture-all'.
        connection
            .execute_batch(
                "CREATE TABLE backup_jobs (
                    job_id TEXT PRIMARY KEY CHECK (length(job_id) = 36),
                    node TEXT NOT NULL CHECK (length(node) BETWEEN 1 AND 64),
                    kind TEXT NOT NULL CHECK (kind IN ('capture', 'restore', 'cleanup', 'schedules', 'terrain', 'refresh')),
                    request TEXT NOT NULL,
                    requested_by TEXT NOT NULL CHECK (length(requested_by) BETWEEN 1 AND 128),
                    idempotency_key TEXT UNIQUE CHECK (idempotency_key IS NULL OR length(idempotency_key) BETWEEN 1 AND 128),
                    state TEXT NOT NULL CHECK (state IN ('queued', 'claimed', 'succeeded', 'failed', 'cancelled')),
                    attempts INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
                    created_unix_ms INTEGER NOT NULL CHECK (created_unix_ms >= 0),
                    claimed_unix_ms INTEGER,
                    claim_session TEXT,
                    lease_until_unix_ms INTEGER,
                    plan_subjects TEXT NOT NULL DEFAULT '[]',
                    finished_unix_ms INTEGER,
                    outcome TEXT,
                    result TEXT
                ) STRICT;
                CREATE INDEX backup_jobs_node_state ON backup_jobs (node, state, created_unix_ms);",
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO backup_jobs (job_id, node, kind, request, requested_by, idempotency_key, state, created_unix_ms)
                 VALUES ('job-00000000000000000000000000000001', 'alpha', 'refresh', ?1, 'operator', 'refresh-key', 'queued', 5)",
                // As the store writes it: the request serialized from its type.
                [serde_json::to_string(
                    &raw(json!({"kind": "refresh", "node": "alpha", "mode": "status", "settingsRevision": 0}))
                        .unwrap(),
                )
                .unwrap()],
            )
            .unwrap();
        assert!(
            connection
                .execute(
                    "INSERT INTO backup_jobs (job_id, node, kind, request, requested_by, state, created_unix_ms)
                     VALUES ('job-00000000000000000000000000000002', 'alpha', 'capture-all', '{}', 'operator', 'queued', 6)",
                    [],
                )
                .is_err(),
            "the L2-12 table refuses the new kind"
        );
    }
    let mut store = lab.store();
    let old = store.get("job-00000000000000000000000000000001").unwrap();
    assert_eq!(
        (old.kind.as_str(), old.state.as_str()),
        ("refresh", "queued")
    );
    let (job, _) = store
        .queue_capture_all(
            "alpha",
            "manual",
            "players",
            CaptureAllRetention::default(),
            "operator",
            None,
            T0,
        )
        .unwrap();
    assert_eq!(job.kind, "capture-all");
    // The idempotency key survived the copy.
    let (replay, replayed) = store
        .create(
            &raw(json!({"kind": "refresh", "node": "alpha", "mode": "status", "settingsRevision": 0}))
                .unwrap(),
            "operator",
            Some("refresh-key"),
            T0,
        )
        .unwrap();
    assert!(replayed);
    assert_eq!(replay.job_id, old.job_id);
    // A second open finds the new list and changes nothing.
    drop(store);
    let store = lab.store();
    assert_eq!(store.list(Some("alpha"), None, 10).unwrap().len(), 2);
}
