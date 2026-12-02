//! Operator- and player-triggered backup work, claimed by a node's Backup
//! plugin over the authenticated bridge.
//!
//! A job is one unit of work for one node: `capture`, `restore`, `cleanup`
//! (dry-run or archive-first apply) or `schedules` (install a schedule file).
//! The operator (or a rank-checked player command, or the unattended cleanup
//! scheduler) creates it; the node named in it claims it with a lease, runs it
//! on its game thread and reports one result. Cleanup asks the Controller for
//! its plan twice (before and after archiving) so the F17 evaluator and its
//! archive-before-removal gate decide what may be removed, F20 subject claims
//! keep two runs off one subject, and a per-run cap bounds removals.
//!
//! Tables are created with `CREATE TABLE IF NOT EXISTS` on open (planned to
//! become schema v8 in the store chain, the same pattern as L5's v7). The vault
//! and its journals stay authoritative for what the world did; a job records
//! what was asked and what the node reported.

use crate::backup::is_safe_id;
use crate::backup_index::ScheduleFile;
use crate::cleanup::{CleanupAction, CleanupJobKind, CleanupPolicy};
use crate::cleanup_jobs::{self, CleanupRunOutcome, CleanupRunState};
use crate::cleanup_observation::CleanupObservation;
use crate::terrain::{TerrainCellRef, TerrainRules};
use heimdall_authority::NodeId;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;

const APPLICATION_ID: i32 = 0x48524D4E;
const BASE_SCHEMA_VERSION: i32 = 6;
pub const LEASE_MS: u64 = 10 * 60 * 1000;
pub const MAX_ATTEMPTS: i64 = 3;
pub const MAX_REMOVALS_CAP: u32 = 50;
pub const DEFAULT_MAX_REMOVALS: u32 = 10;
pub const PLAN_SCHEMA: &str = "heimdall.backup.cleanup-plan/1";

pub const JOBS_MIGRATION: &str = "
CREATE TABLE IF NOT EXISTS backup_jobs (
    job_id TEXT PRIMARY KEY CHECK (length(job_id) = 36),
    node TEXT NOT NULL CHECK (length(node) BETWEEN 1 AND 64),
    kind TEXT NOT NULL CHECK (kind IN ('capture', 'restore', 'cleanup', 'schedules', 'terrain', 'refresh', 'capture-all')),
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
CREATE INDEX IF NOT EXISTS backup_jobs_node_state ON backup_jobs (node, state, created_unix_ms);";

/// L2-11 adds the `terrain` kind, L2-12 the `refresh` kind and L2-25 the
/// `capture-all` kind. A store created before them has an older CHECK list, which SQLite cannot alter in place: copy
/// the rows into a table with the new list (same columns, same order), inside one
/// immediate transaction.
const TERRAIN_KIND_UPGRADE: &str = "
CREATE TABLE backup_jobs_l211 (
    job_id TEXT PRIMARY KEY CHECK (length(job_id) = 36),
    node TEXT NOT NULL CHECK (length(node) BETWEEN 1 AND 64),
    kind TEXT NOT NULL CHECK (kind IN ('capture', 'restore', 'cleanup', 'schedules', 'terrain', 'refresh', 'capture-all')),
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
INSERT INTO backup_jobs_l211 (job_id, node, kind, request, requested_by, idempotency_key, state, attempts,
    created_unix_ms, claimed_unix_ms, claim_session, lease_until_unix_ms, plan_subjects, finished_unix_ms, outcome, result)
SELECT job_id, node, kind, request, requested_by, idempotency_key, state, attempts,
    created_unix_ms, claimed_unix_ms, claim_session, lease_until_unix_ms, plan_subjects, finished_unix_ms, outcome, result
FROM backup_jobs;
DROP TABLE backup_jobs;
ALTER TABLE backup_jobs_l211 RENAME TO backup_jobs;
CREATE INDEX IF NOT EXISTS backup_jobs_node_state ON backup_jobs (node, state, created_unix_ms);";

fn jobs_table_has_terrain(connection: &Connection) -> rusqlite::Result<bool> {
    let sql: String = connection.query_row(
        "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'backup_jobs'",
        [],
        |row| row.get(0),
    )?;
    // The newest kind: a table that has it has every older one too.
    Ok(sql.contains("'capture-all'"))
}

fn ensure_terrain_kind(connection: &mut Connection) -> rusqlite::Result<()> {
    if jobs_table_has_terrain(connection)? {
        return Ok(());
    }
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // Another process may have upgraded it while this one waited for the lock.
    if !jobs_table_has_terrain(&transaction)? {
        transaction.execute_batch(TERRAIN_KIND_UPGRADE)?;
    }
    transaction.commit()
}

/// What the operator (or a player command, or the scheduler) asks for.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
// Jobs are created a handful at a time; the policy-carrying variant's size does not matter.
#[allow(clippy::large_enum_variant)]
pub enum JobRequest {
    /// Capture one grid group into a verified archive.
    Capture {
        node: String,
        entity_id: String,
        #[serde(default)]
        link_type: Option<String>,
    },
    /// Restore an archive: `original` (default), `forced`, `near-player` or `near-position`.
    Restore {
        node: String,
        archive_id: String,
        #[serde(default)]
        placement: Option<String>,
        #[serde(default)]
        player: Option<String>,
        #[serde(default)]
        position: Option<[f64; 3]>,
        /// `player` or `admin`. A job requested by `player:...` follows the player
        /// rules in the Backup plugin (one restore per backup, cooldown) unless this
        /// is `admin`, which only `backup.restore.any` sets (L2-10).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<String>,
    },
    /// Cleanup with a policy: `dry-run` or archive-first `apply`.
    Cleanup {
        node: String,
        policy: CleanupPolicy,
        mode: String,
        #[serde(default)]
        max_removals: Option<u32>,
        /// Set by the unattended scheduler: the F20 run this job carries out.
        #[serde(default)]
        run_id: Option<i64>,
    },
    /// Install a schedule file on the node (enable or disable schedules).
    Schedules { node: String, file: ScheduleFile },
    /// Terrain (voxel) reset, L2-11. `preview` changes nothing; `apply` resets only
    /// the listed cells, which the Controller took from a finished preview of the
    /// same node under the same settings revision and filtered to the node's own
    /// sector. The plugin rechecks every cell live before it touches it.
    Terrain {
        node: String,
        mode: String,
        settings: TerrainRules,
        settings_revision: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        preview_job_id: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        cells: Vec<TerrainCellRef>,
    },
    /// Block refresh on spawn, L2-12. `configure` installs the node's settings
    /// (`heimdall.refresh.settings/1`); `status`, `catalog`, `log` and
    /// `sweep-preview` change nothing; `sweep-apply` fixes the listed live grids,
    /// taken from a finished sweep preview of the same node and settings revision.
    Refresh {
        node: String,
        mode: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        settings: Option<JsonValue>,
        settings_revision: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        preview_job_id: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        grids: Vec<String>,
    },
    /// L2-25 (BACKUP-SCHEDULES.md section 3): a whole-server backup of every player
    /// grid group (`scope: players`), or only the retention pass (`retention-only`).
    /// `runId` is 32 hex characters the Controller makes; archives are
    /// `a-<runId>-<n>`. `retention` is the server's effective settings when the job
    /// was queued (section 5), so the node never needs to read them itself.
    CaptureAll {
        node: String,
        trigger: String,
        scope: String,
        run_id: String,
        #[serde(default)]
        retention: CaptureAllRetention,
    },
}

/// The `trigger` values of a `capture-all` job.
pub const CAPTURE_ALL_TRIGGERS: [&str; 3] = ["manual", "schedule", "before-restart"];
/// The `scope` values of a `capture-all` job.
pub const CAPTURE_ALL_SCOPES: [&str; 2] = ["players", "retention-only"];

/// Retention for whole-server archives (BACKUP-SCHEDULES.md section 5), copied
/// from the effective backup settings when the job is queued.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CaptureAllRetention {
    /// Whole-server archives kept per grid, 1 to 100.
    pub keep_count: u32,
    /// 0 to 365; 0 is no age limit.
    pub keep_days: u32,
    /// 0 to 10000; 0 is no cap.
    #[serde(rename = "vaultCapGiB")]
    pub vault_cap_gib: u32,
}

impl Default for CaptureAllRetention {
    fn default() -> Self {
        Self {
            keep_count: 5,
            keep_days: 14,
            vault_cap_gib: 0,
        }
    }
}

/// A `runId`: 32 lowercase hex characters.
pub fn is_run_id(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// A fresh `runId` for a `capture-all` job.
pub fn new_run_id() -> String {
    let mut bytes = [0u8; 16];
    getrandom(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

impl JobRequest {
    pub fn node(&self) -> &str {
        match self {
            Self::Capture { node, .. }
            | Self::Restore { node, .. }
            | Self::Cleanup { node, .. }
            | Self::Schedules { node, .. }
            | Self::Terrain { node, .. }
            | Self::Refresh { node, .. }
            | Self::CaptureAll { node, .. } => node,
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Self::Capture { .. } => "capture",
            Self::Restore { .. } => "restore",
            Self::Cleanup { .. } => "cleanup",
            Self::Schedules { .. } => "schedules",
            Self::Terrain { .. } => "terrain",
            Self::Refresh { .. } => "refresh",
            Self::CaptureAll { .. } => "capture-all",
        }
    }

    /// Reject anything a node should never be asked to do.
    pub fn validate(&self) -> Result<(), JobError> {
        if NodeId::new(self.node()).is_none_or(|node| node.as_str() != self.node()) {
            return Err(JobError::Invalid("node"));
        }
        match self {
            Self::Capture {
                entity_id,
                link_type,
                ..
            } => {
                if entity_id.is_empty()
                    || entity_id.len() > 20
                    || !entity_id.bytes().all(|b| b.is_ascii_digit())
                {
                    return Err(JobError::Invalid("entityId"));
                }
                link(link_type)?;
            }
            Self::Restore {
                archive_id,
                placement,
                player,
                position,
                limit,
                ..
            } => {
                if !is_safe_id(archive_id) {
                    return Err(JobError::Invalid("archiveId"));
                }
                if !matches!(limit.as_deref(), None | Some("player" | "admin")) {
                    return Err(JobError::Invalid("limit"));
                }
                match placement.as_deref().unwrap_or("original") {
                    "original" | "forced" => {}
                    "near-player" => {
                        if !player.as_deref().is_some_and(player_key) {
                            return Err(JobError::Invalid("player"));
                        }
                    }
                    "near-position" => {
                        if !position.is_some_and(|p| p.iter().all(|v| v.is_finite())) {
                            return Err(JobError::Invalid("position"));
                        }
                    }
                    _ => return Err(JobError::Invalid("placement")),
                }
            }
            Self::Cleanup {
                policy,
                mode,
                max_removals,
                ..
            } => {
                if policy.job != CleanupJobKind::GridGroups {
                    return Err(JobError::Invalid("policy.job"));
                }
                policy
                    .filters
                    .validate_exemptions()
                    .map_err(JobError::CleanupPolicyInvalid)?;
                match mode.as_str() {
                    "dry-run" => {}
                    "apply" => {
                        // Archive-first is not optional for an apply.
                        if !policy.archive_before_removal {
                            return Err(JobError::ArchiveFirstRequired);
                        }
                    }
                    _ => return Err(JobError::Invalid("mode")),
                }
                if max_removals.is_some_and(|n| n == 0 || n > MAX_REMOVALS_CAP) {
                    return Err(JobError::Invalid("maxRemovals"));
                }
            }
            Self::Schedules { file, .. } => {
                if file.schema != "heimdall.backup.schedules/1" {
                    return Err(JobError::Invalid("file.schema"));
                }
                for schedule in &file.schedules {
                    if !is_safe_id(&schedule.id) || schedule.id.len() > 40 {
                        return Err(JobError::Invalid("file.schedules.id"));
                    }
                }
            }
            Self::Terrain {
                mode,
                settings,
                preview_job_id,
                cells,
                ..
            } => {
                settings.validate().map_err(JobError::Invalid)?;
                match mode.as_str() {
                    "preview" => {
                        if preview_job_id.is_some() || !cells.is_empty() {
                            return Err(JobError::Invalid("cells"));
                        }
                    }
                    "apply" => {
                        if !preview_job_id
                            .as_deref()
                            .is_some_and(|id| id.len() == 36 && id.starts_with("job-"))
                        {
                            return Err(JobError::Invalid("previewJobId"));
                        }
                        if cells.is_empty() || cells.len() > crate::terrain::MAX_CELLS {
                            return Err(JobError::Invalid("cells"));
                        }
                        if !cells
                            .iter()
                            .all(|cell| crate::terrain::is_cell_id(&cell.id))
                        {
                            return Err(JobError::Invalid("cells.id"));
                        }
                    }
                    _ => return Err(JobError::Invalid("mode")),
                }
            }
            Self::Refresh {
                mode,
                settings,
                preview_job_id,
                grids,
                ..
            } => {
                if !crate::refresh::MODES.contains(&mode.as_str()) {
                    return Err(JobError::Invalid("mode"));
                }
                if mode == "configure" {
                    if !settings.as_ref().is_some_and(|s| {
                        s["schema"] == crate::refresh::SETTINGS_SCHEMA && s.is_object()
                    }) {
                        return Err(JobError::Invalid("settings"));
                    }
                } else if settings.is_some() {
                    return Err(JobError::Invalid("settings"));
                }
                if mode == "sweep-apply" {
                    if !preview_job_id
                        .as_deref()
                        .is_some_and(|id| id.len() == 36 && id.starts_with("job-"))
                    {
                        return Err(JobError::Invalid("previewJobId"));
                    }
                    if grids.is_empty() || grids.len() > crate::refresh::MAX_SWEEP_GRIDS {
                        return Err(JobError::Invalid("grids"));
                    }
                    if !grids.iter().all(|g| crate::refresh::is_entity_id(g)) {
                        return Err(JobError::Invalid("grids.id"));
                    }
                } else if preview_job_id.is_some() || !grids.is_empty() {
                    return Err(JobError::Invalid("grids"));
                }
            }
            Self::CaptureAll {
                trigger,
                scope,
                run_id,
                retention,
                ..
            } => {
                if !CAPTURE_ALL_TRIGGERS.contains(&trigger.as_str()) {
                    return Err(JobError::Invalid("trigger"));
                }
                if !CAPTURE_ALL_SCOPES.contains(&scope.as_str()) {
                    return Err(JobError::Invalid("scope"));
                }
                if !is_run_id(run_id) {
                    return Err(JobError::Invalid("runId"));
                }
                if !(1..=100).contains(&retention.keep_count) {
                    return Err(JobError::Invalid("retention.keepCount"));
                }
                if retention.keep_days > 365 {
                    return Err(JobError::Invalid("retention.keepDays"));
                }
                if retention.vault_cap_gib > 10_000 {
                    return Err(JobError::Invalid("retention.vaultCapGiB"));
                }
            }
        }
        Ok(())
    }
}

fn link(value: &Option<String>) -> Result<(), JobError> {
    match value.as_deref() {
        None | Some("Physical") | Some("Mechanical") => Ok(()),
        _ => Err(JobError::Invalid("linkType")),
    }
}

/// `steam:<u64>` or `id:<i64>`.
fn player_key(value: &str) -> bool {
    let digits = value
        .strip_prefix("steam:")
        .or_else(|| value.strip_prefix("id:"))
        .unwrap_or("");
    !digits.is_empty() && digits.len() <= 20 && digits.bytes().all(|b| b.is_ascii_digit())
}

#[derive(Debug)]
pub enum JobError {
    Sqlite(rusqlite::Error),
    NotMigrated,
    Invalid(&'static str),
    ArchiveFirstRequired,
    IdempotencyConflict,
    NotFound,
    WrongNode,
    NotClaimedBySession,
    WrongKind,
    NotCancellable,
    ObservationInvalid(String),
    ClusterMismatch,
    SubjectConflict,
    CommandNotAuthorized(&'static str),
    NotOwner,
    /// L2-25: a `capture-all` is already queued or running on that server (its job id).
    CaptureAllRunning(String),
    /// L2-26: a cleanup policy's exemption list is out of range; names the field.
    CleanupPolicyInvalid(&'static str),
    Store(String),
}

impl JobError {
    /// HTTP status and error code. Codes, never internal detail.
    pub fn status_code(&self) -> (u16, &'static str) {
        match self {
            Self::Sqlite(_) | Self::Store(_) => (500, "backup-jobs-store"),
            Self::NotMigrated => (503, "backup-jobs-not-migrated"),
            Self::Invalid(_) => (400, "job-invalid"),
            Self::ArchiveFirstRequired => (400, "archive-first-required"),
            Self::IdempotencyConflict => (409, "idempotency-conflict"),
            Self::NotFound => (404, "job-not-found"),
            Self::WrongNode => (403, "job-for-another-node"),
            Self::NotClaimedBySession => (409, "job-not-claimed-by-this-session"),
            Self::WrongKind => (409, "job-wrong-kind"),
            Self::NotCancellable => (409, "job-not-cancellable"),
            Self::ObservationInvalid(_) => (422, "cleanup-observation-invalid"),
            Self::ClusterMismatch => (409, "cleanup-cluster-mismatch"),
            Self::SubjectConflict => (409, "cleanup-subject-conflict"),
            Self::CommandNotAuthorized(_) => (403, "command-not-authorized"),
            Self::NotOwner => (403, "not-your-grid"),
            Self::CaptureAllRunning(_) => (409, "capture-all-running"),
            Self::CleanupPolicyInvalid(_) => (400, "cleanup-policy-invalid"),
        }
    }
}

impl From<rusqlite::Error> for JobError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobView {
    pub job_id: String,
    pub node: String,
    pub kind: String,
    pub request: Value,
    pub requested_by: String,
    pub state: String,
    pub attempts: i64,
    pub created_unix_ms: u64,
    pub claimed_unix_ms: Option<u64>,
    pub lease_until_unix_ms: Option<u64>,
    pub plan_subjects: Vec<String>,
    pub finished_unix_ms: Option<u64>,
    pub outcome: Option<String>,
    pub result: Option<Value>,
}

pub struct BackupJobStore {
    connection: Connection,
    cluster: String,
}

fn new_job_id() -> String {
    let mut bytes = [0u8; 16];
    getrandom(&mut bytes);
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("job-{hex}")
}

/// Job ids only need to be unique; the OS RNG via a fresh SHA-256 of time,
/// process and a counter keeps this dependency-free.
fn getrandom(out: &mut [u8; 16]) {
    use sha2::{Digest, Sha256};
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seed = format!(
        "{now}:{}:{}:{:p}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::SeqCst),
        out
    );
    out.copy_from_slice(&Sha256::digest(seed.as_bytes())[..16]);
}

const COLUMNS: &str = "job_id, node, kind, request, requested_by, state, attempts, created_unix_ms,
    claimed_unix_ms, lease_until_unix_ms, plan_subjects, finished_unix_ms, outcome, result";

fn row_to_view(row: &rusqlite::Row) -> rusqlite::Result<JobView> {
    let request: String = row.get(3)?;
    let subjects: String = row.get(10)?;
    let result: Option<String> = row.get(13)?;
    let ms = |value: Option<i64>| value.map(|v| v as u64);
    Ok(JobView {
        job_id: row.get(0)?,
        node: row.get(1)?,
        kind: row.get(2)?,
        request: serde_json::from_str(&request).unwrap_or(Value::Null),
        requested_by: row.get(4)?,
        state: row.get(5)?,
        attempts: row.get(6)?,
        created_unix_ms: row.get::<_, i64>(7)? as u64,
        claimed_unix_ms: ms(row.get(8)?),
        lease_until_unix_ms: ms(row.get(9)?),
        plan_subjects: serde_json::from_str(&subjects).unwrap_or_default(),
        finished_unix_ms: ms(row.get(11)?),
        outcome: row.get(12)?,
        result: result.and_then(|text| serde_json::from_str(&text).ok()),
    })
}

fn load(connection: &Connection, job_id: &str) -> Result<Option<JobView>, JobError> {
    Ok(connection
        .query_row(
            &format!("SELECT {COLUMNS} FROM backup_jobs WHERE job_id = ?1"),
            [job_id],
            row_to_view,
        )
        .optional()?)
}

impl BackupJobStore {
    /// Opens an authority store (v6 or later) and ensures the job tables.
    pub fn open(path: &Path) -> Result<Self, JobError> {
        let connection = Connection::open(path)?;
        connection.busy_timeout(Duration::from_secs(2))?;
        connection.pragma_update(None, "trusted_schema", false)?;
        let application: i32 =
            connection.pragma_query_value(None, "application_id", |row| row.get(0))?;
        let version: i32 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if application != APPLICATION_ID || version < BASE_SCHEMA_VERSION {
            return Err(JobError::NotMigrated);
        }
        connection.execute_batch(JOBS_MIGRATION)?;
        let mut connection = connection;
        ensure_terrain_kind(&mut connection)?;
        let cluster: Vec<u8> = connection.query_row(
            "SELECT cluster FROM metadata WHERE singleton = 1",
            [],
            |row| row.get(0),
        )?;
        let cluster = cluster.iter().map(|b| format!("{b:02x}")).collect();
        Ok(Self {
            connection,
            cluster,
        })
    }

    pub fn cluster(&self) -> &str {
        &self.cluster
    }

    /// Queue a job. With an idempotency key, the same request returns the
    /// existing job (`replayed`); a different request under the key is refused.
    pub fn create(
        &mut self,
        request: &JobRequest,
        requested_by: &str,
        idempotency_key: Option<&str>,
        now: u64,
    ) -> Result<(JobView, bool), JobError> {
        request.validate()?;
        if idempotency_key.is_some_and(|key| key.is_empty() || key.len() > 128) {
            return Err(JobError::Invalid("idempotencyKey"));
        }
        let text = serde_json::to_string(request).map_err(|_| JobError::Invalid("request"))?;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(key) = idempotency_key {
            let existing: Option<(String, String, String)> = transaction
                .query_row(
                    "SELECT job_id, request, requested_by FROM backup_jobs WHERE idempotency_key = ?1",
                    [key],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()?;
            if let Some((job_id, stored, by)) = existing {
                if !same_request(&stored, &text) || by != requested_by {
                    return Err(JobError::IdempotencyConflict);
                }
                let view = load(&transaction, &job_id)?.ok_or(JobError::NotFound)?;
                transaction.commit()?;
                return Ok((view, true));
            }
        }
        if let JobRequest::CaptureAll { node, .. } = request {
            // One capture-all per server at a time (BACKUP-SCHEDULES.md section 2).
            if let Some(active) = active_capture_all(&transaction, node)? {
                return Err(JobError::CaptureAllRunning(active));
            }
        }
        let job_id = new_job_id();
        transaction.execute(
            "INSERT INTO backup_jobs (job_id, node, kind, request, requested_by, idempotency_key, state, created_unix_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'queued', ?7)",
            params![job_id, request.node(), request.kind(), text, requested_by, idempotency_key, now as i64],
        )?;
        let view = load(&transaction, &job_id)?.ok_or(JobError::NotFound)?;
        transaction.commit()?;
        Ok((view, false))
    }

    pub fn get(&self, job_id: &str) -> Result<JobView, JobError> {
        load(&self.connection, job_id)?.ok_or(JobError::NotFound)
    }

    /// L2-25: queue a `capture-all` for `node` with a fresh `runId`. With an
    /// idempotency key, the same node, trigger and scope replay the first job
    /// (its `runId` and retention stay). While one is queued or claimed on the
    /// node, `CaptureAllRunning` carries its job id.
    #[allow(clippy::too_many_arguments)]
    pub fn queue_capture_all(
        &mut self,
        node: &str,
        trigger: &str,
        scope: &str,
        retention: CaptureAllRetention,
        requested_by: &str,
        idempotency_key: Option<&str>,
        now: u64,
    ) -> Result<(JobView, bool), JobError> {
        let request = JobRequest::CaptureAll {
            node: node.to_owned(),
            trigger: trigger.to_owned(),
            scope: scope.to_owned(),
            run_id: new_run_id(),
            retention,
        };
        self.create(&request, requested_by, idempotency_key, now)
    }

    /// L2-28 (L9-13 #11): a `capture-all` posted through `POST /v1/backup/jobs`. The
    /// client's `runId` and `retention` are ignored: the Controller makes the `runId`
    /// and copies the server's effective retention settings, exactly as Back up now
    /// and the scheduler do.
    pub fn queue_capture_all_effective(
        &mut self,
        node: &str,
        trigger: &str,
        scope: &str,
        requested_by: &str,
        idempotency_key: Option<&str>,
        now: u64,
    ) -> Result<(JobView, bool), JobError> {
        if !CAPTURE_ALL_TRIGGERS.contains(&trigger) {
            return Err(JobError::Invalid("trigger"));
        }
        if !CAPTURE_ALL_SCOPES.contains(&scope) {
            return Err(JobError::Invalid("scope"));
        }
        let settings = crate::backup_schedule::effective(&self.connection, Some(node))
            .map_err(|_| JobError::Store("backup-settings-unreadable".into()))?
            .settings;
        let retention = CaptureAllRetention {
            keep_count: settings.keep_count,
            keep_days: settings.keep_days,
            vault_cap_gib: settings.vault_cap_gib,
        };
        self.queue_capture_all(
            node,
            trigger,
            scope,
            retention,
            requested_by,
            idempotency_key,
            now,
        )
    }

    /// L2-25: the `capture-all` queued or claimed on `node`, if any.
    pub fn capture_all_running(&self, node: &str) -> Result<Option<JobView>, JobError> {
        match active_capture_all(&self.connection, node)? {
            Some(job_id) => load(&self.connection, &job_id),
            None => Ok(None),
        }
    }

    /// L2-25: the newest finished (`succeeded` or `failed`) `capture-all` on `node`.
    pub fn capture_all_last(&self, node: &str) -> Result<Option<JobView>, JobError> {
        Ok(self
            .connection
            .query_row(
                &format!(
                    "SELECT {COLUMNS} FROM backup_jobs
                     WHERE node = ?1 AND kind = 'capture-all' AND state IN ('succeeded', 'failed')
                     ORDER BY finished_unix_ms DESC, created_unix_ms DESC, job_id DESC LIMIT 1"
                ),
                [node],
                row_to_view,
            )
            .optional()?)
    }

    pub fn list(
        &self,
        node: Option<&str>,
        state: Option<&str>,
        limit: usize,
    ) -> Result<Vec<JobView>, JobError> {
        let mut statement = self.connection.prepare(&format!(
            "SELECT {COLUMNS} FROM backup_jobs
             WHERE (?1 IS NULL OR node = ?1) AND (?2 IS NULL OR state = ?2)
             ORDER BY created_unix_ms DESC, job_id LIMIT ?3"
        ))?;
        let rows = statement.query_map(
            params![node, state, limit.clamp(1, 500) as i64],
            row_to_view,
        )?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn cancel(&mut self, job_id: &str, now: u64) -> Result<JobView, JobError> {
        let changed = self.connection.execute(
            "UPDATE backup_jobs SET state = 'cancelled', finished_unix_ms = ?2, outcome = 'cancelled'
             WHERE job_id = ?1 AND state = 'queued'",
            params![job_id, now as i64],
        )?;
        if changed == 0 {
            return match load(&self.connection, job_id)? {
                None => Err(JobError::NotFound),
                Some(_) => Err(JobError::NotCancellable),
            };
        }
        self.get(job_id)
    }

    /// A node session takes its oldest queued job. Leases that ran out go back
    /// to the queue (a restore or capture retry is safe: both are idempotent by
    /// job id in the vault), up to MAX_ATTEMPTS, then fail.
    pub fn claim(
        &mut self,
        node: &str,
        session: &str,
        now: u64,
    ) -> Result<Option<JobView>, JobError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let expired: Vec<(String, i64, String, String)> = {
            let mut statement = transaction.prepare(
                "SELECT job_id, attempts, kind, request FROM backup_jobs
                 WHERE node = ?1 AND state = 'claimed' AND lease_until_unix_ms < ?2",
            )?;
            let rows = statement.query_map(params![node, now as i64], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })?;
            rows.collect::<Result<_, _>>()?
        };
        for (job_id, attempts, _, request) in &expired {
            if *attempts >= MAX_ATTEMPTS {
                transaction.execute(
                    "UPDATE backup_jobs SET state = 'failed', outcome = 'lease-expired', finished_unix_ms = ?2, plan_subjects = '[]'
                     WHERE job_id = ?1",
                    params![job_id, now as i64],
                )?;
                finish_f20(&transaction, request, false, now)?;
            } else {
                transaction.execute(
                    "UPDATE backup_jobs SET state = 'queued', claim_session = NULL, lease_until_unix_ms = NULL
                     WHERE job_id = ?1",
                    [job_id],
                )?;
            }
        }
        let next: Option<String> = transaction
            .query_row(
                "SELECT job_id FROM backup_jobs WHERE node = ?1 AND state = 'queued'
                 ORDER BY created_unix_ms, job_id LIMIT 1",
                [node],
                |row| row.get(0),
            )
            .optional()?;
        let Some(job_id) = next else {
            transaction.commit()?;
            return Ok(None);
        };
        transaction.execute(
            "UPDATE backup_jobs SET state = 'claimed', claim_session = ?2, claimed_unix_ms = ?3,
                 lease_until_unix_ms = ?4, attempts = attempts + 1
             WHERE job_id = ?1",
            params![job_id, session, now as i64, (now + LEASE_MS) as i64],
        )?;
        let view = load(&transaction, &job_id)?;
        let view = match view {
            Some(view) => Some(with_restore_pins(&transaction, view)?),
            None => None,
        };
        transaction.commit()?;
        Ok(view)
    }

    /// L2-15: the job a repeated claim key refers to, when it is still leased
    /// to `session` of `node` and the lease has not run out. A claim whose
    /// reply was lost (a 504, or the node's own timeout) then answers the same
    /// job instead of leasing a second one. Anything else (finished, cancelled,
    /// re-queued after its lease) is `None`, and the claim runs as usual.
    pub fn replay_claim(
        &self,
        job_id: &str,
        node: &str,
        session: &str,
        now: u64,
    ) -> Result<Option<JobView>, JobError> {
        let leased: Option<String> = self
            .connection
            .query_row(
                "SELECT job_id FROM backup_jobs
                 WHERE job_id = ?1 AND node = ?2 AND state = 'claimed' AND claim_session = ?3
                   AND lease_until_unix_ms >= ?4",
                params![job_id, node, session, now as i64],
                |row| row.get(0),
            )
            .optional()?;
        match leased {
            Some(job_id) => match load(&self.connection, &job_id)? {
                Some(view) => Ok(Some(with_restore_pins(&self.connection, view)?)),
                None => Ok(None),
            },
            None => Ok(None),
        }
    }

    fn claimed_by(&self, job_id: &str, session: &str) -> Result<(JobView, JobRequest), JobError> {
        let claim: Option<Option<String>> = self
            .connection
            .query_row(
                "SELECT claim_session FROM backup_jobs WHERE job_id = ?1 AND state = 'claimed'",
                [job_id],
                |row| row.get(0),
            )
            .optional()?;
        match claim {
            None => {
                load(&self.connection, job_id)?.ok_or(JobError::NotFound)?;
                Err(JobError::NotClaimedBySession)
            }
            Some(Some(owner)) if owner == session => {
                let view = self.get(job_id)?;
                let request: JobRequest = serde_json::from_value(view.request.clone())
                    .map_err(|_| JobError::Store("stored request unreadable".into()))?;
                Ok((view, request))
            }
            Some(_) => Err(JobError::NotClaimedBySession),
        }
    }

    /// The cleanup plan for one pass. Pass 1: subjects the policy would remove
    /// but holds for a missing archive (dry-run or archive mode), capped at
    /// maxRemovals and claimed for this job. Pass 2: only those claimed subjects
    /// the evaluator now releases as archive-before-removal (remove mode).
    pub fn plan(
        &mut self,
        job_id: &str,
        session: &str,
        pass: u8,
        observation: &CleanupObservation,
        now: u64,
    ) -> Result<Value, JobError> {
        let (view, request) = self.claimed_by(job_id, session)?;
        let JobRequest::Cleanup {
            policy,
            mode,
            max_removals,
            run_id,
            ..
        } = &request
        else {
            return Err(JobError::WrongKind);
        };
        observation
            .validate()
            .map_err(JobError::ObservationInvalid)?;
        if observation.cluster_id != self.cluster {
            return Err(JobError::ClusterMismatch);
        }
        let cap = max_removals.unwrap_or(DEFAULT_MAX_REMOVALS) as usize;

        // Subjects held by any other active run or job are deferred, never planned twice.
        let mut claims = cleanup_jobs::subject_claims(&self.connection)
            .map_err(|e| JobError::Store(format!("{e:?}")))?;
        {
            let mut statement = self.connection.prepare(
                "SELECT plan_subjects FROM backup_jobs WHERE state = 'claimed' AND job_id <> ?1",
            )?;
            let rows = statement.query_map([job_id], |row| row.get::<_, String>(0))?;
            for row in rows {
                for subject in serde_json::from_str::<Vec<String>>(&row?).unwrap_or_default() {
                    claims.insert(subject, "backup-job".into());
                }
            }
        }
        if let Some(run) = run_id {
            // This job's own F20 run must not defer its own subjects.
            let own: BTreeSet<String> = owned_f20_subjects(&self.connection, *run)?;
            claims.retain(|subject, _| !own.contains(subject));
        }
        let preview = observation.preview(policy, now, &claims);

        let (plan_mode, selected): (&str, Vec<&crate::cleanup::CleanupCandidate>) = if pass == 1 {
            let held: Vec<_> = preview
                .preview
                .candidates
                .iter()
                // Otherwise eligible: held only for a missing archive, or already
                // carrying a matching verified one. Either way the plugin captures a
                // fresh archive before removal; pass 2's gate decides the release.
                .filter(|c| {
                    (c.action == CleanupAction::Held
                        && c.reasons.iter().any(|r| r.code == "archive-required"))
                        || c.action == CleanupAction::ArchiveBeforeRemoval
                        || not_a_player_grid(c)
                })
                .take(cap)
                .collect();
            (
                if mode == "dry-run" {
                    "dry-run"
                } else {
                    "archive"
                },
                held,
            )
        } else if pass == 2 && mode == "apply" {
            let wanted: BTreeSet<&String> = view.plan_subjects.iter().collect();
            let released: Vec<_> = preview
                .preview
                .candidates
                .iter()
                .filter(|c| {
                    (c.action == CleanupAction::ArchiveBeforeRemoval || not_a_player_grid(c))
                        && wanted.contains(&c.subject_id)
                })
                .take(cap)
                .collect();
            ("remove", released)
        } else {
            return Err(JobError::Invalid("pass"));
        };

        let subjects: Vec<String> = selected.iter().map(|c| c.subject_id.clone()).collect();
        if pass == 1 && mode == "apply" {
            let transaction = self
                .connection
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            transaction.execute(
                "UPDATE backup_jobs SET plan_subjects = ?2 WHERE job_id = ?1",
                params![
                    job_id,
                    serde_json::to_string(&subjects).unwrap_or_else(|_| "[]".into())
                ],
            )?;
            transaction.commit()?;
            if let Some(run) = run_id {
                let outcome = CleanupRunOutcome::from_preview(observation, &preview, now);
                cleanup_jobs::record_preview(&mut self.connection, *run, &outcome, &subjects)
                    .map_err(|e| match e {
                        crate::StoreError::CleanupSubjectConflict => JobError::SubjectConflict,
                        other => JobError::Store(format!("{other:?}")),
                    })?;
            }
        }

        Ok(json!({
            "schema": PLAN_SCHEMA,
            "runId": job_id,
            "mode": plan_mode,
            "pass": pass,
            "policyId": policy.id,
            "policyRevision": policy.revision.to_string(),
            "linkType": "Physical",
            "minPlayerDistanceM": policy.filters.min_player_distance_m.unwrap_or(0.0),
            "exemptFactions": policy.filters.exempt_factions,
            "exemptGridNames": policy.filters.exempt_grid_names,
            "maxRemovals": cap,
            "counts": preview.preview.counts,
            "candidates": selected.iter().map(|c| json!({
                "subjectId": c.subject_id,
                "members": c.members,
                "action": c.action,
                "reasons": c.reasons.iter().map(|r| r.code).collect::<Vec<_>>(),
                "archiveId": c.archive_id,
                "blocks": c.blocks,
            })).collect::<Vec<_>>(),
        }))
    }

    /// The node's one result for a claimed job. A repeated identical report is
    /// accepted as a replay; claims are released.
    pub fn complete(
        &mut self,
        job_id: &str,
        session: &str,
        succeeded: bool,
        outcome: &str,
        result: &Value,
        now: u64,
    ) -> Result<(JobView, bool), JobError> {
        if outcome.is_empty() || outcome.len() > 64 {
            return Err(JobError::Invalid("outcome"));
        }
        let current = self.get(job_id)?;
        if current.state == "succeeded" || current.state == "failed" {
            let same = current.outcome.as_deref() == Some(outcome)
                && current.result.as_ref() == Some(result);
            return if same {
                Ok((current, true))
            } else {
                Err(JobError::NotClaimedBySession)
            };
        }
        let (_, request) = self.claimed_by(job_id, session)?;
        let text = serde_json::to_string(result).map_err(|_| JobError::Invalid("result"))?;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        transaction.execute(
            "UPDATE backup_jobs SET state = ?2, outcome = ?3, result = ?4, finished_unix_ms = ?5,
                 lease_until_unix_ms = NULL, plan_subjects = '[]'
             WHERE job_id = ?1 AND state = 'claimed'",
            params![
                job_id,
                if succeeded { "succeeded" } else { "failed" },
                outcome,
                text,
                now as i64
            ],
        )?;
        finish_f20(
            &transaction,
            &serde_json::to_string(&request).unwrap_or_default(),
            succeeded,
            now,
        )?;
        let view = load(&transaction, job_id)?.ok_or(JobError::NotFound)?;
        transaction.commit()?;
        Ok((view, false))
    }

    /// Unattended cleanup: claim every due F20 slot (unique per job and slot,
    /// one active run per job) and turn each into one apply job for `node`.
    /// A policy that is not archive-first fails its run instead.
    pub fn unattended_tick(
        &mut self,
        node: &str,
        max_removals: u32,
        now: u64,
    ) -> Result<Vec<JobView>, JobError> {
        let claimed = cleanup_jobs::claim_due(&mut self.connection, now)
            .map_err(|e| JobError::Store(format!("{e:?}")))?;
        let mut jobs = Vec::new();
        for run in claimed {
            let policy =
                cleanup_jobs::load_policy(&self.connection, &run.policy_id, run.policy_revision)
                    .map_err(|e| JobError::Store(format!("{e:?}")))?;
            let Some(policy) =
                policy.filter(|p| p.archive_before_removal && p.job == CleanupJobKind::GridGroups)
            else {
                cleanup_jobs::finish_run(
                    &mut self.connection,
                    run.run_id,
                    CleanupRunState::Failed,
                    now,
                    Some("unattended cleanup needs an archive-first grid-groups policy"),
                )
                .map_err(|e| JobError::Store(format!("{e:?}")))?;
                continue;
            };
            let request = JobRequest::Cleanup {
                node: node.to_owned(),
                policy,
                mode: "apply".into(),
                max_removals: Some(max_removals.clamp(1, MAX_REMOVALS_CAP)),
                run_id: Some(run.run_id),
            };
            let key = format!("f20-run-{}", run.run_id);
            let (view, _) = self.create(&request, "unattended", Some(&key), now)?;
            jobs.push(view);
        }
        Ok(jobs)
    }

    /// A rank-checked player restore. The Commands plugin (L5) has already
    /// authorized `backup.restore` (own grid) or `backup.restore.any` (admin);
    /// this checks that audit row before queuing a near-player restore.
    pub fn player_restore(
        &mut self,
        node: &str,
        command_request_id: &str,
        archive_id: &str,
        archive_owner: Option<&str>,
        for_player: Option<&str>,
        now: u64,
    ) -> Result<(JobView, bool), JobError> {
        let audit: Option<(String, String, String, Option<String>)> = self
            .connection
            .query_row(
                "SELECT decision, command, actor, node FROM command_audit WHERE request_id = ?1",
                [command_request_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()
            .map_err(|_| JobError::CommandNotAuthorized("no-audit-table"))?;
        let Some((decision, command, actor, audit_node)) = audit else {
            return Err(JobError::CommandNotAuthorized("no-audit-row"));
        };
        if decision != "allowed" {
            return Err(JobError::CommandNotAuthorized("denied"));
        }
        if audit_node.as_deref() != Some(node) {
            return Err(JobError::CommandNotAuthorized("other-node"));
        }
        let (target, limit) = match command.as_str() {
            "backup.restore" => {
                // Your own grids only, restored near you, under the player rules.
                if archive_owner != Some(&format!("steam:{actor}")) {
                    return Err(JobError::NotOwner);
                }
                (actor.clone(), "player")
            }
            "backup.restore.any" => (for_player.unwrap_or(&actor).to_owned(), "admin"),
            _ => return Err(JobError::CommandNotAuthorized("other-command")),
        };
        let request = JobRequest::Restore {
            node: node.to_owned(),
            archive_id: archive_id.to_owned(),
            placement: Some("near-player".into()),
            player: Some(format!("steam:{target}")),
            position: None,
            limit: Some(limit.into()),
        };
        self.create(
            &request,
            &format!("player:{actor}"),
            Some(&format!("cmd-{command_request_id}")),
            now,
        )
    }
}

/// The job id of the `capture-all` queued or claimed on `node`, if any.
/// L2-28 (L9-13 #13): a claimed `capture-all` carries `pinnedArchives`, the archives
/// of every restore still queued or claimed (any node), so its retention pass never
/// deletes an archive a restore is waiting for. Added to the claim's view only; the
/// stored request (and so idempotency) is unchanged.
fn with_restore_pins(connection: &Connection, mut view: JobView) -> Result<JobView, JobError> {
    if view.kind != "capture-all" {
        return Ok(view);
    }
    let mut statement = connection.prepare(
        "SELECT request FROM backup_jobs WHERE kind = 'restore' AND state IN ('queued', 'claimed')",
    )?;
    let requests: Vec<String> = statement
        .query_map([], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    let mut pinned: Vec<String> = requests
        .iter()
        .filter_map(|text| serde_json::from_str::<Value>(text).ok())
        .filter_map(|request| request["archiveId"].as_str().map(str::to_owned))
        .collect();
    pinned.sort();
    pinned.dedup();
    if let Some(request) = view.request.as_object_mut() {
        request.insert("pinnedArchives".into(), json!(pinned));
    }
    Ok(view)
}

fn active_capture_all(connection: &Connection, node: &str) -> Result<Option<String>, JobError> {
    Ok(connection
        .query_row(
            "SELECT job_id FROM backup_jobs
             WHERE node = ?1 AND kind = 'capture-all' AND state IN ('queued', 'claimed')
             ORDER BY created_unix_ms, job_id LIMIT 1",
            [node],
            |row| row.get(0),
        )
        .optional()?)
}

/// An idempotent replay's request matches the stored one. A `capture-all` is the
/// same when node, trigger and scope are: its `runId` is made fresh on each call
/// and its retention may have been edited since.
fn same_request(stored: &str, text: &str) -> bool {
    if stored == text {
        return true;
    }
    match (
        serde_json::from_str::<JobRequest>(stored),
        serde_json::from_str::<JobRequest>(text),
    ) {
        (
            Ok(JobRequest::CaptureAll {
                node: a_node,
                trigger: a_trigger,
                scope: a_scope,
                ..
            }),
            Ok(JobRequest::CaptureAll {
                node,
                trigger,
                scope,
                ..
            }),
        ) => a_node == node && a_trigger == trigger && a_scope == scope,
        _ => false,
    }
}

/// L2-24: a grid group the policy removes without an archive (not a player grid). Pass 1
/// lists it (the plugin archives nothing for it); pass 2 releases it for removal.
fn not_a_player_grid(candidate: &crate::cleanup::CleanupCandidate) -> bool {
    candidate.action == CleanupAction::Remove
        && candidate
            .reasons
            .iter()
            .any(|r| r.code == "not-a-player-grid")
}

/// Close the F20 run a cleanup job carries out, if it carries one.
fn finish_f20(
    connection: &Connection,
    request: &str,
    succeeded: bool,
    now: u64,
) -> Result<(), JobError> {
    let Ok(JobRequest::Cleanup {
        run_id: Some(run), ..
    }) = serde_json::from_str::<JobRequest>(request)
    else {
        return Ok(());
    };
    let state = if succeeded { "completed" } else { "failed" };
    connection.execute(
        "UPDATE cleanup_runs SET state = ?2, finished_at_unix_ms = ?3, error = ?4
         WHERE run_id = ?1 AND state = 'claimed'",
        params![
            run,
            state,
            now as i64,
            if succeeded {
                None
            } else {
                Some("backup job failed")
            }
        ],
    )?;
    connection.execute(
        "DELETE FROM cleanup_subject_claims WHERE run_id = ?1",
        [run],
    )?;
    Ok(())
}

fn owned_f20_subjects(connection: &Connection, run: i64) -> Result<BTreeSet<String>, JobError> {
    let mut statement =
        connection.prepare("SELECT subject_id FROM cleanup_subject_claims WHERE run_id = ?1")?;
    let rows = statement.query_map([run], |row| row.get::<_, String>(0))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// A JSON summary of how many jobs are in each state per node (for screens).
pub fn summary(jobs: &[JobView]) -> BTreeMap<String, BTreeMap<String, u64>> {
    let mut summary: BTreeMap<String, BTreeMap<String, u64>> = BTreeMap::new();
    for job in jobs {
        *summary
            .entry(job.node.clone())
            .or_default()
            .entry(job.state.clone())
            .or_default() += 1;
    }
    summary
}
