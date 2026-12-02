//! Schema v6: the Controller's index of the native backup vault.
//!
//! The vault (manifests, payloads, removal records, restore journals and
//! cleanup reports written by `Heimdall.Native.Backup`) stays authoritative.
//! These tables are an index rebuilt from it: `sync_from_vault` is idempotent,
//! never deletes a row, and marks an archive retired when its folder is gone.
//! Nothing here writes to the vault or decides a restore.
//!
//! The migration itself runs inside `AuthorityStore::open` (one transaction
//! with the rest of the chain). `BackupIndex::open` only opens a second
//! connection to an already-migrated store and refuses anything older.

use crate::backup::{ArchiveManifest, RestoreJournal, is_safe_id};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Same value as the authority store's application id ("HRMN").
const APPLICATION_ID: i32 = 0x48524D4E;
pub const INDEX_SCHEMA_VERSION: i32 = 6;

pub const MIGRATION_V6: &str = "
CREATE TABLE backup_schedules (
    schedule_id TEXT PRIMARY KEY CHECK (length(schedule_id) BETWEEN 1 AND 48),
    scope TEXT NOT NULL CHECK (scope IN ('player', 'faction')),
    subject TEXT NOT NULL CHECK (length(subject) BETWEEN 1 AND 128),
    interval_ms INTEGER NOT NULL CHECK (interval_ms > 0),
    keep_count INTEGER CHECK (keep_count IS NULL OR keep_count >= 1),
    keep_age_ms INTEGER CHECK (keep_age_ms IS NULL OR keep_age_ms > 0),
    link_type TEXT NOT NULL CHECK (link_type IN ('Physical', 'Mechanical')),
    enabled INTEGER NOT NULL CHECK (enabled IN (0, 1)),
    revision INTEGER NOT NULL CHECK (revision >= 1),
    imported_unix_ms INTEGER NOT NULL CHECK (imported_unix_ms >= 0)
) STRICT;
CREATE TABLE backup_archives (
    archive_id TEXT PRIMARY KEY CHECK (length(archive_id) BETWEEN 1 AND 64),
    node TEXT NOT NULL CHECK (length(node) BETWEEN 1 AND 64),
    subject_id TEXT,
    logical_group_id TEXT NOT NULL,
    identity_digest TEXT,
    structure_digest TEXT NOT NULL CHECK (length(structure_digest) = 64),
    fingerprint_version INTEGER NOT NULL,
    payload_sha256 TEXT NOT NULL CHECK (length(payload_sha256) = 64),
    payload_bytes INTEGER NOT NULL CHECK (payload_bytes >= 0),
    owner_key TEXT,
    link_type TEXT NOT NULL,
    grid_count INTEGER NOT NULL CHECK (grid_count >= 1),
    block_count INTEGER NOT NULL CHECK (block_count >= 0),
    names TEXT NOT NULL,
    created_unix_ms INTEGER NOT NULL CHECK (created_unix_ms >= 0),
    verified_unix_ms INTEGER,
    reason TEXT NOT NULL CHECK (reason IN ('manual', 'scheduled', 'pre-cleanup')),
    schedule_id TEXT,
    cleanup_run_id TEXT,
    removed_unix_ms INTEGER,
    retired_unix_ms INTEGER,
    indexed_unix_ms INTEGER NOT NULL
) STRICT;
CREATE INDEX backup_archives_owner ON backup_archives (owner_key, created_unix_ms);
CREATE INDEX backup_archives_subject ON backup_archives (subject_id, created_unix_ms);
CREATE INDEX backup_archives_schedule ON backup_archives (schedule_id, created_unix_ms);
CREATE TABLE backup_restores (
    archive_id TEXT NOT NULL REFERENCES backup_archives (archive_id),
    request_id TEXT NOT NULL CHECK (length(request_id) BETWEEN 1 AND 64),
    mode TEXT,
    state TEXT NOT NULL,
    attempt INTEGER NOT NULL CHECK (attempt >= 0),
    spawned_entity_ids TEXT NOT NULL,
    started_unix_ms INTEGER,
    verified_unix_ms INTEGER,
    indexed_unix_ms INTEGER NOT NULL,
    PRIMARY KEY (archive_id, request_id)
) STRICT;
CREATE TABLE cleanup_actions (
    run_id TEXT NOT NULL CHECK (length(run_id) BETWEEN 1 AND 64),
    mode TEXT NOT NULL CHECK (mode IN ('dry-run', 'archive', 'remove')),
    subject_id TEXT NOT NULL,
    policy_id TEXT,
    decision TEXT NOT NULL,
    reason TEXT,
    archive_id TEXT,
    removed_entity_ids TEXT NOT NULL,
    decided_unix_ms INTEGER NOT NULL,
    PRIMARY KEY (run_id, mode, subject_id)
) STRICT;";

#[derive(Debug)]
pub enum IndexError {
    Sqlite(rusqlite::Error),
    /// The file is not an authority store at v6 or later: open it with
    /// `AuthorityStore::open` first, which runs the migration.
    NotMigrated {
        application_id: i32,
        version: i32,
    },
    Io(String),
    InvalidSchedules(String),
}

impl From<rusqlite::Error> for IndexError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncReport {
    pub archives_seen: usize,
    pub archives_upserted: usize,
    pub archives_retired: usize,
    pub restores: usize,
    pub cleanup_actions: usize,
    pub skipped: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleDefinition {
    pub id: String,
    pub scope: String,
    pub subject: String,
    pub interval_ms: u64,
    #[serde(default)]
    pub keep_count: Option<u32>,
    #[serde(default)]
    pub keep_age_ms: Option<u64>,
    #[serde(default = "physical")]
    pub link_type: String,
    #[serde(default)]
    pub enabled: bool,
}

fn physical() -> String {
    "Physical".into()
}

/// `heimdall.backup.schedules/1`, the file the plugin reads. Global switches are
/// off unless the file says otherwise.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleFile {
    pub schema: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub unattended: bool,
    #[serde(default)]
    pub revision: Option<u64>,
    pub schedules: Vec<ScheduleDefinition>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexedArchive {
    pub archive_id: String,
    pub subject_id: Option<String>,
    pub owner_key: Option<String>,
    pub reason: String,
    pub schedule_id: Option<String>,
    pub cleanup_run_id: Option<String>,
    pub created_unix_ms: u64,
    pub verified: bool,
    pub removed: bool,
    pub retired: bool,
    pub names: Vec<String>,
}

pub struct BackupIndex {
    connection: Connection,
}

/// A stored schedule row: scope, subject, interval, keep count, keep age,
/// link type, enabled, revision.
type StoredSchedule = (
    String,
    String,
    i64,
    Option<i64>,
    Option<i64>,
    String,
    i64,
    i64,
);

fn read_json<T: for<'a> Deserialize<'a>>(path: &Path) -> Option<T> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()
}

fn field_str(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn field_u64(value: &Value, key: &str) -> Option<u64> {
    let field = value.get(key)?;
    field
        .as_u64()
        .or_else(|| field.as_str().and_then(|text| text.parse().ok()))
}

impl BackupIndex {
    pub fn open(path: &Path) -> Result<Self, IndexError> {
        let connection = Connection::open(path)?;
        connection.busy_timeout(Duration::from_secs(2))?;
        connection.pragma_update(None, "trusted_schema", false)?;
        let application_id: i32 =
            connection.pragma_query_value(None, "application_id", |row| row.get(0))?;
        let version: i32 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if application_id != APPLICATION_ID || version < INDEX_SCHEMA_VERSION {
            return Err(IndexError::NotMigrated {
                application_id,
                version,
            });
        }
        Ok(Self { connection })
    }

    /// Load schedule definitions (`heimdall.backup.schedules/1`). A changed
    /// definition gets a new revision; an unchanged one keeps its revision.
    pub fn import_schedules(&mut self, file: &ScheduleFile, now: u64) -> Result<usize, IndexError> {
        if file.schema != "heimdall.backup.schedules/1" {
            return Err(IndexError::InvalidSchedules(format!(
                "schema {}",
                file.schema
            )));
        }
        let transaction = self.connection.transaction()?;
        for schedule in &file.schedules {
            if !is_safe_id(&schedule.id) || schedule.id.len() > 48 {
                return Err(IndexError::InvalidSchedules(format!(
                    "schedule id {}",
                    schedule.id
                )));
            }
            if schedule.scope != "player" && schedule.scope != "faction" {
                return Err(IndexError::InvalidSchedules(format!(
                    "scope {}",
                    schedule.scope
                )));
            }
            if schedule.interval_ms == 0
                || schedule.keep_count == Some(0)
                || schedule.keep_age_ms == Some(0)
            {
                return Err(IndexError::InvalidSchedules(format!(
                    "limits for {}",
                    schedule.id
                )));
            }
            let existing: Option<StoredSchedule> = transaction
                .query_row(
                    "SELECT scope, subject, interval_ms, keep_count, keep_age_ms, link_type, enabled, revision FROM backup_schedules WHERE schedule_id = ?1",
                    [&schedule.id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?, row.get(7)?)),
                )
                .optional()?;
            let wanted = (
                schedule.scope.clone(),
                schedule.subject.clone(),
                schedule.interval_ms as i64,
                schedule.keep_count.map(i64::from),
                schedule.keep_age_ms.map(|age| age as i64),
                schedule.link_type.clone(),
                i64::from(schedule.enabled),
            );
            let revision = match existing {
                Some((scope, subject, interval, count, age, link, enabled, revision)) => {
                    if (scope, subject, interval, count, age, link, enabled) == wanted {
                        continue;
                    }
                    revision + 1
                }
                None => 1,
            };
            transaction.execute(
                "INSERT INTO backup_schedules VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT (schedule_id) DO UPDATE SET scope = excluded.scope, subject = excluded.subject,
                   interval_ms = excluded.interval_ms, keep_count = excluded.keep_count, keep_age_ms = excluded.keep_age_ms,
                   link_type = excluded.link_type, enabled = excluded.enabled, revision = excluded.revision,
                   imported_unix_ms = excluded.imported_unix_ms",
                params![
                    schedule.id, wanted.0, wanted.1, wanted.2, wanted.3, wanted.4, wanted.5, wanted.6, revision, now as i64
                ],
            )?;
        }
        transaction.commit()?;
        Ok(file.schedules.len())
    }

    /// Re-read the vault and bring the index up to date. `vault` is the plugin's
    /// `HeimdallBackup/vault`; cleanup reports are read from its sibling `cleanup/`.
    pub fn sync_from_vault(
        &mut self,
        vault: &Path,
        node: &str,
        now: u64,
    ) -> Result<SyncReport, IndexError> {
        let mut report = SyncReport::default();
        let mut present = Vec::new();
        let entries = match std::fs::read_dir(vault) {
            Ok(entries) => entries
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .collect::<Vec<PathBuf>>(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(IndexError::Io(error.to_string())),
        };
        let transaction = self.connection.transaction()?;
        for dir in entries {
            let Some(name) = dir
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
            else {
                continue;
            };
            if !dir.is_dir() || !is_safe_id(&name) {
                continue;
            }
            report.archives_seen += 1;
            let manifest_path = dir.join("manifest.json");
            let Some(manifest) = read_json::<ArchiveManifest>(&manifest_path) else {
                report.skipped.push(format!("{name}: manifest unreadable"));
                continue;
            };
            if manifest.archive_id != name {
                report
                    .skipped
                    .push(format!("{name}: manifest names {}", manifest.archive_id));
                continue;
            }
            let raw: Value = read_json(&manifest_path).unwrap_or(Value::Null);
            let schedule_id = field_str(&raw, "scheduleId");
            let cleanup_run_id = field_str(&raw, "cleanupRunId");
            let reason = if schedule_id.is_some() {
                "scheduled"
            } else if cleanup_run_id.is_some() {
                "pre-cleanup"
            } else {
                "manual"
            };
            let removal: Option<Value> = read_json(&dir.join("removal.json"));
            let names: Vec<String> = manifest
                .members
                .iter()
                .filter_map(|member| member.name.clone())
                .collect();
            transaction.execute(
                "INSERT INTO backup_archives VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, NULL, ?21)
                 ON CONFLICT (archive_id) DO UPDATE SET verified_unix_ms = excluded.verified_unix_ms,
                   removed_unix_ms = excluded.removed_unix_ms, retired_unix_ms = NULL, indexed_unix_ms = excluded.indexed_unix_ms",
                params![
                    manifest.archive_id,
                    node,
                    field_str(&raw, "subjectId"),
                    manifest.logical_group_id,
                    manifest.identity_digest,
                    manifest.structure_digest,
                    manifest.fingerprint_version,
                    manifest.payload_sha256,
                    manifest.payload_bytes as i64,
                    manifest.owner,
                    field_str(&raw, "linkType").unwrap_or_else(|| "Mechanical".into()),
                    manifest.grid_count,
                    manifest.block_count as i64,
                    serde_json::to_string(&names).unwrap_or_else(|_| "[]".into()),
                    field_u64(&raw, "slotUnixMs").unwrap_or(manifest.created_unix_ms) as i64,
                    if manifest.verified { manifest.verified_unix_ms.map(|ms| ms as i64).or(Some(manifest.created_unix_ms as i64)) } else { None },
                    reason,
                    schedule_id,
                    cleanup_run_id,
                    removal.as_ref().and_then(|value| field_u64(value, "removedUnixMs")).map(|ms| ms as i64),
                    now as i64,
                ],
            )?;
            report.archives_upserted += 1;
            present.push(name.clone());

            if let Ok(journals) = std::fs::read_dir(dir.join("restores")) {
                for journal_path in journals.filter_map(Result::ok).map(|entry| entry.path()) {
                    if journal_path.extension().is_none_or(|ext| ext != "json") {
                        continue;
                    }
                    let Some(journal) = read_json::<RestoreJournal>(&journal_path) else {
                        report.skipped.push(format!(
                            "{name}: journal {} unreadable",
                            journal_path.display()
                        ));
                        continue;
                    };
                    if journal.archive_id != name || !is_safe_id(&journal.request_id) {
                        continue;
                    }
                    transaction.execute(
                        "INSERT INTO backup_restores VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                         ON CONFLICT (archive_id, request_id) DO UPDATE SET mode = excluded.mode, state = excluded.state,
                           attempt = excluded.attempt, spawned_entity_ids = excluded.spawned_entity_ids,
                           started_unix_ms = excluded.started_unix_ms, verified_unix_ms = excluded.verified_unix_ms,
                           indexed_unix_ms = excluded.indexed_unix_ms",
                        params![
                            name,
                            journal.request_id,
                            journal.mode,
                            journal.state,
                            journal.attempt,
                            serde_json::to_string(&journal.spawned_entity_ids).unwrap_or_else(|_| "[]".into()),
                            journal.started_unix_ms.map(|ms| ms as i64),
                            journal.verified_unix_ms.map(|ms| ms as i64),
                            now as i64,
                        ],
                    )?;
                    report.restores += 1;
                }
            }
        }

        // Archives whose folder is gone were retired (retention); keep the row.
        let mut indexed: Vec<String> = Vec::new();
        {
            let mut statement = transaction.prepare("SELECT archive_id FROM backup_archives WHERE retired_unix_ms IS NULL AND node = ?1")?;
            let rows = statement.query_map([node], |row| row.get::<_, String>(0))?;
            for row in rows {
                indexed.push(row?);
            }
        }
        for archive in indexed {
            if !present.contains(&archive) {
                transaction.execute(
                    "UPDATE backup_archives SET retired_unix_ms = ?2 WHERE archive_id = ?1",
                    params![archive, now as i64],
                )?;
                report.archives_retired += 1;
            }
        }

        if let Some(parent) = vault.parent()
            && let Ok(reports) = std::fs::read_dir(parent.join("cleanup"))
        {
            for path in reports.filter_map(Result::ok).map(|entry| entry.path()) {
                if path.extension().is_none_or(|ext| ext != "json") {
                    continue;
                }
                let Some(cleanup) = read_json::<Value>(&path) else {
                    continue;
                };
                let (Some(run_id), Some(mode)) =
                    (field_str(&cleanup, "runId"), field_str(&cleanup, "mode"))
                else {
                    continue;
                };
                if !["dry-run", "archive", "remove"].contains(&mode.as_str())
                    || !is_safe_id(&run_id)
                {
                    continue;
                }
                let decided = field_u64(&cleanup, "writtenUnixMs").unwrap_or(now);
                for candidate in cleanup
                    .get("candidates")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let Some(subject) = field_str(candidate, "subjectId") else {
                        continue;
                    };
                    let removed = candidate
                        .get("removedEntityIds")
                        .cloned()
                        .unwrap_or(Value::Array(Vec::new()));
                    transaction.execute(
                        "INSERT INTO cleanup_actions VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                         ON CONFLICT (run_id, mode, subject_id) DO UPDATE SET decision = excluded.decision,
                           reason = excluded.reason, archive_id = excluded.archive_id,
                           removed_entity_ids = excluded.removed_entity_ids, decided_unix_ms = excluded.decided_unix_ms",
                        params![
                            run_id,
                            mode,
                            subject,
                            field_str(&cleanup, "policyId"),
                            field_str(candidate, "decision").unwrap_or_else(|| "unknown".into()),
                            field_str(candidate, "reason"),
                            field_str(candidate, "archiveId"),
                            if removed.is_null() { "[]".into() } else { removed.to_string() },
                            decided as i64,
                        ],
                    )?;
                    report.cleanup_actions += 1;
                }
            }
        }
        transaction.commit()?;
        Ok(report)
    }

    fn archives_where(&self, clause: &str, value: &str) -> Result<Vec<IndexedArchive>, IndexError> {
        let mut statement = self.connection.prepare(&format!(
            "SELECT archive_id, subject_id, owner_key, reason, schedule_id, cleanup_run_id, created_unix_ms,
                    verified_unix_ms IS NOT NULL, removed_unix_ms IS NOT NULL, retired_unix_ms IS NOT NULL, names
             FROM backup_archives WHERE {clause} ORDER BY created_unix_ms DESC, archive_id"
        ))?;
        let rows = statement.query_map([value], |row| {
            let names: String = row.get(10)?;
            Ok(IndexedArchive {
                archive_id: row.get(0)?,
                subject_id: row.get(1)?,
                owner_key: row.get(2)?,
                reason: row.get(3)?,
                schedule_id: row.get(4)?,
                cleanup_run_id: row.get(5)?,
                created_unix_ms: row.get::<_, i64>(6)? as u64,
                verified: row.get(7)?,
                removed: row.get(8)?,
                retired: row.get(9)?,
                names: serde_json::from_str(&names).unwrap_or_default(),
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Every indexed archive of one owner key (`steam:…`, `id:…`), newest first.
    pub fn archives_for_owner(&self, owner_key: &str) -> Result<Vec<IndexedArchive>, IndexError> {
        self.archives_where("owner_key = ?1", owner_key)
    }

    /// Every indexed archive of one cleanup subject, newest first.
    pub fn archives_for_subject(
        &self,
        subject_id: &str,
    ) -> Result<Vec<IndexedArchive>, IndexError> {
        self.archives_where("subject_id = ?1", subject_id)
    }

    pub fn archives_for_schedule(
        &self,
        schedule_id: &str,
    ) -> Result<Vec<IndexedArchive>, IndexError> {
        self.archives_where("schedule_id = ?1", schedule_id)
    }

    /// Which archive holds what a cleanup run removed.
    pub fn cleanup_removals(
        &self,
        run_id: &str,
    ) -> Result<Vec<(String, Option<String>)>, IndexError> {
        let mut statement = self.connection.prepare(
            "SELECT subject_id, archive_id FROM cleanup_actions WHERE run_id = ?1 AND decision = 'removed' ORDER BY subject_id",
        )?;
        let rows = statement.query_map([run_id], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// `Some(owner key)` for an indexed, verified, not retired archive; `None` if there is none.
    pub fn archive_owner(&self, archive_id: &str) -> Result<Option<Option<String>>, IndexError> {
        Ok(self
            .connection
            .query_row(
                "SELECT owner_key FROM backup_archives
                 WHERE archive_id = ?1 AND verified_unix_ms IS NOT NULL AND retired_unix_ms IS NULL",
                [archive_id],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?)
    }

    pub fn count(&self, table: &str) -> Result<i64, IndexError> {
        if ![
            "backup_archives",
            "backup_restores",
            "backup_schedules",
            "cleanup_actions",
        ]
        .contains(&table)
        {
            return Err(IndexError::Io(format!("not an index table: {table}")));
        }
        Ok(self
            .connection
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                row.get(0)
            })?)
    }
}
