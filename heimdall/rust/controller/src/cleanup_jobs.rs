//! Durable cleanup job definitions, policy revisions, scheduled-slot claims
//! and run history.
//!
//! This module owns only the Controller's own SQLite rows. It never touches an
//! engine, an archive or a game thread. The `tick` operation evaluates the same
//! read-only F17 preview used by `GET /v1/cleanup/preview` and records what it
//! saw. A later integration slice can apply a recorded preview under a separate
//! authorization and revalidation step.
//!
//! Catch-up is deliberately `latest-slot-only`: a tick claims at most the most
//! recent scheduled slot for each job. Slots skipped while the Controller was
//! down are counted, not replayed. This avoids a restart burst of stale cleanup
//! previews against one observation.

use crate::authority_store::StoreError;
use crate::cleanup::{
    CleanupCounts, CleanupJobKind, CleanupPolicy, CleanupPreview, CleanupSchedule,
};
use crate::cleanup_observation::CleanupObservation;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;

pub const CLEANUP_JOBS_CONTRACT: &str = "heimdall.cleanup.jobs";
pub const CLEANUP_JOBS_SCHEMA_VERSION: u32 = 1;
pub const CLEANUP_HISTORY_LIMIT: usize = 10;
pub const CLEANUP_CATCH_UP_MODE: &str = "latest-slot-only";

const MAX_POLICY_BYTES: usize = 64 * 1024;
const MAX_ID_BYTES: usize = 128;
const MAX_DEFINITIONS: usize = 64;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanupJobSet {
    pub schema_version: u32,
    pub policies: Vec<CleanupPolicy>,
    pub jobs: Vec<CleanupJobDefinition>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanupJobDefinition {
    pub id: String,
    pub policy_id: String,
    pub policy_revision: u64,
    pub kind: CleanupJobKind,
    pub interval_ms: u64,
    pub first_run_at_unix_ms: u64,
    pub enabled: bool,
}

impl CleanupJobSet {
    /// Reject an invalid set before any row is written. A job must reference a
    /// policy revision in the same set, and that policy's job kind must match.
    pub fn validate(&self) -> Result<(), StoreError> {
        if self.schema_version != CLEANUP_JOBS_SCHEMA_VERSION {
            return Err(StoreError::InvalidCleanupJobSet);
        }
        if self.policies.len() > MAX_DEFINITIONS || self.jobs.len() > MAX_DEFINITIONS {
            return Err(StoreError::InvalidCleanupJobSet);
        }
        let mut policy_keys = BTreeSet::new();
        for policy in &self.policies {
            validate_id(&policy.id)?;
            policy
                .filters
                .validate_exemptions()
                .map_err(|_| StoreError::InvalidCleanupJobSet)?;
            if policy.revision == 0 {
                return Err(StoreError::InvalidCleanupJobSet);
            }
            if serde_json::to_vec(policy)
                .map_err(|_| StoreError::InvalidCleanupJobSet)?
                .len()
                > MAX_POLICY_BYTES
            {
                return Err(StoreError::InvalidCleanupJobSet);
            }
            if !policy_keys.insert((policy.id.clone(), policy.revision)) {
                return Err(StoreError::InvalidCleanupJobSet);
            }
        }
        let mut job_ids = BTreeSet::new();
        for job in &self.jobs {
            validate_id(&job.id)?;
            if job.interval_ms == 0 || !job_ids.insert(job.id.clone()) {
                return Err(StoreError::InvalidCleanupJobSet);
            }
            let Some(policy) = self.policies.iter().find(|policy| {
                policy.id == job.policy_id && policy.revision == job.policy_revision
            }) else {
                return Err(StoreError::InvalidCleanupJobSet);
            };
            if policy.job != job.kind {
                return Err(StoreError::InvalidCleanupJobSet);
            }
        }
        Ok(())
    }
}

impl CleanupJobDefinition {
    pub fn schedule(&self) -> Option<CleanupSchedule> {
        NonZeroU64::new(self.interval_ms).map(|interval| CleanupSchedule {
            interval,
            first_run_at_unix_ms: self.first_run_at_unix_ms,
        })
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum CleanupRunState {
    Claimed,
    Completed,
    Failed,
    Abandoned,
}

impl CleanupRunState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claimed => "claimed",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Abandoned => "abandoned",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "claimed" => Some(Self::Claimed),
            "completed" => Some(Self::Completed),
            "failed" => Some(Self::Failed),
            "abandoned" => Some(Self::Abandoned),
            _ => None,
        }
    }

    pub fn is_terminal(self) -> bool {
        !matches!(self, Self::Claimed)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanupRunOutcome {
    pub evaluated_at_unix_ms: u64,
    pub snapshot_captured_at_unix_ms: u64,
    pub snapshot_age_ms: u64,
    pub snapshot_stale: bool,
    pub source_node: String,
    pub source_session: String,
    pub counts: CleanupCounts,
    pub reason_counts: BTreeMap<String, u64>,
}

impl CleanupRunOutcome {
    pub fn from_preview(
        observation: &CleanupObservation,
        preview: &crate::cleanup_observation::CleanupObservationPreview,
        evaluated_at_unix_ms: u64,
    ) -> Self {
        Self {
            evaluated_at_unix_ms,
            snapshot_captured_at_unix_ms: observation.snapshot.captured_at_unix_ms,
            snapshot_age_ms: preview.snapshot_age_ms,
            snapshot_stale: preview.snapshot_stale,
            source_node: observation.source.node_id.clone(),
            source_session: observation.source.session_id.clone(),
            counts: preview.preview.counts.clone(),
            reason_counts: reason_counts(&preview.preview),
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanupRunView {
    pub run_id: i64,
    pub job_id: String,
    pub scheduled_at_unix_ms: u64,
    pub policy_id: String,
    pub policy_revision: u64,
    pub state: CleanupRunState,
    pub claimed_at_unix_ms: u64,
    pub finished_at_unix_ms: Option<u64>,
    pub skipped_slots: u64,
    pub evaluated_at_unix_ms: Option<u64>,
    pub snapshot_captured_at_unix_ms: Option<u64>,
    pub snapshot_age_ms: Option<u64>,
    pub snapshot_stale: Option<bool>,
    pub source_node: Option<String>,
    pub source_session: Option<String>,
    pub counts: Option<CleanupCounts>,
    pub reason_counts: Option<BTreeMap<String, u64>>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanupScheduleView {
    pub interval_ms: u64,
    pub first_run_at_unix_ms: u64,
    pub current_slot_at_unix_ms: Option<u64>,
    pub next_run_at_unix_ms: Option<u64>,
    /// Scheduled slots skipped since the most recent claim. With the
    /// latest-slot-only catch-up policy these are counted, never replayed.
    pub missed_slots: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanupJobView {
    pub job_id: String,
    pub policy_id: String,
    pub policy_revision: u64,
    pub policy_name: Option<String>,
    pub kind: CleanupJobKind,
    pub enabled: bool,
    pub schedule: CleanupScheduleView,
    pub active_run: Option<CleanupRunView>,
    pub last_outcome: Option<CleanupRunView>,
    pub recent_runs: Vec<CleanupRunView>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanupCatchUpPolicy {
    pub mode: &'static str,
    pub backfill: bool,
    pub detail: &'static str,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanupJobsContract {
    pub contract: &'static str,
    pub schema_version: u32,
    /// This endpoint never applies a preview or mutates an engine.
    pub dry_run: bool,
    pub generated_at_unix_ms: u64,
    pub catch_up: CleanupCatchUpPolicy,
    pub jobs: Vec<CleanupJobView>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "result", rename_all = "camelCase")]
pub enum CleanupClaim {
    Claimed {
        run: Box<CleanupRunView>,
    },
    Duplicate {
        job_id: String,
        scheduled_at_unix_ms: u64,
    },
    InProgress {
        job_id: String,
        run_id: i64,
    },
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanupJobSetResult {
    pub policy_revisions: usize,
    pub jobs: usize,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanupTickResult {
    pub generated_at_unix_ms: u64,
    pub claimed: Vec<CleanupRunView>,
    pub completed: Vec<CleanupRunView>,
    pub failed: Vec<CleanupRunView>,
    pub jobs: CleanupJobsContract,
}

struct JobRow {
    job_id: String,
    policy_id: String,
    policy_revision: u64,
    kind: CleanupJobKind,
    interval_ms: u64,
    first_run_at_unix_ms: u64,
    enabled: bool,
}

impl JobRow {
    fn schedule(&self) -> Option<CleanupSchedule> {
        NonZeroU64::new(self.interval_ms).map(|interval| CleanupSchedule {
            interval,
            first_run_at_unix_ms: self.first_run_at_unix_ms,
        })
    }
}

pub(crate) fn apply_job_set(
    connection: &mut Connection,
    set: &CleanupJobSet,
    now_unix_ms: u64,
) -> Result<CleanupJobSetResult, StoreError> {
    set.validate()?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    for policy in &set.policies {
        let bytes = serde_json::to_vec(policy).map_err(|_| StoreError::InvalidCleanupJobSet)?;
        let revision = to_i64(policy.revision)?;
        let existing: Option<Vec<u8>> = transaction
            .query_row(
                "SELECT policy FROM cleanup_policy_revisions
                 WHERE policy_id = ?1 AND revision = ?2",
                params![policy.id, revision],
                |row| row.get(0),
            )
            .optional()?;
        match existing {
            Some(existing) if existing != bytes => return Err(StoreError::CleanupPolicyConflict),
            Some(_) => {}
            None => {
                transaction.execute(
                    "INSERT INTO cleanup_policy_revisions
                     (policy_id, revision, policy, recorded_at_unix_ms)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![policy.id, revision, bytes, to_i64(now_unix_ms)?],
                )?;
            }
        }
    }

    for job in &set.jobs {
        let Some(policy) = load_policy(&transaction, &job.policy_id, job.policy_revision)? else {
            return Err(StoreError::CleanupPolicyMissing);
        };
        if policy.job != job.kind {
            return Err(StoreError::CleanupKindMismatch);
        }
        if let Some(existing) = load_job_row(&transaction, &job.id)?
            && job.policy_revision < existing.policy_revision
        {
            return Err(StoreError::CleanupJobRevisionRegression);
        }
        transaction.execute(
            "INSERT INTO cleanup_jobs
             (job_id, policy_id, policy_revision, kind, interval_ms,
              first_run_at_unix_ms, enabled, updated_at_unix_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(job_id) DO UPDATE SET
               policy_id = excluded.policy_id,
               policy_revision = excluded.policy_revision,
               kind = excluded.kind,
               interval_ms = excluded.interval_ms,
               first_run_at_unix_ms = excluded.first_run_at_unix_ms,
               enabled = excluded.enabled,
               updated_at_unix_ms = excluded.updated_at_unix_ms",
            params![
                job.id,
                job.policy_id,
                to_i64(job.policy_revision)?,
                job.kind.as_str(),
                to_i64(job.interval_ms)?,
                to_i64(job.first_run_at_unix_ms)?,
                if job.enabled { 1 } else { 0 },
                to_i64(now_unix_ms)?
            ],
        )?;
    }
    transaction.commit()?;
    Ok(CleanupJobSetResult {
        policy_revisions: set.policies.len(),
        jobs: set.jobs.len(),
    })
}

pub(crate) fn claim_due(
    connection: &mut Connection,
    now_unix_ms: u64,
) -> Result<Vec<CleanupRunView>, StoreError> {
    let jobs = load_job_rows(connection)?;
    let mut claimed = Vec::new();
    for job in jobs {
        if !job.enabled {
            continue;
        }
        let Some(schedule) = job.schedule() else {
            continue;
        };
        let Some(slot) = schedule.due_at(now_unix_ms) else {
            continue;
        };
        if let CleanupClaim::Claimed { run } =
            claim_slot(connection, &job.job_id, slot, now_unix_ms)?
        {
            claimed.push(*run);
        }
    }
    Ok(claimed)
}

pub(crate) fn claim_slot(
    connection: &mut Connection,
    job_id: &str,
    scheduled_at_unix_ms: u64,
    now_unix_ms: u64,
) -> Result<CleanupClaim, StoreError> {
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let job = load_job_row(&transaction, job_id)?.ok_or(StoreError::CleanupJobMissing)?;
    if !job.enabled {
        return Err(StoreError::CleanupJobDisabled);
    }
    let schedule = job.schedule().ok_or(StoreError::InvalidCleanupJobSet)?;
    let scheduled_at = to_i64(scheduled_at_unix_ms)?;
    let first_run_at = to_i64(schedule.first_run_at_unix_ms)?;
    let interval = to_i64(schedule.interval.get())?;
    if scheduled_at < first_run_at || (scheduled_at - first_run_at) % interval != 0 {
        return Err(StoreError::CleanupSlotInvalid);
    }

    if let Some(run) = find_run(&transaction, job_id, scheduled_at_unix_ms)? {
        transaction.commit()?;
        return Ok(CleanupClaim::Duplicate {
            job_id: run.job_id,
            scheduled_at_unix_ms: run.scheduled_at_unix_ms,
        });
    }
    if let Some(run_id) = active_run_id(&transaction, job_id)? {
        transaction.commit()?;
        return Ok(CleanupClaim::InProgress {
            job_id: job_id.to_owned(),
            run_id,
        });
    }

    let last_slot: Option<i64> = transaction.query_row(
        "SELECT MAX(scheduled_at_unix_ms) FROM cleanup_runs WHERE job_id = ?1",
        [job_id],
        |row| row.get(0),
    )?;
    let skipped_slots = match last_slot {
        Some(last) if scheduled_at > last => (scheduled_at - last) / interval - 1,
        Some(_) => return Err(StoreError::CleanupSlotNotCurrent),
        None => (scheduled_at - first_run_at) / interval,
    };

    transaction.execute(
        "INSERT INTO cleanup_runs
         (job_id, scheduled_at_unix_ms, policy_id, policy_revision, state,
          claimed_at_unix_ms, skipped_slots)
         VALUES (?1, ?2, ?3, ?4, 'claimed', ?5, ?6)",
        params![
            job_id,
            scheduled_at,
            job.policy_id,
            to_i64(job.policy_revision)?,
            to_i64(now_unix_ms)?,
            skipped_slots
        ],
    )?;
    let run = load_run(&transaction, transaction.last_insert_rowid())?
        .ok_or(StoreError::CorruptCleanupRun)?;
    transaction.commit()?;
    Ok(CleanupClaim::Claimed { run: Box::new(run) })
}

pub(crate) fn subject_claims(
    connection: &Connection,
) -> Result<BTreeMap<String, String>, StoreError> {
    let mut statement = connection.prepare(
        "SELECT claims.subject_id, claims.policy_id
         FROM cleanup_subject_claims AS claims
         JOIN cleanup_runs AS runs ON runs.run_id = claims.run_id
         WHERE runs.state = 'claimed'",
    )?;
    let rows = statement.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    let mut claims = BTreeMap::new();
    for row in rows {
        let (subject, policy) = row?;
        claims.insert(subject, policy);
    }
    Ok(claims)
}

pub(crate) fn record_preview(
    connection: &mut Connection,
    run_id: i64,
    outcome: &CleanupRunOutcome,
    matched_subjects: &[String],
) -> Result<(), StoreError> {
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let state: Option<String> = transaction
        .query_row(
            "SELECT state FROM cleanup_runs WHERE run_id = ?1",
            [run_id],
            |row| row.get(0),
        )
        .optional()?;
    if state.as_deref() != Some(CleanupRunState::Claimed.as_str()) {
        return Err(StoreError::CleanupRunNotActive);
    }
    let counts = serde_json::to_vec(&outcome.counts).map_err(|_| StoreError::CorruptCleanupRun)?;
    let reasons =
        serde_json::to_vec(&outcome.reason_counts).map_err(|_| StoreError::CorruptCleanupRun)?;
    transaction.execute(
        "UPDATE cleanup_runs SET
           evaluated_at_unix_ms = ?1,
           snapshot_captured_at_unix_ms = ?2,
           snapshot_age_ms = ?3,
           snapshot_stale = ?4,
           source_node = ?5,
           source_session = ?6,
           counts_json = ?7,
           reason_counts_json = ?8
         WHERE run_id = ?9 AND state = 'claimed'",
        params![
            to_i64(outcome.evaluated_at_unix_ms)?,
            to_i64(outcome.snapshot_captured_at_unix_ms)?,
            to_i64(outcome.snapshot_age_ms)?,
            if outcome.snapshot_stale { 1 } else { 0 },
            outcome.source_node,
            outcome.source_session,
            counts,
            reasons,
            run_id
        ],
    )?;
    transaction.execute(
        "DELETE FROM cleanup_subject_claims WHERE run_id = ?1",
        [run_id],
    )?;
    for subject in matched_subjects {
        if subject.trim().is_empty() || subject.len() > 256 {
            return Err(StoreError::InvalidCleanupJobSet);
        }
        transaction.execute(
            "INSERT INTO cleanup_subject_claims
             (subject_id, run_id, policy_id, claimed_at_unix_ms)
             VALUES (?1, ?2, (SELECT policy_id FROM cleanup_runs WHERE run_id = ?2), ?3)
             ON CONFLICT(subject_id) DO NOTHING",
            params![subject, run_id, to_i64(outcome.evaluated_at_unix_ms)?],
        )?;
        if transaction.changes() == 0 {
            return Err(StoreError::CleanupSubjectConflict);
        }
    }
    transaction.commit()?;
    Ok(())
}

pub(crate) fn finish_run(
    connection: &mut Connection,
    run_id: i64,
    state: CleanupRunState,
    now_unix_ms: u64,
    error: Option<&str>,
) -> Result<CleanupRunView, StoreError> {
    if !state.is_terminal() {
        return Err(StoreError::CleanupRunNotActive);
    }
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let current: Option<String> = transaction
        .query_row(
            "SELECT state FROM cleanup_runs WHERE run_id = ?1",
            [run_id],
            |row| row.get(0),
        )
        .optional()?;
    if current.as_deref() != Some(CleanupRunState::Claimed.as_str()) {
        return Err(StoreError::CleanupRunNotActive);
    }
    transaction.execute(
        "UPDATE cleanup_runs SET state = ?1, finished_at_unix_ms = ?2, error = ?3
         WHERE run_id = ?4 AND state = 'claimed'",
        params![state.as_str(), to_i64(now_unix_ms)?, error, run_id],
    )?;
    transaction.execute(
        "DELETE FROM cleanup_subject_claims WHERE run_id = ?1",
        [run_id],
    )?;
    let run = load_run(&transaction, run_id)?.ok_or(StoreError::CleanupRunMissing)?;
    transaction.commit()?;
    Ok(run)
}

pub(crate) fn run_tick(
    connection: &mut Connection,
    observation: &CleanupObservation,
    now_unix_ms: u64,
    history_limit: usize,
) -> Result<CleanupTickResult, StoreError> {
    observation
        .validate()
        .map_err(|_| StoreError::InvalidCleanupObservation)?;
    let claimed = claim_due(connection, now_unix_ms)?;
    let mut completed_runs = Vec::new();
    let mut failed_runs = Vec::new();

    for run in &claimed {
        let Some(policy) = load_policy(connection, &run.policy_id, run.policy_revision)? else {
            failed_runs.push(finish_run(
                connection,
                run.run_id,
                CleanupRunState::Failed,
                now_unix_ms,
                Some("policy revision is missing"),
            )?);
            continue;
        };
        let claims = subject_claims(connection)?;
        let preview = observation.preview(&policy, now_unix_ms, &claims);
        let outcome = CleanupRunOutcome::from_preview(observation, &preview, now_unix_ms);
        let matched: Vec<String> = preview.preview.claims().into_keys().collect();
        if let Err(error) = record_preview(connection, run.run_id, &outcome, &matched) {
            failed_runs.push(finish_run(
                connection,
                run.run_id,
                CleanupRunState::Failed,
                now_unix_ms,
                Some(&format!("{error:?}")),
            )?);
            continue;
        }
        // Claims stay recorded, and active, until every due job has evaluated.
        // This is what makes overlap detection durable across a crash.
        completed_runs.push(run.run_id);
    }

    let mut completed = Vec::new();
    for run_id in completed_runs {
        completed.push(finish_run(
            connection,
            run_id,
            CleanupRunState::Completed,
            now_unix_ms,
            None,
        )?);
    }
    let jobs = job_contract(connection, now_unix_ms, history_limit)?;
    Ok(CleanupTickResult {
        generated_at_unix_ms: now_unix_ms,
        claimed,
        completed,
        failed: failed_runs,
        jobs,
    })
}

pub(crate) fn job_contract(
    connection: &Connection,
    now_unix_ms: u64,
    history_limit: usize,
) -> Result<CleanupJobsContract, StoreError> {
    let jobs = load_job_rows(connection)?;
    let mut views = Vec::with_capacity(jobs.len());
    for job in jobs {
        let schedule = job.schedule().ok_or(StoreError::InvalidCleanupJobSet)?;
        let active_run = load_active_run(connection, &job.job_id)?;
        let last_outcome = load_last_outcome(connection, &job.job_id)?;
        let recent_runs = load_recent_runs(connection, &job.job_id, history_limit)?;
        let last_slot: Option<i64> = connection.query_row(
            "SELECT MAX(scheduled_at_unix_ms) FROM cleanup_runs WHERE job_id = ?1",
            [&job.job_id],
            |row| row.get(0),
        )?;
        let current_slot = schedule.due_at(now_unix_ms);
        let missed_slots = match (current_slot, last_slot) {
            (Some(current), Some(last)) if current > last as u64 => {
                (current - last as u64) / job.interval_ms - 1
            }
            (Some(current), None) => (current - schedule.first_run_at_unix_ms) / job.interval_ms,
            _ => 0,
        };
        let policy_name =
            load_policy(connection, &job.policy_id, job.policy_revision)?.map(|policy| policy.name);
        views.push(CleanupJobView {
            job_id: job.job_id,
            policy_id: job.policy_id,
            policy_revision: job.policy_revision,
            policy_name,
            kind: job.kind,
            enabled: job.enabled,
            schedule: CleanupScheduleView {
                interval_ms: job.interval_ms,
                first_run_at_unix_ms: schedule.first_run_at_unix_ms,
                current_slot_at_unix_ms: current_slot,
                next_run_at_unix_ms: job.enabled.then(|| schedule.next_run_at(now_unix_ms)),
                missed_slots,
            },
            active_run,
            last_outcome,
            recent_runs,
        });
    }
    Ok(CleanupJobsContract {
        contract: CLEANUP_JOBS_CONTRACT,
        schema_version: CLEANUP_JOBS_SCHEMA_VERSION,
        dry_run: true,
        generated_at_unix_ms: now_unix_ms,
        catch_up: CleanupCatchUpPolicy {
            mode: CLEANUP_CATCH_UP_MODE,
            backfill: false,
            detail: "A tick claims only the latest scheduled slot per job. \
                     Slots missed while the Controller was down are counted in \
                     schedule.missedSlots and the run's skippedSlots, never replayed.",
        },
        jobs: views,
    })
}

pub(crate) fn load_policy(
    connection: &Connection,
    policy_id: &str,
    revision: u64,
) -> Result<Option<CleanupPolicy>, StoreError> {
    let bytes: Option<Vec<u8>> = connection
        .query_row(
            "SELECT policy FROM cleanup_policy_revisions
             WHERE policy_id = ?1 AND revision = ?2",
            params![policy_id, to_i64(revision)?],
            |row| row.get(0),
        )
        .optional()?;
    let Some(bytes) = bytes else {
        return Ok(None);
    };
    let policy: CleanupPolicy =
        serde_json::from_slice(&bytes).map_err(|_| StoreError::CorruptCleanupRun)?;
    if policy.id != policy_id || policy.revision != revision {
        return Err(StoreError::CorruptCleanupRun);
    }
    Ok(Some(policy))
}

fn validate_id(id: &str) -> Result<(), StoreError> {
    if id.trim().is_empty() || id.len() > MAX_ID_BYTES {
        return Err(StoreError::InvalidCleanupJobSet);
    }
    Ok(())
}

fn reason_counts(preview: &CleanupPreview) -> BTreeMap<String, u64> {
    let mut counts = BTreeMap::new();
    for candidate in &preview.candidates {
        for reason in &candidate.reasons {
            *counts.entry(reason.code.to_owned()).or_insert(0) += 1;
        }
    }
    counts
}

fn load_job_rows(connection: &Connection) -> Result<Vec<JobRow>, StoreError> {
    let mut statement = connection.prepare(
        "SELECT job_id, policy_id, policy_revision, kind, interval_ms,
                first_run_at_unix_ms, enabled
         FROM cleanup_jobs ORDER BY job_id",
    )?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, i64>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, i64>(4)?,
            row.get::<_, i64>(5)?,
            row.get::<_, i64>(6)?,
        ))
    })?;
    let mut jobs = Vec::new();
    for row in rows {
        let (job_id, policy_id, policy_revision, kind, interval_ms, first_run_at, enabled) = row?;
        let Some(kind) = CleanupJobKind::parse(&kind) else {
            return Err(StoreError::CorruptCleanupRun);
        };
        if interval_ms <= 0 || policy_revision <= 0 || first_run_at < 0 {
            return Err(StoreError::CorruptCleanupRun);
        }
        jobs.push(JobRow {
            job_id,
            policy_id,
            policy_revision: policy_revision as u64,
            kind,
            interval_ms: interval_ms as u64,
            first_run_at_unix_ms: first_run_at as u64,
            enabled: enabled != 0,
        });
    }
    Ok(jobs)
}

fn load_job_row(connection: &Connection, job_id: &str) -> Result<Option<JobRow>, StoreError> {
    let row: Option<(String, String, i64, String, i64, i64, i64)> = connection
        .query_row(
            "SELECT job_id, policy_id, policy_revision, kind, interval_ms,
                    first_run_at_unix_ms, enabled
             FROM cleanup_jobs WHERE job_id = ?1",
            [job_id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                ))
            },
        )
        .optional()?;
    let Some((job_id, policy_id, revision, kind, interval, first, enabled)) = row else {
        return Ok(None);
    };
    let Some(kind) = CleanupJobKind::parse(&kind) else {
        return Err(StoreError::CorruptCleanupRun);
    };
    if revision <= 0 || interval <= 0 {
        return Err(StoreError::CorruptCleanupRun);
    }
    Ok(Some(JobRow {
        job_id,
        policy_id,
        policy_revision: revision as u64,
        kind,
        interval_ms: interval as u64,
        first_run_at_unix_ms: first as u64,
        enabled: enabled != 0,
    }))
}

fn find_run(
    connection: &Connection,
    job_id: &str,
    scheduled_at_unix_ms: u64,
) -> Result<Option<CleanupRunView>, StoreError> {
    let run_id: Option<i64> = connection
        .query_row(
            "SELECT run_id FROM cleanup_runs
             WHERE job_id = ?1 AND scheduled_at_unix_ms = ?2",
            params![job_id, to_i64(scheduled_at_unix_ms)?],
            |row| row.get(0),
        )
        .optional()?;
    match run_id {
        Some(run_id) => load_run(connection, run_id),
        None => Ok(None),
    }
}

fn active_run_id(connection: &Connection, job_id: &str) -> Result<Option<i64>, StoreError> {
    Ok(connection
        .query_row(
            "SELECT run_id FROM cleanup_runs
             WHERE job_id = ?1 AND state = 'claimed'
             ORDER BY run_id DESC LIMIT 1",
            [job_id],
            |row| row.get(0),
        )
        .optional()?)
}

fn load_active_run(
    connection: &Connection,
    job_id: &str,
) -> Result<Option<CleanupRunView>, StoreError> {
    let run_id = active_run_id(connection, job_id)?;
    match run_id {
        Some(run_id) => load_run(connection, run_id),
        None => Ok(None),
    }
}

fn load_last_outcome(
    connection: &Connection,
    job_id: &str,
) -> Result<Option<CleanupRunView>, StoreError> {
    let run_id: Option<i64> = connection
        .query_row(
            "SELECT run_id FROM cleanup_runs
             WHERE job_id = ?1 AND state != 'claimed'
             ORDER BY scheduled_at_unix_ms DESC, run_id DESC LIMIT 1",
            [job_id],
            |row| row.get(0),
        )
        .optional()?;
    match run_id {
        Some(run_id) => load_run(connection, run_id),
        None => Ok(None),
    }
}

fn load_recent_runs(
    connection: &Connection,
    job_id: &str,
    limit: usize,
) -> Result<Vec<CleanupRunView>, StoreError> {
    let limit = i64::try_from(limit.max(1)).map_err(|_| StoreError::CorruptCleanupRun)?;
    let mut statement = connection.prepare(
        "SELECT run_id FROM cleanup_runs
         WHERE job_id = ?1
         ORDER BY scheduled_at_unix_ms DESC, run_id DESC LIMIT ?2",
    )?;
    let rows = statement.query_map(params![job_id, limit], |row| row.get::<_, i64>(0))?;
    let mut runs = Vec::new();
    for row in rows {
        let run_id = row?;
        runs.push(load_run(connection, run_id)?.ok_or(StoreError::CorruptCleanupRun)?);
    }
    Ok(runs)
}

type RunRow = (
    i64,
    String,
    i64,
    String,
    i64,
    String,
    i64,
    Option<i64>,
    i64,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    Option<String>,
    Option<String>,
    Option<Vec<u8>>,
    Option<Vec<u8>>,
    Option<String>,
);

pub(crate) fn load_run(
    connection: &Connection,
    run_id: i64,
) -> Result<Option<CleanupRunView>, StoreError> {
    let row: Option<RunRow> = connection
        .query_row(
            "SELECT run_id, job_id, scheduled_at_unix_ms, policy_id, policy_revision,
                    state, claimed_at_unix_ms, finished_at_unix_ms, skipped_slots,
                    evaluated_at_unix_ms, snapshot_captured_at_unix_ms, snapshot_age_ms,
                    snapshot_stale, source_node, source_session, counts_json,
                    reason_counts_json, error
             FROM cleanup_runs WHERE run_id = ?1",
            [run_id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                    row.get(8)?,
                    row.get(9)?,
                    row.get(10)?,
                    row.get(11)?,
                    row.get(12)?,
                    row.get(13)?,
                    row.get(14)?,
                    row.get(15)?,
                    row.get(16)?,
                    row.get(17)?,
                ))
            },
        )
        .optional()?;
    let Some((
        run_id,
        job_id,
        scheduled_at,
        policy_id,
        policy_revision,
        state,
        claimed_at,
        finished_at,
        skipped_slots,
        evaluated_at,
        snapshot_captured,
        snapshot_age,
        snapshot_stale,
        source_node,
        source_session,
        counts_json,
        reason_counts_json,
        error,
    )) = row
    else {
        return Ok(None);
    };
    let Some(state) = CleanupRunState::parse(&state) else {
        return Err(StoreError::CorruptCleanupRun);
    };
    if scheduled_at < 0
        || policy_revision <= 0
        || claimed_at < 0
        || skipped_slots < 0
        || finished_at.is_some_and(|value| value < 0)
        || snapshot_age.is_some_and(|value| value < 0)
    {
        return Err(StoreError::CorruptCleanupRun);
    }
    let counts = counts_json
        .map(|bytes| serde_json::from_slice(&bytes))
        .transpose()
        .map_err(|_| StoreError::CorruptCleanupRun)?;
    let reason_counts = reason_counts_json
        .map(|bytes| serde_json::from_slice(&bytes))
        .transpose()
        .map_err(|_| StoreError::CorruptCleanupRun)?;

    Ok(Some(CleanupRunView {
        run_id,
        job_id,
        scheduled_at_unix_ms: scheduled_at as u64,
        policy_id,
        policy_revision: policy_revision as u64,
        state,
        claimed_at_unix_ms: claimed_at as u64,
        finished_at_unix_ms: finished_at.map(|value| value as u64),
        skipped_slots: skipped_slots as u64,
        evaluated_at_unix_ms: evaluated_at.map(|value| value as u64),
        snapshot_captured_at_unix_ms: snapshot_captured.map(|value| value as u64),
        snapshot_age_ms: snapshot_age.map(|value| value as u64),
        snapshot_stale: snapshot_stale.map(|value| value != 0),
        source_node,
        source_session,
        counts,
        reason_counts,
        error,
    }))
}

fn to_i64(value: u64) -> Result<i64, StoreError> {
    i64::try_from(value).map_err(|_| StoreError::InvalidCleanupJobSet)
}
