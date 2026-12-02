use heimdall_authority::ClusterId;
use heimdall_controller::AuthorityStore;
use heimdall_controller::cleanup_jobs::{
    CleanupClaim, CleanupJobSet, CleanupRunOutcome, CleanupRunState, CleanupRunView,
};
use heimdall_controller::cleanup_observation::CleanupObservation;
use std::collections::BTreeSet;
use std::num::NonZeroU128;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

const T0: u64 = 1_760_200_000_000;
const ITEMS: &str = "job-f20-items";
const GRIDS: &str = "job-f20-grids";
const BACKUP: &str = "job-f20-backup";
const GRID_POLICY: &str = "policy-f19-live-all";

fn fixture(path: &str) -> String {
    std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../verification/fixtures")
            .join(path),
    )
    .unwrap()
}

fn job_set() -> CleanupJobSet {
    let set: CleanupJobSet = serde_json::from_str(&fixture("cleanup-jobs.f20.v1.json")).unwrap();
    set.validate().unwrap();
    set
}

fn observation() -> CleanupObservation {
    let observation: CleanupObservation =
        serde_json::from_str(&fixture("cleanup-observation.f20.v1.json")).unwrap();
    observation.validate().unwrap();
    observation
}

struct Lab(PathBuf);

impl Lab {
    fn new(name: &str) -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "heimdall-cleanup-jobs-{name}-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn database(&self) -> PathBuf {
        self.0.join("authority.db")
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn cluster() -> ClusterId {
    ClusterId(NonZeroU128::new(1).unwrap())
}

fn open(lab: &Lab) -> AuthorityStore {
    AuthorityStore::open(&lab.database(), cluster()).unwrap()
}

fn only_job(mut set: CleanupJobSet, job_id: &str) -> CleanupJobSet {
    set.jobs.retain(|job| job.id == job_id);
    let policies: BTreeSet<String> = set.jobs.iter().map(|job| job.policy_id.clone()).collect();
    set.policies.retain(|policy| policies.contains(&policy.id));
    set
}

fn completed<'a>(runs: &'a [CleanupRunView], job_id: &str) -> &'a CleanupRunView {
    runs.iter()
        .find(|run| run.job_id == job_id)
        .unwrap_or_else(|| panic!("missing completed run for {job_id}"))
}

fn outcome_for(
    store: &AuthorityStore,
    observation: &CleanupObservation,
    run: &CleanupRunView,
) -> (CleanupRunOutcome, Vec<String>) {
    let policy = store
        .cleanup_policy(&run.policy_id, run.policy_revision)
        .unwrap()
        .unwrap();
    let claims = store.cleanup_subject_claims().unwrap();
    let preview = observation.preview(&policy, run.claimed_at_unix_ms, &claims);
    let outcome = CleanupRunOutcome::from_preview(observation, &preview, run.claimed_at_unix_ms);
    let matched = preview.preview.claims().into_keys().collect();
    (outcome, matched)
}

#[test]
fn restart_preserves_definitions_history_and_rejects_the_same_slot() {
    let lab = Lab::new("restart");
    let observation = observation();
    let mut store = open(&lab);
    store.cleanup_apply_job_set(&job_set(), T0).unwrap();
    let tick = store.cleanup_run_tick(&observation, T0, 10).unwrap();
    assert_eq!(tick.claimed.len(), 3);
    assert_eq!(tick.completed.len(), 3);
    assert_eq!(
        completed(&tick.completed, BACKUP)
            .counts
            .as_ref()
            .unwrap()
            .matched,
        6
    );
    assert_eq!(
        completed(&tick.completed, GRIDS)
            .counts
            .as_ref()
            .unwrap()
            .deferred,
        6
    );
    assert_eq!(
        completed(&tick.completed, ITEMS)
            .counts
            .as_ref()
            .unwrap()
            .matched,
        20
    );
    drop(store);

    let mut reopened = open(&lab);
    let contract = reopened.cleanup_job_contract(T0 + 1_000, 10).unwrap();
    assert_eq!(contract.jobs.len(), 3);
    for job in &contract.jobs {
        assert!(
            job.last_outcome.is_some(),
            "{} lost its outcome",
            job.job_id
        );
        assert!(job.active_run.is_none());
        assert_eq!(job.recent_runs.len(), 1);
    }
    let grids = contract
        .jobs
        .iter()
        .find(|job| job.job_id == GRIDS)
        .unwrap();
    assert_eq!(
        grids
            .last_outcome
            .as_ref()
            .unwrap()
            .reason_counts
            .as_ref()
            .unwrap()["deferred-overlapping-run"],
        6
    );

    let duplicate = reopened.cleanup_claim_slot(ITEMS, T0, T0 + 1_000).unwrap();
    assert!(matches!(
        duplicate,
        CleanupClaim::Duplicate {
            job_id,
            scheduled_at_unix_ms
        } if job_id == ITEMS && scheduled_at_unix_ms == T0
    ));
    assert!(
        reopened.cleanup_claim_due(T0 + 1_000).unwrap().is_empty(),
        "a completed slot must not be claimed again"
    );
}

#[test]
fn an_active_claim_survives_restart_and_blocks_a_newer_slot() {
    let lab = Lab::new("active-restart");
    let observation = observation();
    let mut store = open(&lab);
    store
        .cleanup_apply_job_set(&only_job(job_set(), ITEMS), T0)
        .unwrap();
    let claimed = store.cleanup_claim_due(T0).unwrap();
    assert_eq!(claimed.len(), 1);
    let run_id = claimed[0].run_id;
    drop(store);

    let mut reopened = open(&lab);
    let contract = reopened.cleanup_job_contract(T0 + 300_000, 10).unwrap();
    assert_eq!(contract.jobs[0].active_run.as_ref().unwrap().run_id, run_id);
    assert_eq!(contract.jobs[0].schedule.missed_slots, 0);
    assert!(
        reopened.cleanup_claim_due(T0 + 300_000).unwrap().is_empty(),
        "an unfinished run must block the next slot"
    );

    let (outcome, matched) = outcome_for(&reopened, &observation, &claimed[0]);
    reopened
        .cleanup_record_preview(run_id, &outcome, &matched)
        .unwrap();
    reopened
        .cleanup_finish_run(run_id, CleanupRunState::Completed, T0 + 300_001, None)
        .unwrap();
    let next = reopened
        .cleanup_run_tick(&observation, T0 + 300_000, 10)
        .unwrap();
    assert_eq!(next.claimed.len(), 1);
    assert_eq!(next.claimed[0].scheduled_at_unix_ms, T0 + 300_000);
}

#[test]
fn jobs_advance_on_their_own_intervals() {
    let lab = Lab::new("intervals");
    let observation = observation();
    let mut store = open(&lab);
    store.cleanup_apply_job_set(&job_set(), T0).unwrap();
    assert_eq!(
        store
            .cleanup_run_tick(&observation, T0, 10)
            .unwrap()
            .completed
            .len(),
        3
    );

    let items_only = store
        .cleanup_run_tick(&observation, T0 + 300_000, 10)
        .unwrap();
    assert_eq!(items_only.claimed.len(), 1);
    assert_eq!(items_only.claimed[0].job_id, ITEMS);
    assert_eq!(items_only.claimed[0].skipped_slots, 0);

    let contract = store.cleanup_job_contract(T0 + 300_000, 10).unwrap();
    let next = |job_id: &str| {
        contract
            .jobs
            .iter()
            .find(|job| job.job_id == job_id)
            .unwrap()
            .schedule
            .next_run_at_unix_ms
            .unwrap()
    };
    assert_eq!(next(ITEMS), T0 + 600_000);
    assert_eq!(next(GRIDS), T0 + 1_200_000);
    assert_eq!(next(BACKUP), T0 + 7_200_000);

    let two_due = store
        .cleanup_run_tick(&observation, T0 + 1_200_000, 10)
        .unwrap();
    let claimed: BTreeSet<&str> = two_due
        .claimed
        .iter()
        .map(|run| run.job_id.as_str())
        .collect();
    assert_eq!(claimed, BTreeSet::from([ITEMS, GRIDS]));
}

#[test]
fn a_policy_edit_during_an_active_run_keeps_the_started_revision() {
    let lab = Lab::new("policy-edit");
    let observation = observation();
    let mut store = open(&lab);
    let initial = only_job(job_set(), GRIDS);
    store.cleanup_apply_job_set(&initial, T0).unwrap();

    let claimed = store.cleanup_claim_due(T0).unwrap();
    assert_eq!(claimed.len(), 1);
    let running = &claimed[0];
    assert_eq!(running.policy_revision, 1);

    let mut revised = initial.clone();
    revised.policies[0].revision = 2;
    revised.policies[0].name = "F20 grid-group schedule revised".into();
    revised.jobs[0].policy_revision = 2;
    store.cleanup_apply_job_set(&revised, T0 + 1).unwrap();

    let contract = store.cleanup_job_contract(T0 + 1, 10).unwrap();
    assert_eq!(contract.jobs[0].policy_revision, 2);
    assert_eq!(
        contract.jobs[0]
            .active_run
            .as_ref()
            .unwrap()
            .policy_revision,
        1
    );
    assert_eq!(
        store
            .cleanup_policy(GRID_POLICY, 1)
            .unwrap()
            .unwrap()
            .revision,
        1
    );
    assert_eq!(
        store
            .cleanup_policy(GRID_POLICY, 2)
            .unwrap()
            .unwrap()
            .revision,
        2
    );

    let (outcome, matched) = outcome_for(&store, &observation, running);
    assert_eq!(outcome.counts.matched, 6);
    store
        .cleanup_record_preview(running.run_id, &outcome, &matched)
        .unwrap();
    store
        .cleanup_finish_run(running.run_id, CleanupRunState::Completed, T0 + 2, None)
        .unwrap();

    let next = store
        .cleanup_run_tick(&observation, T0 + 1_200_000, 10)
        .unwrap();
    assert_eq!(next.completed.len(), 1);
    assert_eq!(next.completed[0].policy_revision, 2);
}

#[test]
fn missed_slots_after_restart_are_counted_not_replayed() {
    let lab = Lab::new("missed");
    let observation = observation();
    let mut store = open(&lab);
    store
        .cleanup_apply_job_set(&only_job(job_set(), ITEMS), T0)
        .unwrap();
    assert_eq!(
        store
            .cleanup_run_tick(&observation, T0, 10)
            .unwrap()
            .completed
            .len(),
        1
    );
    drop(store);

    let mut reopened = open(&lab);
    let before = reopened.cleanup_job_contract(T0 + 1_500_000, 10).unwrap();
    assert_eq!(before.jobs[0].schedule.missed_slots, 4);
    assert_eq!(before.jobs[0].recent_runs.len(), 1);

    let tick = reopened
        .cleanup_run_tick(&observation, T0 + 1_500_000, 10)
        .unwrap();
    assert_eq!(tick.claimed.len(), 1);
    assert_eq!(tick.claimed[0].scheduled_at_unix_ms, T0 + 1_500_000);
    assert_eq!(tick.claimed[0].skipped_slots, 4);
    assert_eq!(tick.completed.len(), 1);

    let after = reopened.cleanup_job_contract(T0 + 1_500_000, 10).unwrap();
    assert_eq!(after.jobs[0].schedule.missed_slots, 0);
    assert_eq!(after.jobs[0].recent_runs.len(), 2);
    assert_eq!(
        after.jobs[0].last_outcome.as_ref().unwrap().skipped_slots,
        4
    );
    assert_eq!(
        after.jobs[0].schedule.next_run_at_unix_ms,
        Some(T0 + 1_800_000)
    );
}

#[test]
fn overlapping_jobs_defer_the_later_subject_claims() {
    let lab = Lab::new("overlap");
    let observation = observation();
    let mut store = open(&lab);
    store.cleanup_apply_job_set(&job_set(), T0).unwrap();
    let tick = store.cleanup_run_tick(&observation, T0, 10).unwrap();
    assert_eq!(tick.completed.len(), 3);

    let backup = completed(&tick.completed, BACKUP);
    assert_eq!(backup.counts.as_ref().unwrap().matched, 6);
    assert_eq!(backup.reason_counts.as_ref().unwrap()["matched-backup"], 6);

    let grids = completed(&tick.completed, GRIDS);
    assert_eq!(grids.counts.as_ref().unwrap().matched, 0);
    assert_eq!(grids.counts.as_ref().unwrap().deferred, 6);
    assert_eq!(
        grids.reason_counts.as_ref().unwrap()["deferred-overlapping-run"],
        6
    );

    let items = completed(&tick.completed, ITEMS);
    assert_eq!(items.counts.as_ref().unwrap().matched, 20);

    let again = store.cleanup_run_tick(&observation, T0, 10).unwrap();
    assert!(again.claimed.is_empty());
    assert!(again.completed.is_empty());
    assert_eq!(again.jobs.jobs.len(), 3);
    assert!(again.jobs.dry_run);
    assert_eq!(again.jobs.catch_up.mode, "latest-slot-only");
    assert!(!again.jobs.catch_up.backfill);
}
