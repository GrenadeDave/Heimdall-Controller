//! L1-18: backup settings and the scheduler loop (`docs/BACKUP-SCHEDULES.md`
//! §1 and §6, the 0.2.0 contract).
//!
//! * `GET/PUT /v1/backup/settings[?node=<node>]` (operator only, `no-store`):
//!   one cluster row (`backup`) and one optional row per server
//!   (`backup:<node>`). The effective value is the server's own row, then the
//!   cluster row, then [`BackupSettings::defaults`]. Each row has its own
//!   revision; a `PUT` sends the revision it read (`409 revision-conflict`
//!   otherwise), a body equal to the stored one answers `unchanged: true`
//!   without a new revision, and `"settings": null` clears the row. Every
//!   change is audited in `backup_settings_audit`.
//! * `POST /v1/backup/capture-all[?node=][&trigger=before-restart][&wait=<s>]`
//!   and `GET /v1/backup/capture-all?node=` (L1-21, §2 and §4): Back up now
//!   queues L2's `capture-all` job; the status shows the running and last run
//!   (each with its `scope` and `trigger`), the next scheduled one and
//!   `capBlocked`.
//! * The scheduler: every [`TICK`] it looks at every known server. A server
//!   whose effective `schedule.mode` is not `off` gets a `capture-all` with
//!   `trigger: schedule` when a slot is due. The last scheduled start is kept
//!   in `backup_schedule_state`, so a Controller restart never runs a slot
//!   twice, and after downtime only the latest missed slot runs (once). A
//!   server that is down, or already has a `capture-all` running, is skipped,
//!   logged once per slot, and retried at the next tick. The same loop asks
//!   for the daily retention pass per server.
//!
//! What a slot is: `every` N hours runs at the first tick at least N hours
//! after the last scheduled start (not aligned to the epoch); `daily` runs at
//! the first tick at or after each `HH:MM` UTC. A schedule that has just been
//! switched on starts counting from that moment (it is "armed"), so turning
//! it on never starts a backup by itself: **Back up now** does that.
//!
//! The job itself (`JobRequest::CaptureAll`) and retention are L2's
//! (contract §3 and §5). The loop queues through [`CaptureQueue`];
//! [`JobStoreQueue`] is the production queue.

use crate::backup_jobs::{BackupJobStore, CaptureAllRetention, JobError, JobView};
use crate::bridge::{Gate, Principal, Refusal};
use crate::presence;
use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use heimdall_authority::NodeId;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{BTreeSet, HashMap};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const SCHEMA: &str = "heimdall.backup-settings.v1";
pub const CLUSTER_KEY: &str = "backup";
/// The scheduler's tick.
pub const TICK: Duration = Duration::from_secs(30);
pub const HOUR_MS: u64 = 60 * 60 * 1000;
pub const DAY_MS: u64 = 24 * HOUR_MS;
/// How often each server gets the retention pass.
pub const RETENTION_EVERY_MS: u64 = DAY_MS;

pub const MAX_EVERY_HOURS: u64 = 168;
pub const MAX_DAILY_TIMES: usize = 8;
pub const MAX_KEEP_COUNT: u64 = 100;
pub const MAX_KEEP_DAYS: u64 = 365;
pub const MAX_VAULT_CAP_GIB: u64 = 10_000;
const AUDIT_PAGE: usize = 200;

pub const MIGRATION: &str = "
CREATE TABLE IF NOT EXISTS backup_settings (
    key TEXT PRIMARY KEY CHECK (key = 'backup' OR (key LIKE 'backup:%' AND length(key) BETWEEN 8 AND 71)),
    revision INTEGER NOT NULL CHECK (revision >= 1),
    settings TEXT,
    updated_unix_ms INTEGER NOT NULL CHECK (updated_unix_ms >= 0)
) STRICT;
CREATE TABLE IF NOT EXISTS backup_settings_audit (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    unix_ms INTEGER NOT NULL CHECK (unix_ms >= 0),
    actor TEXT NOT NULL CHECK (length(actor) BETWEEN 1 AND 128),
    action TEXT NOT NULL CHECK (action IN ('saved', 'cleared')),
    node TEXT CHECK (node IS NULL OR length(node) BETWEEN 1 AND 64),
    revision INTEGER NOT NULL CHECK (revision >= 1),
    detail TEXT NOT NULL
) STRICT;
CREATE TABLE IF NOT EXISTS backup_schedule_state (
    node TEXT PRIMARY KEY CHECK (length(node) BETWEEN 1 AND 64),
    armed_unix_ms INTEGER,
    last_start_unix_ms INTEGER,
    last_job TEXT,
    last_retention_unix_ms INTEGER
) STRICT;";

// ----------------------------------------------------------------------------
// The settings
// ----------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Off,
    Every,
    Daily,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Schedule {
    pub mode: Mode,
    pub every_hours: u32,
    /// `HH:MM`, UTC, sorted, no duplicates.
    pub daily_utc: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BackupSettings {
    pub schedule: Schedule,
    pub before_restart: bool,
    pub with_cleanup: bool,
    pub scope: String,
    pub keep_count: u32,
    pub keep_days: u32,
    #[serde(rename = "vaultCapGiB")]
    pub vault_cap_gib: u32,
}

impl BackupSettings {
    pub fn defaults() -> Self {
        Self {
            schedule: Schedule {
                mode: Mode::Off,
                every_hours: 6,
                daily_utc: vec!["04:00".into()],
            },
            before_restart: false,
            with_cleanup: true,
            scope: "players".into(),
            keep_count: 5,
            keep_days: 14,
            vault_cap_gib: 0,
        }
    }
}

/// Minutes after midnight for a strict `HH:MM` (24-hour).
pub fn daily_minutes(text: &str) -> Option<u32> {
    let bytes = text.as_bytes();
    if bytes.len() != 5 || bytes[2] != b':' {
        return None;
    }
    let digit = |i: usize| {
        bytes[i]
            .is_ascii_digit()
            .then(|| u32::from(bytes[i] - b'0'))
    };
    let hours = digit(0)? * 10 + digit(1)?;
    let minutes = digit(3)? * 10 + digit(4)?;
    (hours < 24 && minutes < 60).then_some(hours * 60 + minutes)
}

fn whole(value: &Value, low: u64, high: u64) -> Option<u32> {
    value
        .as_u64()
        .filter(|n| (low..=high).contains(n))
        .and_then(|n| u32::try_from(n).ok())
}

/// Read settings from a request body, field by field, so a refusal names the
/// field (`schedule.everyHours`, `keepDays`, ...). Missing fields take the
/// default; unknown fields are refused.
pub fn parse_settings(value: &Value) -> Result<BackupSettings, String> {
    let Value::Object(object) = value else {
        return Err("settings".into());
    };
    let mut settings = BackupSettings::defaults();
    for (key, field) in object {
        match key.as_str() {
            "schedule" => settings.schedule = parse_schedule(field)?,
            "beforeRestart" => {
                settings.before_restart = field.as_bool().ok_or("beforeRestart")?;
            }
            "withCleanup" => settings.with_cleanup = field.as_bool().ok_or("withCleanup")?,
            "scope" => {
                if field.as_str() != Some("players") {
                    return Err("scope".into());
                }
            }
            "keepCount" => {
                settings.keep_count = whole(field, 1, MAX_KEEP_COUNT).ok_or("keepCount")?
            }
            "keepDays" => settings.keep_days = whole(field, 0, MAX_KEEP_DAYS).ok_or("keepDays")?,
            "vaultCapGiB" => {
                settings.vault_cap_gib = whole(field, 0, MAX_VAULT_CAP_GIB).ok_or("vaultCapGiB")?;
            }
            other => return Err(other.to_owned()),
        }
    }
    Ok(settings)
}

fn parse_schedule(value: &Value) -> Result<Schedule, String> {
    let Value::Object(object) = value else {
        return Err("schedule".into());
    };
    let mut schedule = BackupSettings::defaults().schedule;
    for (key, field) in object {
        match key.as_str() {
            "mode" => {
                schedule.mode = match field.as_str() {
                    Some("off") => Mode::Off,
                    Some("every") => Mode::Every,
                    Some("daily") => Mode::Daily,
                    _ => return Err("schedule.mode".into()),
                };
            }
            "everyHours" => {
                schedule.every_hours =
                    whole(field, 1, MAX_EVERY_HOURS).ok_or("schedule.everyHours")?;
            }
            "dailyUtc" => {
                let refused = || "schedule.dailyUtc".to_owned();
                let times = field.as_array().ok_or_else(refused)?;
                if times.is_empty() || times.len() > MAX_DAILY_TIMES {
                    return Err(refused());
                }
                let mut seen = BTreeSet::new();
                for time in times {
                    let text = time.as_str().ok_or_else(refused)?;
                    daily_minutes(text).ok_or_else(refused)?;
                    if !seen.insert(text.to_owned()) {
                        return Err(refused());
                    }
                }
                schedule.daily_utc = seen.into_iter().collect();
            }
            other => return Err(format!("schedule.{other}")),
        }
    }
    Ok(schedule)
}

/// The plain sentence for a refused field (the desktop app shows it).
pub fn field_message(field: &str) -> String {
    match field {
        "schedule.mode" => "The schedule must be off, every, or daily.".into(),
        "schedule.everyHours" => {
            "Every must be a whole number of hours from 1 to 168 (one week).".into()
        }
        "schedule.dailyUtc" => {
            "Daily times must be 1 to 8 different times, each HH:MM in UTC (24-hour).".into()
        }
        "beforeRestart" | "withCleanup" => format!("{field} must be true or false."),
        "scope" => "The scope must be \"players\" (every player-owned grid on the server).".into(),
        "keepCount" => "Keep must be a whole number of backups per grid from 1 to 100.".into(),
        "keepDays" => {
            "Keep days must be a whole number from 0 to 365 (0 keeps them at any age).".into()
        }
        "vaultCapGiB" => {
            "The vault cap must be a whole number of GiB from 0 to 10000 (0 is no cap).".into()
        }
        "node" => "The server name is not valid.".into(),
        "revision" => "The revision must be the whole number the settings were read with.".into(),
        "settings" | "schedule" => {
            format!("{field} must be an object (or null to clear a server's own settings).")
        }
        "body" => "The body must be {\"revision\": n, \"settings\": {...} or null}.".into(),
        other => format!("{other} is not a backup setting."),
    }
}

fn refusal(field: &str) -> Response {
    no_store(
        StatusCode::BAD_REQUEST,
        json!({"error": "backup-settings-invalid", "field": field, "message": field_message(field)}),
    )
}

// ----------------------------------------------------------------------------
// Storage
// ----------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Node,
    Cluster,
    Default,
}

pub fn key(node: Option<&str>) -> String {
    match node {
        Some(node) => format!("{CLUSTER_KEY}:{node}"),
        None => CLUSTER_KEY.to_owned(),
    }
}

pub fn valid_node(node: &str) -> bool {
    NodeId::new(node).is_some_and(|id| id.as_str() == node)
}

#[derive(Debug)]
pub enum SettingsError {
    Store(String),
    Corrupt(String),
    Conflict { current: u64 },
}

impl From<rusqlite::Error> for SettingsError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Store(error.to_string())
    }
}

/// One row: its revision (0 when it never existed) and its value (`None` when
/// it never existed or was cleared).
pub fn read_row(
    connection: &Connection,
    key: &str,
) -> Result<(u64, Option<BackupSettings>), SettingsError> {
    let row: Option<(i64, Option<String>)> = connection
        .query_row(
            "SELECT revision, settings FROM backup_settings WHERE key = ?1",
            [key],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    match row {
        None => Ok((0, None)),
        Some((revision, None)) => Ok((revision as u64, None)),
        Some((revision, Some(text))) => serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|value| parse_settings(&value).ok())
            .map(|settings| (revision as u64, Some(settings)))
            .ok_or_else(|| SettingsError::Corrupt(key.to_owned())),
    }
}

pub struct Effective {
    pub settings: BackupSettings,
    pub source: Source,
    /// The revision of the row a `PUT` with the same `node` writes.
    pub revision: u64,
    pub own: Option<BackupSettings>,
    pub cluster: Option<BackupSettings>,
}

pub fn effective(connection: &Connection, node: Option<&str>) -> Result<Effective, SettingsError> {
    connection.execute_batch(MIGRATION)?;
    let (cluster_revision, cluster) = read_row(connection, CLUSTER_KEY)?;
    let (revision, own) = match node {
        Some(node) => read_row(connection, &key(Some(node)))?,
        None => (cluster_revision, None),
    };
    let (settings, source) = match (&own, &cluster) {
        (Some(value), _) => (value.clone(), Source::Node),
        (None, Some(value)) => (value.clone(), Source::Cluster),
        (None, None) => (BackupSettings::defaults(), Source::Default),
    };
    Ok(Effective {
        settings,
        source,
        revision,
        own,
        cluster,
    })
}

/// Save one row, or clear it with `None`. Equal to what is stored: no new
/// revision, no audit row, `(current, true)` whatever revision was sent (a
/// double click or a retry is not a conflict). Otherwise `expected` must be
/// the row's current revision.
pub fn save(
    connection: &mut Connection,
    node: Option<&str>,
    expected: u64,
    settings: Option<&BackupSettings>,
    actor: &str,
    now: u64,
) -> Result<(u64, bool), SettingsError> {
    connection.execute_batch(MIGRATION)?;
    let row = key(node);
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (current, stored, corrupt) = match read_row(&transaction, &row) {
        Ok((current, stored)) => (current, stored, false),
        // A damaged row can be overwritten (or cleared) at its revision.
        Err(SettingsError::Corrupt(_)) => {
            let current: i64 = transaction.query_row(
                "SELECT revision FROM backup_settings WHERE key = ?1",
                [&row],
                |r| r.get(0),
            )?;
            (current as u64, None, true)
        }
        Err(error) => return Err(error),
    };
    if !corrupt && stored.as_ref() == settings && (current > 0 || settings.is_none()) {
        return Ok((current, true));
    }
    if current != expected {
        return Err(SettingsError::Conflict { current });
    }
    let next = current + 1;
    let text = settings.map(|settings| serde_json::to_string(settings).unwrap_or_default());
    transaction.execute(
        "INSERT INTO backup_settings (key, revision, settings, updated_unix_ms) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (key) DO UPDATE SET revision = excluded.revision, settings = excluded.settings,
             updated_unix_ms = excluded.updated_unix_ms",
        params![row, next as i64, text, now as i64],
    )?;
    let action = if settings.is_some() {
        "saved"
    } else {
        "cleared"
    };
    transaction.execute(
        "INSERT INTO backup_settings_audit (unix_ms, actor, action, node, revision, detail) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            now as i64,
            actor,
            action,
            node,
            next as i64,
            json!({"before": stored, "after": settings}).to_string()
        ],
    )?;
    transaction.commit()?;
    log_line(&format!(
        "event=backup-settings-{action} key={row} revision={next} actor={actor}"
    ));
    Ok((next, false))
}

pub fn audit_page(connection: &Connection, limit: usize) -> Result<Vec<Value>, SettingsError> {
    connection.execute_batch(MIGRATION)?;
    let mut statement = connection.prepare(
        "SELECT id, unix_ms, actor, action, node, revision, detail FROM backup_settings_audit ORDER BY id DESC LIMIT ?1",
    )?;
    let rows = statement
        .query_map([limit as i64], |row| {
            let detail: String = row.get(6)?;
            Ok(json!({
                "id": row.get::<_, i64>(0)?, "unixMs": row.get::<_, i64>(1)?,
                "actor": row.get::<_, String>(2)?, "action": row.get::<_, String>(3)?,
                "node": row.get::<_, Option<String>>(4)?, "revision": row.get::<_, i64>(5)?,
                "detail": serde_json::from_str::<Value>(&detail).unwrap_or(Value::Null),
            }))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// The `GET` answer.
pub fn view(connection: &Connection, node: Option<&str>, now: u64) -> Result<Value, SettingsError> {
    let found = effective(connection, node)?;
    let mut body = json!({
        "schema": SCHEMA,
        "node": node,
        "revision": found.revision,
        "source": found.source,
        "settings": found.settings,
        "nodeValue": found.own,
        "clusterValue": found.cluster,
        "defaults": BackupSettings::defaults(),
        "takesEffect": "next-tick",
    });
    if let Some(node) = node {
        let state = load_state(connection, node)?;
        // The next tick re-anchors a time far in the future; show the run
        // that will follow from that, not one a clock error put a year out.
        let mut anchored = state.clone();
        let clock_ahead = !reanchor_future(node, &mut anchored, now).is_empty();
        body["scheduled"] = json!({
            "armedUnixMs": state.armed_unix_ms,
            "lastStartUnixMs": state.last_start_unix_ms,
            "lastJob": state.last_job,
            "lastRetentionUnixMs": state.last_retention_unix_ms,
            "nextUnixMs": next_run(&found.settings.schedule, &anchored, now),
            "clockAhead": clock_ahead,
        });
    }
    Ok(body)
}

// ----------------------------------------------------------------------------
// The scheduler
// ----------------------------------------------------------------------------

/// What the loop asks a server for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Trigger {
    /// A whole-server backup (`capture-all`, `trigger: schedule`).
    Schedule,
    /// The daily retention pass (contract §5; L2 decides the job's shape).
    Retention,
}

impl Trigger {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Schedule => "schedule",
            Self::Retention => "retention",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QueueOutcome {
    Queued {
        job: String,
    },
    /// A `capture-all` is already queued or running on that server.
    Running {
        job: String,
    },
    /// It could not be queued (the reason is logged).
    Unavailable(String),
}

pub trait CaptureQueue {
    fn queue(&mut self, node: &str, trigger: Trigger, now: u64) -> QueueOutcome;
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScheduleState {
    pub armed_unix_ms: Option<u64>,
    pub last_start_unix_ms: Option<u64>,
    pub last_job: Option<String>,
    pub last_retention_unix_ms: Option<u64>,
}

fn opt(value: Option<i64>) -> Option<u64> {
    value.and_then(|v| u64::try_from(v).ok())
}

pub fn load_state(connection: &Connection, node: &str) -> Result<ScheduleState, SettingsError> {
    connection.execute_batch(MIGRATION)?;
    Ok(connection
        .query_row(
            "SELECT armed_unix_ms, last_start_unix_ms, last_job, last_retention_unix_ms FROM backup_schedule_state WHERE node = ?1",
            [node],
            |row| {
                Ok(ScheduleState {
                    armed_unix_ms: opt(row.get(0)?),
                    last_start_unix_ms: opt(row.get(1)?),
                    last_job: row.get(2)?,
                    last_retention_unix_ms: opt(row.get(3)?),
                })
            },
        )
        .optional()?
        .unwrap_or_default())
}

fn store_state(
    connection: &Connection,
    node: &str,
    state: &ScheduleState,
) -> Result<(), SettingsError> {
    let ms = |value: Option<u64>| value.map(|v| v as i64);
    connection.execute(
        "INSERT INTO backup_schedule_state (node, armed_unix_ms, last_start_unix_ms, last_job, last_retention_unix_ms)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT (node) DO UPDATE SET armed_unix_ms = excluded.armed_unix_ms,
             last_start_unix_ms = excluded.last_start_unix_ms, last_job = excluded.last_job,
             last_retention_unix_ms = excluded.last_retention_unix_ms",
        params![
            node,
            ms(state.armed_unix_ms),
            ms(state.last_start_unix_ms),
            state.last_job,
            ms(state.last_retention_unix_ms)
        ],
    )?;
    Ok(())
}

/// The slots count from the later of the last scheduled start and the moment
/// the schedule was switched on.
fn anchor(state: &ScheduleState) -> Option<u64> {
    match (state.last_start_unix_ms, state.armed_unix_ms) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    }
}

/// The latest `daily` slot at or before `now`.
fn latest_daily(times: &[String], now: u64) -> Option<u64> {
    let today = now - now % DAY_MS;
    times
        .iter()
        .filter_map(|time| daily_minutes(time))
        .map(|minutes| {
            let at = today + u64::from(minutes) * 60_000;
            if at <= now {
                at
            } else {
                at.saturating_sub(DAY_MS)
            }
        })
        .max()
}

/// The first `daily` slot after `after`.
fn next_daily(times: &[String], after: u64) -> Option<u64> {
    let today = after - after % DAY_MS;
    times
        .iter()
        .filter_map(|time| daily_minutes(time))
        .map(|minutes| {
            let at = today + u64::from(minutes) * 60_000;
            if at > after { at } else { at + DAY_MS }
        })
        .min()
}

/// The slot that is due now (its time, which names it in the log), if one is.
/// Only the latest slot is ever due: after downtime the schedule runs once.
pub fn due_slot(schedule: &Schedule, state: &ScheduleState, now: u64) -> Option<u64> {
    let anchor = anchor(state)?;
    match schedule.mode {
        Mode::Off => None,
        Mode::Every => {
            let at = anchor.saturating_add(u64::from(schedule.every_hours) * HOUR_MS);
            (at <= now).then_some(at)
        }
        Mode::Daily => latest_daily(&schedule.daily_utc, now).filter(|slot| *slot > anchor),
    }
}

/// When the next scheduled backup runs (`now` when one is due and waiting).
pub fn next_run(schedule: &Schedule, state: &ScheduleState, now: u64) -> Option<u64> {
    if schedule.mode == Mode::Off {
        return None;
    }
    // Not armed yet: the next tick arms it, counting from then.
    let anchor = anchor(state).unwrap_or(now);
    if due_slot(schedule, state, now).is_some() {
        return Some(now);
    }
    match schedule.mode {
        Mode::Off => None,
        Mode::Every => Some(anchor.saturating_add(u64::from(schedule.every_hours) * HOUR_MS)),
        Mode::Daily => next_daily(&schedule.daily_utc, anchor.max(now)),
    }
}

/// One thing the tick did, for tests and the log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TickEvent {
    Armed {
        node: String,
    },
    Disarmed {
        node: String,
    },
    Queued {
        node: String,
        trigger: Trigger,
        slot: u64,
        job: String,
    },
    Skipped {
        node: String,
        trigger: Trigger,
        slot: u64,
        reason: String,
    },
    /// L1-20 (L9-12 low 1): a stored time was more than a day ahead of
    /// `now` (the clock was once wrong); it was re-anchored at `now`.
    Clock {
        node: String,
        field: &'static str,
        stored: u64,
        now: u64,
    },
}

/// A stored schedule time later than `now` plus this is a clock error.
const CLOCK_AHEAD_MS: u64 = DAY_MS;

/// Re-anchor every stored time that is implausibly far in the future at
/// `now`, so a clock that was once far ahead can't stop the schedule until
/// that time comes round. Nothing runs early because of it: the schedule
/// counts from `now` again.
fn reanchor_future(node: &str, state: &mut ScheduleState, now: u64) -> Vec<TickEvent> {
    let mut events = Vec::new();
    let limit = now.saturating_add(CLOCK_AHEAD_MS);
    for (field, value) in [
        ("armed", &mut state.armed_unix_ms),
        ("lastStart", &mut state.last_start_unix_ms),
        ("lastRetention", &mut state.last_retention_unix_ms),
    ] {
        if let Some(stored) = *value
            && stored > limit
        {
            *value = Some(now);
            events.push(TickEvent::Clock {
                node: node.to_owned(),
                field,
                stored,
                now,
            });
        }
    }
    events
}

/// Remembers which skips were already logged: once per server, trigger and
/// slot (again only if the reason changes, say from down to busy). Also when
/// each server was first seen, before that is worth a row (see `tick`).
#[derive(Default)]
pub struct SkipLog(
    HashMap<(String, Trigger), (u64, String)>,
    HashMap<String, u64>,
);

/// A server seen for less than this gets no state row of its own: the
/// retention count starts in memory, so a server that only reports presence
/// for a moment (a test, a short lab boot) leaves the database as it was.
const ANCHOR_AFTER_MS: u64 = 10 * 60 * 1000;

impl SkipLog {
    fn first(&mut self, node: &str, trigger: Trigger, slot: u64, reason: &str) -> bool {
        let entry = (slot, reason.to_owned());
        self.0.insert((node.to_owned(), trigger), entry.clone()) != Some(entry)
    }

    fn forget(&mut self, node: &str, trigger: Trigger) {
        self.0.remove(&(node.to_owned(), trigger));
    }
}

/// One scheduler pass over `nodes` at `now`. `live` says whether a server is
/// up; `queue` queues the job. Returns what happened (skips only the first
/// time per slot).
pub fn tick(
    connection: &Connection,
    nodes: &[String],
    live: &dyn Fn(&str) -> bool,
    queue: &mut dyn CaptureQueue,
    skips: &mut SkipLog,
    now: u64,
) -> Result<Vec<TickEvent>, SettingsError> {
    connection.execute_batch(MIGRATION)?;
    let mut events = Vec::new();
    let nodes: BTreeSet<&String> = nodes.iter().filter(|node| valid_node(node)).collect();
    for node in nodes {
        let settings = match effective(connection, Some(node)) {
            Ok(found) => found.settings,
            Err(SettingsError::Corrupt(row)) => {
                log_line(&format!(
                    "event=backup-schedule-corrupt node={node} row={row}"
                ));
                continue;
            }
            Err(error) => return Err(error),
        };
        let mut state = load_state(connection, node)?;
        let before = state.clone();
        events.extend(reanchor_future(node, &mut state, now));
        // The schedule.
        if settings.schedule.mode == Mode::Off {
            if state.armed_unix_ms.take().is_some() {
                events.push(TickEvent::Disarmed { node: node.clone() });
                skips.forget(node, Trigger::Schedule);
            }
        } else if state.armed_unix_ms.is_none() {
            state.armed_unix_ms = Some(now);
            events.push(TickEvent::Armed { node: node.clone() });
        } else if let Some(slot) = due_slot(&settings.schedule, &state, now) {
            match attempt(node, Trigger::Schedule, live, queue, now) {
                Ok(job) => {
                    state.last_start_unix_ms = Some(now);
                    state.last_job = Some(job.clone());
                    skips.forget(node, Trigger::Schedule);
                    events.push(TickEvent::Queued {
                        node: node.clone(),
                        trigger: Trigger::Schedule,
                        slot,
                        job,
                    });
                }
                Err(reason) => {
                    if skips.first(node, Trigger::Schedule, slot, &reason) {
                        events.push(TickEvent::Skipped {
                            node: node.clone(),
                            trigger: Trigger::Schedule,
                            slot,
                            reason,
                        });
                    }
                }
            }
        }
        // The daily retention pass, for every server (whatever its schedule:
        // Back up now archives need pruning too). The first sight starts the
        // count: kept in memory, and written once it is ten minutes old or
        // with any other change to the row.
        match state.last_retention_unix_ms {
            None => {
                let seen = *skips.1.entry(node.clone()).or_insert(now);
                if now.saturating_sub(seen) >= ANCHOR_AFTER_MS || state != before {
                    state.last_retention_unix_ms = Some(seen);
                }
            }
            Some(last) if now.saturating_sub(last) >= RETENTION_EVERY_MS => {
                let slot = last + RETENTION_EVERY_MS;
                match attempt(node, Trigger::Retention, live, queue, now) {
                    Ok(job) => {
                        state.last_retention_unix_ms = Some(now);
                        skips.forget(node, Trigger::Retention);
                        events.push(TickEvent::Queued {
                            node: node.clone(),
                            trigger: Trigger::Retention,
                            slot,
                            job,
                        });
                    }
                    Err(reason) => {
                        if skips.first(node, Trigger::Retention, slot, &reason) {
                            events.push(TickEvent::Skipped {
                                node: node.clone(),
                                trigger: Trigger::Retention,
                                slot,
                                reason,
                            });
                        }
                    }
                }
            }
            Some(_) => {}
        }
        if state != before {
            store_state(connection, node, &state)?;
        }
    }
    for event in &events {
        log_line(&event_line(event));
    }
    Ok(events)
}

fn attempt(
    node: &str,
    trigger: Trigger,
    live: &dyn Fn(&str) -> bool,
    queue: &mut dyn CaptureQueue,
    now: u64,
) -> Result<String, String> {
    if !live(node) {
        return Err("node-down".into());
    }
    match queue.queue(node, trigger, now) {
        QueueOutcome::Queued { job } => Ok(job),
        QueueOutcome::Running { job } => Err(format!("capture-all-running job={job}")),
        QueueOutcome::Unavailable(reason) => Err(reason),
    }
}

pub fn event_line(event: &TickEvent) -> String {
    match event {
        TickEvent::Armed { node } => format!("event=backup-schedule-armed node={node}"),
        TickEvent::Disarmed { node } => format!("event=backup-schedule-off node={node}"),
        TickEvent::Clock {
            node,
            field,
            stored,
            now,
        } => format!(
            "event=backup-schedule-clock node={node} field={field} storedUnixMs={stored} nowUnixMs={now} action=reanchored"
        ),
        TickEvent::Queued {
            node,
            trigger,
            slot,
            job,
        } => format!(
            "event=backup-schedule-queued node={node} trigger={} slot={slot} job={job}",
            trigger.as_str()
        ),
        TickEvent::Skipped {
            node,
            trigger,
            slot,
            reason,
        } => format!(
            "event=backup-schedule-skipped node={node} trigger={} slot={slot} reason={reason}",
            trigger.as_str()
        ),
    }
}

fn log_line(line: &str) {
    // stdout may be closed (a test that read only `listening=`): never panic.
    let _ = writeln!(std::io::stdout().lock(), "{line}");
}

/// The production queue: the Backup plugin's job store in the Controller's
/// database (L2-25).
///
/// A scheduled backup is a `capture-all` with `trigger: schedule` and
/// `scope: players`; the daily retention pass is the same kind with
/// `scope: retention-only`. Both carry the server's effective retention
/// settings at queue time. A `capture-all` already queued or claimed on the
/// server answers `Running`; anything else that stops the queueing answers
/// `Unavailable` with the error code, which the loop logs.
pub struct JobStoreQueue {
    pub database: PathBuf,
}

impl CaptureQueue for JobStoreQueue {
    fn queue(&mut self, node: &str, trigger: Trigger, now: u64) -> QueueOutcome {
        let settings = match open(&self.database).and_then(|c| effective(&c, Some(node))) {
            Ok(effective) => effective.settings,
            Err(_) => return QueueOutcome::Unavailable("backup-settings-unreadable".into()),
        };
        let retention = retention_for(&settings);
        let scope = match trigger {
            Trigger::Schedule => "players",
            Trigger::Retention => "retention-only",
        };
        let mut store = match BackupJobStore::open(&self.database) {
            Ok(store) => store,
            Err(error) => return QueueOutcome::Unavailable(error.status_code().1.into()),
        };
        match store.queue_capture_all(node, "schedule", scope, retention, "scheduler", None, now) {
            Ok((job, _)) => QueueOutcome::Queued { job: job.job_id },
            Err(JobError::CaptureAllRunning(job)) => QueueOutcome::Running { job },
            Err(error) => QueueOutcome::Unavailable(error.status_code().1.into()),
        }
    }
}

/// A server is up when its Commands plugin reported presence recently
/// (`presence::STALE_AFTER_MS`).
pub fn presence_live(now: i64) -> impl Fn(&str) -> bool {
    let fresh: BTreeSet<String> = presence::global()
        .lock()
        .map(|registry| {
            registry.to_json(now)["nodes"]
                .as_array()
                .map(|nodes| {
                    nodes
                        .iter()
                        .filter_map(|node| node["node"].as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default()
        })
        .unwrap_or_default();
    move |node: &str| fresh.contains(node)
}

/// Every server the loop looks at: the configured vaults, servers with their
/// own backup settings, and servers reporting presence.
pub fn known_nodes(connection: &Connection, configured: &[String], now: i64) -> Vec<String> {
    let mut nodes: BTreeSet<String> = configured.iter().cloned().collect();
    if let Ok(mut statement) =
        connection.prepare("SELECT substr(key, 8) FROM backup_settings WHERE key LIKE 'backup:%'")
        && let Ok(rows) = statement.query_map([], |row| row.get::<_, String>(0))
    {
        nodes.extend(rows.flatten());
    }
    if let Ok(registry) = presence::global().lock()
        && let Some(fresh) = registry.to_json(now)["nodes"].as_array()
    {
        nodes.extend(
            fresh
                .iter()
                .filter_map(|node| node["node"].as_str().map(str::to_owned)),
        );
    }
    nodes.into_iter().filter(|node| valid_node(node)).collect()
}

async fn scheduler_loop(database: PathBuf, configured: Vec<String>) {
    let mut interval = tokio::time::interval(TICK);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let skips = Arc::new(Mutex::new(SkipLog::default()));
    loop {
        interval.tick().await;
        let (database, configured, skips) = (database.clone(), configured.clone(), skips.clone());
        let result = tokio::task::spawn_blocking(move || -> Result<(), SettingsError> {
            let connection = open(&database)?;
            let now = now_ms();
            let nodes = known_nodes(&connection, &configured, now as i64);
            let live = presence_live(now as i64);
            let mut queue = JobStoreQueue { database };
            let mut skips = skips.lock().unwrap_or_else(|poison| poison.into_inner());
            tick(&connection, &nodes, &live, &mut queue, &mut skips, now).map(|_| ())
        })
        .await;
        match result {
            Ok(Ok(())) => {}
            Ok(Err(error)) => log_line(&format!("event=backup-schedule-error error={error:?}")),
            Err(_) => log_line("event=backup-schedule-error error=panicked"),
        }
    }
}

// ----------------------------------------------------------------------------
// Routes (operator)
// ----------------------------------------------------------------------------

#[derive(Clone)]
struct SettingsState {
    gate: Arc<Gate>,
    database: PathBuf,
    /// The servers with a backup vault, which are those with the Backup plugin.
    plugin_nodes: Arc<BTreeSet<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NodeQuery {
    node: Option<String>,
}

fn no_store(status: StatusCode, body: Value) -> Response {
    (status, [(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

fn operator(state: &SettingsState, headers: &HeaderMap) -> Result<(), Box<Response>> {
    let authorization = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok());
    let refusal = match state.gate.authenticate(authorization) {
        Ok(Principal::Operator) => return Ok(()),
        Ok(Principal::Node(_)) => Refusal::OPERATOR_REQUIRED,
        Err(refusal) => refusal,
    };
    let status = StatusCode::from_u16(refusal.status).unwrap_or(StatusCode::UNAUTHORIZED);
    let mut response = no_store(status, json!({"error": refusal.code}));
    if status == StatusCode::UNAUTHORIZED {
        response.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            header::HeaderValue::from_static("Bearer"),
        );
    }
    Err(Box::new(response))
}

fn node_param(query: &NodeQuery) -> Result<Option<String>, Box<Response>> {
    match query.node.as_deref() {
        None => Ok(None),
        Some(node) if valid_node(node) => Ok(Some(node.to_owned())),
        Some(_) => Err(Box::new(refusal("node"))),
    }
}

fn failure(error: SettingsError) -> Response {
    match error {
        SettingsError::Conflict { current } => no_store(
            StatusCode::CONFLICT,
            json!({"error": "revision-conflict", "current": current, "revision": current,
                   "message": "These settings were changed since you read them. Reload and try again."}),
        ),
        SettingsError::Corrupt(key) => no_store(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"error": "backup-settings-corrupt", "key": key}),
        ),
        SettingsError::Store(_) => no_store(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"error": "backup-settings-store"}),
        ),
    }
}

fn open(path: &Path) -> Result<Connection, SettingsError> {
    let connection = Connection::open(path)?;
    connection.busy_timeout(Duration::from_secs(2))?;
    connection.pragma_update(None, "trusted_schema", false)?;
    connection.execute_batch(MIGRATION)?;
    Ok(connection)
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

// The error is the finished HTTP answer, returned straight from the handler.
#[allow(clippy::result_large_err)]
async fn blocking<T: Send + 'static>(
    state: &SettingsState,
    work: impl FnOnce(&mut Connection) -> Result<T, SettingsError> + Send + 'static,
) -> Result<T, Response> {
    let path = state.database.clone();
    match tokio::task::spawn_blocking(move || work(&mut open(&path)?)).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(error)) => Err(failure(error)),
        Err(_) => Err(no_store(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"error": "backup-settings-store"}),
        )),
    }
}

async fn get_settings(
    State(state): State<SettingsState>,
    headers: HeaderMap,
    Query(query): Query<NodeQuery>,
) -> Response {
    if let Err(response) = operator(&state, &headers) {
        return *response;
    }
    let node = match node_param(&query) {
        Ok(node) => node,
        Err(response) => return *response,
    };
    match blocking(&state, move |connection| {
        view(connection, node.as_deref(), now_ms())
    })
    .await
    {
        Ok(body) => no_store(StatusCode::OK, body),
        Err(response) => response,
    }
}

/// `{revision, settings}`: settings an object, or null to clear the row.
fn parse_put(body: &[u8]) -> Result<(u64, Option<BackupSettings>), String> {
    let Ok(Value::Object(object)) = serde_json::from_slice::<Value>(body) else {
        return Err("body".into());
    };
    let object: Map<String, Value> = object;
    if let Some(other) = object
        .keys()
        .find(|key| !matches!(key.as_str(), "revision" | "settings"))
    {
        return Err(other.clone());
    }
    let revision = object
        .get("revision")
        .and_then(Value::as_u64)
        .ok_or("revision")?;
    let settings = match object.get("settings") {
        None => return Err("settings".into()),
        Some(Value::Null) => None,
        Some(value) => Some(parse_settings(value)?),
    };
    Ok((revision, settings))
}

async fn put_settings(
    State(state): State<SettingsState>,
    headers: HeaderMap,
    Query(query): Query<NodeQuery>,
    body: Bytes,
) -> Response {
    if let Err(response) = operator(&state, &headers) {
        return *response;
    }
    let node = match node_param(&query) {
        Ok(node) => node,
        Err(response) => return *response,
    };
    let (revision, settings) = match parse_put(&body) {
        Ok(put) => put,
        Err(field) => return refusal(&field),
    };
    match blocking(&state, move |connection| {
        let now = now_ms();
        let (saved, unchanged) = save(
            connection,
            node.as_deref(),
            revision,
            settings.as_ref(),
            "operator",
            now,
        )?;
        let mut body = view(connection, node.as_deref(), now)?;
        body["revision"] = json!(saved);
        body["unchanged"] = json!(unchanged);
        body["key"] = json!(key(node.as_deref()));
        Ok(body)
    })
    .await
    {
        Ok(body) => no_store(StatusCode::OK, body),
        Err(response) => response,
    }
}

async fn audit_route(State(state): State<SettingsState>, headers: HeaderMap) -> Response {
    if let Err(response) = operator(&state, &headers) {
        return *response;
    }
    match blocking(&state, |connection| audit_page(connection, AUDIT_PAGE)).await {
        Ok(entries) => no_store(StatusCode::OK, json!({"entries": entries})),
        Err(response) => response,
    }
}

// ----------------------------------------------------------------------------
// L1-21: Back up now (BACKUP-SCHEDULES.md §2) and the before-restart call (§4)
// ----------------------------------------------------------------------------

/// The longest `wait` the before-restart call may ask for (contract §4).
pub const MAX_CAPTURE_WAIT_SECONDS: u64 = 300;
/// How often a waiting `POST` looks at its job again.
const CAPTURE_POLL: Duration = Duration::from_millis(250);

/// The job's retention: the server's effective settings when it is queued.
fn retention_for(settings: &BackupSettings) -> CaptureAllRetention {
    CaptureAllRetention {
        keep_count: settings.keep_count,
        keep_days: settings.keep_days,
        vault_cap_gib: settings.vault_cap_gib,
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CaptureQuery {
    node: Option<String>,
    trigger: Option<String>,
    wait: Option<String>,
}

fn capture_refusal(field: &str) -> Response {
    no_store(
        StatusCode::BAD_REQUEST,
        json!({"error": "capture-all-invalid", "field": field}),
    )
}

/// The job store's own codes (as `/v1/backup/jobs` answers them), with the
/// running job's id on `409 capture-all-running`.
fn capture_job_error(error: JobError) -> Response {
    let (status, code) = error.status_code();
    let mut body = json!({"error": code});
    match &error {
        JobError::CaptureAllRunning(job) => body["jobId"] = json!(job),
        JobError::Invalid(field) => body["field"] = json!(field),
        _ => {}
    }
    no_store(
        StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        body,
    )
}

fn plugin_absent(node: &str) -> Response {
    no_store(
        StatusCode::CONFLICT,
        json!({"error": "backup-plugin-absent", "node": node}),
    )
}

/// The finished HTTP answer for a refusal, boxed (clippy `result_large_err`).
type Boxed = Box<Response>;

fn boxed_failure(error: SettingsError) -> Boxed {
    Box::new(failure(error))
}

fn boxed_job_error(error: JobError) -> Boxed {
    Box::new(capture_job_error(error))
}

async fn capture_blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, Boxed> + Send + 'static,
) -> Result<T, Boxed> {
    match tokio::task::spawn_blocking(work).await {
        Ok(result) => result,
        Err(_) => Err(Box::new(no_store(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"error": "backup-jobs-store"}),
        ))),
    }
}

enum QueueError {
    Settings(SettingsError),
    Jobs(JobError),
}

impl QueueError {
    fn into_response(self) -> Response {
        match self {
            Self::Settings(error) => failure(error),
            Self::Jobs(error) => capture_job_error(error),
        }
    }

    /// One server's refusal inside the every-server answer.
    fn to_json(&self) -> Value {
        match self {
            Self::Settings(_) => json!({"error": "backup-settings-store"}),
            Self::Jobs(error) => {
                let mut body = json!({"error": error.status_code().1});
                if let JobError::CaptureAllRunning(job) = error {
                    body["jobId"] = json!(job);
                }
                body
            }
        }
    }
}

/// Queue one `capture-all` (`scope: players`) with the server's effective
/// retention. `(job, replayed)`.
fn queue_now(
    database: &Path,
    node: &str,
    trigger: &str,
    key: Option<&str>,
    now: u64,
) -> Result<(JobView, bool), QueueError> {
    let connection = open(database).map_err(QueueError::Settings)?;
    let settings = effective(&connection, Some(node))
        .map_err(QueueError::Settings)?
        .settings;
    let mut store = BackupJobStore::open(database).map_err(QueueError::Jobs)?;
    store
        .queue_capture_all(
            node,
            trigger,
            "players",
            retention_for(&settings),
            "operator",
            key,
            now,
        )
        .map_err(QueueError::Jobs)
}

fn finished(state: &str) -> bool {
    matches!(state, "succeeded" | "failed" | "cancelled")
}

/// One run as the app shows it: `scope` and `trigger` from the job request,
/// the counters from `result.captureAll` once there are any.
pub fn run_view(job: &JobView) -> Value {
    let mut view = json!({
        "jobId": job.job_id,
        "trigger": job.request["trigger"],
        "scope": job.request["scope"],
        "state": job.state,
        "requestedBy": job.requested_by,
        "createdUnixMs": job.created_unix_ms,
        "startedUnixMs": job.claimed_unix_ms,
        "finishedUnixMs": job.finished_unix_ms,
        "outcome": job.outcome,
    });
    if let Some(counters) = job
        .result
        .as_ref()
        .map(|result| &result["captureAll"])
        .filter(|counters| counters.is_object())
    {
        for field in [
            "groups",
            "captured",
            "alreadyInRun",
            "skipped",
            "failed",
            "pruned",
            "vaultBytes",
        ] {
            if let Some(value) = counters.get(field) {
                view[field] = value.clone();
            }
        }
    }
    view
}

/// The `GET /v1/backup/capture-all?node=` answer.
pub fn capture_status(database: &Path, node: &str, plugin: bool, now: u64) -> Result<Value, Boxed> {
    let connection = open(database).map_err(boxed_failure)?;
    let settings = effective(&connection, Some(node))
        .map_err(boxed_failure)?
        .settings;
    let mut state = load_state(&connection, node).map_err(boxed_failure)?;
    reanchor_future(node, &mut state, now);
    let next = next_run(&settings.schedule, &state, now)
        .map(|at| json!({"trigger": "schedule", "atUnixMs": at}));
    let store = BackupJobStore::open(database).map_err(boxed_job_error)?;
    let running = store.capture_all_running(node).map_err(boxed_job_error)?;
    let last = store.capture_all_last(node).map_err(boxed_job_error)?;
    let cap_blocked = last
        .as_ref()
        .and_then(|job| job.result.as_ref())
        .and_then(|result| result["captureAll"]["capBlocked"].as_bool())
        .unwrap_or(false);
    Ok(json!({
        "node": node,
        "backupPlugin": plugin,
        "running": running.as_ref().map(run_view),
        "last": last.as_ref().map(run_view),
        "next": next,
        "capBlocked": cap_blocked,
    }))
}

async fn capture_get(
    State(state): State<SettingsState>,
    headers: HeaderMap,
    Query(query): Query<NodeQuery>,
) -> Response {
    if let Err(response) = operator(&state, &headers) {
        return *response;
    }
    let node = match query.node.as_deref() {
        Some(node) if valid_node(node) => node.to_owned(),
        _ => return capture_refusal("node"),
    };
    let plugin = state.plugin_nodes.contains(&node);
    let database = state.database.clone();
    match capture_blocking(move || capture_status(&database, &node, plugin, now_ms())).await {
        Ok(body) => no_store(StatusCode::OK, body),
        Err(response) => *response,
    }
}

/// `POST /v1/backup/capture-all[?node=][&trigger=before-restart][&wait=<s>]`.
async fn capture_post(
    State(state): State<SettingsState>,
    headers: HeaderMap,
    Query(query): Query<CaptureQuery>,
    body: Bytes,
) -> Response {
    if let Err(response) = operator(&state, &headers) {
        return *response;
    }
    if !body.is_empty() {
        return capture_refusal("body");
    }
    let node = match query.node.as_deref() {
        None => None,
        Some(node) if valid_node(node) => Some(node.to_owned()),
        Some(_) => return capture_refusal("node"),
    };
    // `schedule` is the scheduler's own trigger, never the route's.
    let trigger = match query.trigger.as_deref().unwrap_or("manual") {
        trigger @ ("manual" | "before-restart") => trigger.to_owned(),
        _ => return capture_refusal("trigger"),
    };
    let wait = match query.wait.as_deref() {
        None => None,
        Some(text) => match text.parse::<u64>() {
            Ok(seconds) if seconds <= MAX_CAPTURE_WAIT_SECONDS => Some(seconds),
            _ => return capture_refusal("wait"),
        },
    };
    let key = headers
        .get("idempotency-key")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let Some(node) = node else {
        if wait.is_some() {
            return capture_refusal("wait");
        }
        return capture_every(&state, trigger, key).await;
    };
    if !state.plugin_nodes.contains(&node) {
        return plugin_absent(&node);
    }
    let database = state.database.clone();
    let queued = capture_blocking(move || {
        queue_now(&database, &node, &trigger, key.as_deref(), now_ms())
            .map_err(|error| Box::new(error.into_response()))
    })
    .await;
    let (mut job, replayed) = match queued {
        Ok(queued) => queued,
        Err(response) => return *response,
    };
    let Some(wait) = wait else {
        let status = if replayed {
            StatusCode::OK
        } else {
            StatusCode::CREATED
        };
        return no_store(status, json!({"job": job, "replayed": replayed}));
    };
    // §4: wait for the job to end, at most `wait` seconds. The supervisor's
    // own timeout is `wait + 10`, so this always answers first.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(wait);
    while !finished(&job.state) {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            break;
        }
        tokio::time::sleep(CAPTURE_POLL.min(deadline - now)).await;
        let database = state.database.clone();
        let id = job.job_id.clone();
        job = match capture_blocking(move || {
            BackupJobStore::open(&database)
                .and_then(|store| store.get(&id))
                .map_err(boxed_job_error)
        })
        .await
        {
            Ok(job) => job,
            Err(response) => return *response,
        };
    }
    let outcome = match job.state.as_str() {
        "succeeded" => "succeeded",
        "failed" | "cancelled" => "failed",
        _ => "running",
    };
    no_store(
        StatusCode::OK,
        json!({"job": job, "state": outcome, "replayed": replayed}),
    )
}

/// No `node`: one job per server with the Backup plugin. Each server answers
/// for itself (a job, or why not); an `Idempotency-Key` is made per server.
async fn capture_every(state: &SettingsState, trigger: String, key: Option<String>) -> Response {
    let nodes: Vec<String> = state.plugin_nodes.iter().cloned().collect();
    if nodes.is_empty() {
        return no_store(
            StatusCode::CONFLICT,
            json!({"error": "backup-plugin-absent", "node": null}),
        );
    }
    let database = state.database.clone();
    let outcome = capture_blocking(move || {
        let now = now_ms();
        let mut created = false;
        let jobs: Vec<Value> = nodes
            .iter()
            .map(|node| {
                let key = key.as_ref().map(|key| format!("{key}:{node}"));
                match queue_now(&database, node, &trigger, key.as_deref(), now) {
                    Ok((job, replayed)) => {
                        created |= !replayed;
                        json!({"node": node, "job": job, "replayed": replayed})
                    }
                    Err(refused) => {
                        let mut entry = refused.to_json();
                        entry["node"] = json!(node);
                        entry
                    }
                }
            })
            .collect();
        Ok((jobs, created))
    })
    .await;
    match outcome {
        Ok((jobs, created)) => no_store(
            if created {
                StatusCode::CREATED
            } else {
                StatusCode::OK
            },
            json!({"jobs": jobs}),
        ),
        Err(response) => *response,
    }
}

/// `GET/PUT /v1/backup/settings[?node=]`, `GET /v1/backup/settings/audit`
/// and `POST/GET /v1/backup/capture-all[?node=]` on the Controller's
/// database, and the scheduler loop over `configured` (the backup vaults'
/// nodes, which are the servers with the Backup plugin) plus any server with
/// settings or presence.
pub fn routes(gate: Arc<Gate>, database: &Path, configured: Vec<String>) -> Router {
    // The tables exist before the Controller answers anything, not whenever
    // the scheduler's first tick gets to them: a client comparing the
    // database before and after a restart sees one schema.
    if let Err(error) = open(database) {
        eprintln!("event=backup-settings-migrate-failed error={error:?}");
    }
    let plugin_nodes: Arc<BTreeSet<String>> = Arc::new(configured.iter().cloned().collect());
    tokio::spawn(scheduler_loop(database.to_path_buf(), configured));
    Router::new()
        .route("/v1/backup/settings", get(get_settings).put(put_settings))
        .route("/v1/backup/settings/audit", get(audit_route))
        .route(
            "/v1/backup/capture-all",
            get(capture_get).post(capture_post),
        )
        .with_state(SettingsState {
            gate,
            database: database.to_path_buf(),
            plugin_nodes,
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: u64 = 1_800_000_000_000 - 1_800_000_000_000 % DAY_MS; // a UTC midnight

    fn db() -> Connection {
        let connection = Connection::open_in_memory().unwrap();
        connection.execute_batch(MIGRATION).unwrap();
        connection
    }

    fn settings(value: Value) -> BackupSettings {
        parse_settings(&value).unwrap()
    }

    #[derive(Default)]
    struct FakeQueue {
        calls: Vec<(String, Trigger, u64)>,
        running: BTreeSet<String>,
        broken: bool,
    }

    impl CaptureQueue for FakeQueue {
        fn queue(&mut self, node: &str, trigger: Trigger, now: u64) -> QueueOutcome {
            if self.broken {
                return QueueOutcome::Unavailable("capture-all-not-built".into());
            }
            if trigger == Trigger::Schedule && self.running.contains(node) {
                return QueueOutcome::Running {
                    job: "job-r".into(),
                };
            }
            self.calls.push((node.to_owned(), trigger, now));
            QueueOutcome::Queued {
                job: format!("job-{}", self.calls.len()),
            }
        }
    }

    fn schedules(events: &[TickEvent]) -> Vec<(String, u64)> {
        events
            .iter()
            .filter_map(|event| match event {
                TickEvent::Queued {
                    node,
                    trigger: Trigger::Schedule,
                    slot,
                    ..
                } => Some((node.clone(), *slot)),
                _ => None,
            })
            .collect()
    }

    fn put(connection: &mut Connection, node: Option<&str>, value: Value) {
        let revision = effective(connection, node).unwrap().revision;
        save(
            connection,
            node,
            revision,
            Some(&settings(value)),
            "test",
            1,
        )
        .unwrap();
    }

    #[test]
    fn defaults_and_validation_name_the_field() {
        let defaults = BackupSettings::defaults();
        assert_eq!(
            serde_json::to_value(&defaults).unwrap(),
            json!({"schedule": {"mode": "off", "everyHours": 6, "dailyUtc": ["04:00"]},
                   "beforeRestart": false, "withCleanup": true, "scope": "players",
                   "keepCount": 5, "keepDays": 14, "vaultCapGiB": 0})
        );
        assert_eq!(parse_settings(&json!({})).unwrap(), defaults);
        let full = settings(
            json!({"schedule": {"mode": "daily", "everyHours": 168, "dailyUtc": ["23:59", "00:00"]},
            "beforeRestart": true, "withCleanup": false, "scope": "players", "keepCount": 100, "keepDays": 0, "vaultCapGiB": 10000}),
        );
        assert_eq!(full.schedule.daily_utc, vec!["00:00", "23:59"]);
        for (bad, field) in [
            (json!([]), "settings"),
            (json!({"extra": 1}), "extra"),
            (json!({"schedule": {"mode": "weekly"}}), "schedule.mode"),
            (json!({"schedule": {"cron": "x"}}), "schedule.cron"),
            (
                json!({"schedule": {"everyHours": 0}}),
                "schedule.everyHours",
            ),
            (
                json!({"schedule": {"everyHours": 169}}),
                "schedule.everyHours",
            ),
            (
                json!({"schedule": {"everyHours": 1.5}}),
                "schedule.everyHours",
            ),
            (
                json!({"schedule": {"everyHours": "6"}}),
                "schedule.everyHours",
            ),
            (json!({"schedule": {"dailyUtc": []}}), "schedule.dailyUtc"),
            (
                json!({"schedule": {"dailyUtc": ["24:00"]}}),
                "schedule.dailyUtc",
            ),
            (
                json!({"schedule": {"dailyUtc": ["4:00"]}}),
                "schedule.dailyUtc",
            ),
            (
                json!({"schedule": {"dailyUtc": ["04:60"]}}),
                "schedule.dailyUtc",
            ),
            (
                json!({"schedule": {"dailyUtc": ["04:00", "04:00"]}}),
                "schedule.dailyUtc",
            ),
            (
                json!({"schedule": {"dailyUtc": ["00:00","01:00","02:00","03:00","04:00","05:00","06:00","07:00","08:00"]}}),
                "schedule.dailyUtc",
            ),
            (json!({"schedule": "off"}), "schedule"),
            (json!({"beforeRestart": "yes"}), "beforeRestart"),
            (json!({"withCleanup": 1}), "withCleanup"),
            (json!({"scope": "owner"}), "scope"),
            (json!({"scope": "all"}), "scope"),
            (json!({"keepCount": 0}), "keepCount"),
            (json!({"keepCount": 101}), "keepCount"),
            (json!({"keepDays": 366}), "keepDays"),
            (json!({"keepDays": -1}), "keepDays"),
            (json!({"vaultCapGiB": 10001}), "vaultCapGiB"),
        ] {
            assert_eq!(parse_settings(&bad).unwrap_err(), field, "{bad}");
            assert!(!field_message(field).is_empty());
        }
        assert_eq!(parse_put(br#"{"revision":0}"#).unwrap_err(), "settings");
        assert_eq!(parse_put(br#"{"settings":null}"#).unwrap_err(), "revision");
        assert_eq!(
            parse_put(br#"{"revision":0,"settings":null,"x":1}"#).unwrap_err(),
            "x"
        );
        assert_eq!(parse_put(b"nope").unwrap_err(), "body");
        assert_eq!(
            parse_put(br#"{"revision":2,"settings":null}"#).unwrap(),
            (2, None)
        );
    }

    #[test]
    fn precedence_revisions_unchanged_and_clearing() {
        let mut connection = db();
        let found = effective(&connection, Some("alpha")).unwrap();
        assert_eq!((found.source, found.revision), (Source::Default, 0));
        // Cluster row.
        let every = settings(json!({"schedule": {"mode": "every", "everyHours": 12}}));
        assert_eq!(
            save(&mut connection, None, 0, Some(&every), "op", 1).unwrap(),
            (1, false)
        );
        let found = effective(&connection, Some("alpha")).unwrap();
        assert_eq!((found.source, found.revision), (Source::Cluster, 0));
        assert_eq!(found.settings, every);
        // The same body again: unchanged, whatever revision was sent.
        assert_eq!(
            save(&mut connection, None, 0, Some(&every), "op", 2).unwrap(),
            (1, true)
        );
        assert_eq!(
            save(&mut connection, None, 1, Some(&every), "op", 2).unwrap(),
            (1, true)
        );
        // A stale revision with a different body is a conflict.
        let daily = settings(json!({"schedule": {"mode": "daily"}}));
        assert!(matches!(
            save(&mut connection, None, 0, Some(&daily), "op", 3),
            Err(SettingsError::Conflict { current: 1 })
        ));
        // A server override wins.
        assert_eq!(
            save(&mut connection, Some("alpha"), 0, Some(&daily), "op", 4).unwrap(),
            (1, false)
        );
        let found = effective(&connection, Some("alpha")).unwrap();
        assert_eq!((found.source, found.revision), (Source::Node, 1));
        assert_eq!(
            effective(&connection, Some("beta")).unwrap().source,
            Source::Cluster
        );
        // Clearing it: the revision moves on, the cluster row applies again.
        assert_eq!(
            save(&mut connection, Some("alpha"), 1, None, "op", 5).unwrap(),
            (2, false)
        );
        let found = effective(&connection, Some("alpha")).unwrap();
        assert_eq!((found.source, found.revision), (Source::Cluster, 2));
        // Clearing again (or clearing what never existed) is unchanged.
        assert_eq!(
            save(&mut connection, Some("alpha"), 0, None, "op", 6).unwrap(),
            (2, true)
        );
        assert_eq!(
            save(&mut connection, Some("gamma"), 0, None, "op", 6).unwrap(),
            (0, true)
        );
        // A brand-new row saved with the defaults is a real save (revision 1).
        let defaults = BackupSettings::defaults();
        assert_eq!(
            save(&mut connection, Some("beta"), 0, Some(&defaults), "op", 7).unwrap(),
            (1, false)
        );
        // Audited: three saves and one clear, newest first.
        let audit = audit_page(&connection, 10).unwrap();
        let actions: Vec<_> = audit
            .iter()
            .map(|e| {
                (
                    e["action"].as_str().unwrap(),
                    e["node"].as_str().unwrap_or("-"),
                )
            })
            .collect();
        assert_eq!(
            actions,
            vec![
                ("saved", "beta"),
                ("cleared", "alpha"),
                ("saved", "alpha"),
                ("saved", "-")
            ]
        );
        assert_eq!(audit[1]["detail"]["after"], Value::Null);
        assert_eq!(audit[1]["detail"]["before"]["schedule"]["mode"], "daily");
        // A damaged row is reported, and can be overwritten at its revision.
        connection
            .execute(
                "UPDATE backup_settings SET settings = 'nope' WHERE key = 'backup:beta'",
                [],
            )
            .unwrap();
        assert!(matches!(
            effective(&connection, Some("beta")),
            Err(SettingsError::Corrupt(_))
        ));
        assert_eq!(
            save(&mut connection, Some("beta"), 1, Some(&daily), "op", 8).unwrap(),
            (2, false)
        );
        assert_eq!(
            effective(&connection, Some("beta")).unwrap().settings,
            daily
        );
    }

    #[test]
    fn every_runs_after_the_interval_from_the_last_start() {
        let mut connection = db();
        let (mut queue, mut skips) = (FakeQueue::default(), SkipLog::default());
        let nodes = vec!["alpha".to_owned()];
        let up = |_: &str| true;
        // Off: nothing, ever.
        assert!(
            schedules(&tick(&connection, &nodes, &up, &mut queue, &mut skips, T0).unwrap())
                .is_empty()
        );
        put(
            &mut connection,
            None,
            json!({"schedule": {"mode": "every", "everyHours": 6}}),
        );
        // Switched on: armed now, nothing runs yet.
        let events = tick(
            &connection,
            &nodes,
            &up,
            &mut queue,
            &mut skips,
            T0 + 30_000,
        )
        .unwrap();
        assert!(events.contains(&TickEvent::Armed {
            node: "alpha".into()
        }));
        assert!(schedules(&events).is_empty());
        let state = load_state(&connection, "alpha").unwrap();
        assert_eq!(
            next_run(&every_schedule(6), &state, T0 + 60_000),
            Some(T0 + 30_000 + 6 * HOUR_MS)
        );
        // Just before the interval: nothing. At the first tick after: one run.
        let ticks = |from: u64, to: u64| (from..to).step_by(30_000);
        let mut runs = Vec::new();
        for now in ticks(T0 + 60_000, T0 + 30_000 + 13 * HOUR_MS) {
            runs.extend(schedules(
                &tick(&connection, &nodes, &up, &mut queue, &mut skips, now).unwrap(),
            ));
        }
        assert_eq!(
            runs,
            vec![
                ("alpha".into(), T0 + 30_000 + 6 * HOUR_MS),
                ("alpha".into(), T0 + 30_000 + 12 * HOUR_MS)
            ]
        );
        let state = load_state(&connection, "alpha").unwrap();
        assert_eq!(state.last_start_unix_ms, Some(T0 + 30_000 + 12 * HOUR_MS));
        assert_eq!(state.last_job.as_deref(), Some("job-2"));
    }

    /// L1-20 (L9-12 low 1): the clock was once a year ahead, so the stored
    /// times are in the future. The first tick re-anchors them at `now` and
    /// logs it; the schedule then runs every interval again, never early.
    #[test]
    fn a_clock_that_was_once_far_ahead_does_not_stop_the_schedule() {
        let mut connection = db();
        let (mut queue, mut skips) = (FakeQueue::default(), SkipLog::default());
        let nodes = vec!["alpha".to_owned()];
        let up = |_: &str| true;
        put(
            &mut connection,
            None,
            json!({"schedule": {"mode": "every", "everyHours": 6}}),
        );
        let ahead = T0 + 365 * DAY_MS;
        store_state(
            &connection,
            "alpha",
            &ScheduleState {
                armed_unix_ms: Some(ahead - HOUR_MS),
                last_start_unix_ms: Some(ahead),
                last_job: Some("job-old".into()),
                last_retention_unix_ms: Some(ahead),
            },
        )
        .unwrap();
        // The tab would show a year away before the fix.
        let events = tick(&connection, &nodes, &up, &mut queue, &mut skips, T0).unwrap();
        let clocks: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                TickEvent::Clock { field, stored, .. } => {
                    assert!(*stored >= ahead - HOUR_MS);
                    Some(*field)
                }
                _ => None,
            })
            .collect();
        assert_eq!(clocks, vec!["armed", "lastStart", "lastRetention"]);
        assert!(schedules(&events).is_empty(), "nothing runs early");
        assert!(event_line(&events[0]).starts_with("event=backup-schedule-clock node=alpha"));
        let state = load_state(&connection, "alpha").unwrap();
        assert_eq!(
            (state.armed_unix_ms, state.last_start_unix_ms),
            (Some(T0), Some(T0))
        );
        assert_eq!(
            next_run(&every_schedule(6), &state, T0 + 1),
            Some(T0 + 6 * HOUR_MS)
        );
        // A time less than a day ahead (small clock skew) is left alone.
        store_state(
            &connection,
            "alpha",
            &ScheduleState {
                last_start_unix_ms: Some(T0 + HOUR_MS),
                ..state.clone()
            },
        )
        .unwrap();
        let events = tick(&connection, &nodes, &up, &mut queue, &mut skips, T0 + 1).unwrap();
        assert!(!events.iter().any(|e| matches!(e, TickEvent::Clock { .. })));
        // And it runs again on time.
        let mut runs = Vec::new();
        for now in (T0 + 60_000..T0 + 8 * HOUR_MS).step_by(30_000) {
            runs.extend(schedules(
                &tick(&connection, &nodes, &up, &mut queue, &mut skips, now).unwrap(),
            ));
        }
        assert_eq!(runs, vec![("alpha".into(), T0 + 7 * HOUR_MS)]);
    }

    fn every_schedule(hours: u32) -> Schedule {
        Schedule {
            mode: Mode::Every,
            every_hours: hours,
            daily_utc: vec!["04:00".into()],
        }
    }

    #[test]
    fn daily_runs_once_per_slot_and_once_after_downtime() {
        let mut connection = db();
        let (mut queue, mut skips) = (FakeQueue::default(), SkipLog::default());
        let nodes = vec!["alpha".to_owned()];
        let up = |_: &str| true;
        put(
            &mut connection,
            None,
            json!({"schedule": {"mode": "daily", "dailyUtc": ["04:00", "16:30"]}}),
        );
        // Armed at 10:00: the 04:00 slot already passed today and does not run.
        tick(
            &connection,
            &nodes,
            &up,
            &mut queue,
            &mut skips,
            T0 + 10 * HOUR_MS,
        )
        .unwrap();
        let state = load_state(&connection, "alpha").unwrap();
        assert_eq!(
            next_run(
                &effective(&connection, Some("alpha"))
                    .unwrap()
                    .settings
                    .schedule,
                &state,
                T0 + 10 * HOUR_MS
            ),
            Some(T0 + 16 * HOUR_MS + 30 * 60_000)
        );
        let mut runs = Vec::new();
        for now in (T0 + 10 * HOUR_MS..T0 + DAY_MS + 5 * HOUR_MS).step_by(30_000) {
            runs.extend(schedules(
                &tick(&connection, &nodes, &up, &mut queue, &mut skips, now).unwrap(),
            ));
        }
        assert_eq!(
            runs,
            vec![
                ("alpha".into(), T0 + 16 * HOUR_MS + 30 * 60_000),
                ("alpha".into(), T0 + DAY_MS + 4 * HOUR_MS)
            ]
        );
        // The Controller is down for three days: when it is back, the latest
        // missed slot runs once, then the schedule goes on.
        let back = T0 + 4 * DAY_MS + 7 * HOUR_MS;
        let mut skips = SkipLog::default(); // a restarted Controller starts with no memory
        let events = tick(&connection, &nodes, &up, &mut queue, &mut skips, back).unwrap();
        assert_eq!(
            schedules(&events),
            vec![("alpha".into(), T0 + 4 * DAY_MS + 4 * HOUR_MS)]
        );
        for now in (back + 30_000..T0 + 4 * DAY_MS + 16 * HOUR_MS).step_by(30_000) {
            assert!(
                schedules(&tick(&connection, &nodes, &up, &mut queue, &mut skips, now).unwrap())
                    .is_empty()
            );
        }
        // A restart right after a run does not run the slot twice.
        let mut fresh = SkipLog::default();
        assert!(
            schedules(
                &tick(
                    &connection,
                    &nodes,
                    &up,
                    &mut queue,
                    &mut fresh,
                    back + 60_000
                )
                .unwrap()
            )
            .is_empty()
        );
    }

    #[test]
    fn down_or_busy_servers_are_skipped_logged_once_and_retried() {
        let mut connection = db();
        let (mut queue, mut skips) = (FakeQueue::default(), SkipLog::default());
        let nodes = vec!["alpha".to_owned(), "beta".to_owned()];
        put(
            &mut connection,
            None,
            json!({"schedule": {"mode": "every", "everyHours": 1}}),
        );
        // beta keeps the default by its own row: off.
        put(
            &mut connection,
            Some("beta"),
            json!({"schedule": {"mode": "off"}}),
        );
        let down = |_: &str| false;
        tick(&connection, &nodes, &down, &mut queue, &mut skips, T0).unwrap();
        let slot = T0 + HOUR_MS;
        let mut skipped = Vec::new();
        for now in (slot..slot + 10 * 60_000).step_by(30_000) {
            for event in tick(&connection, &nodes, &down, &mut queue, &mut skips, now).unwrap() {
                if let TickEvent::Skipped {
                    node,
                    reason,
                    slot,
                    trigger,
                } = event
                {
                    skipped.push((node, reason, slot, trigger));
                }
            }
        }
        assert_eq!(
            skipped,
            vec![(
                "alpha".to_owned(),
                "node-down".to_owned(),
                slot,
                Trigger::Schedule
            )]
        );
        assert!(queue.calls.is_empty());
        assert_eq!(
            load_state(&connection, "alpha").unwrap().last_start_unix_ms,
            None
        );
        // Up but a capture-all is running: skipped (logged once), retried.
        queue.running.insert("alpha".into());
        let up = |_: &str| true;
        let first = tick(
            &connection,
            &nodes,
            &up,
            &mut queue,
            &mut skips,
            slot + 11 * 60_000,
        )
        .unwrap();
        assert!(
            matches!(&first[..], [TickEvent::Skipped { reason, .. }] if reason == "capture-all-running job=job-r")
        );
        assert!(
            tick(
                &connection,
                &nodes,
                &up,
                &mut queue,
                &mut skips,
                slot + 12 * 60_000
            )
            .unwrap()
            .is_empty()
        );
        // Free again: it runs at the next tick, and the next slot counts from that start.
        queue.running.clear();
        let now = slot + 13 * 60_000;
        assert_eq!(
            schedules(&tick(&connection, &nodes, &up, &mut queue, &mut skips, now).unwrap()),
            vec![("alpha".into(), slot)]
        );
        assert_eq!(
            due_slot(
                &every_schedule(1),
                &load_state(&connection, "alpha").unwrap(),
                now + HOUR_MS - 1
            ),
            None
        );
        assert!(
            load_state(&connection, "beta")
                .unwrap()
                .armed_unix_ms
                .is_none()
        );
        // The queue cannot take it (the job kind is missing): skipped once, nothing recorded.
        let mut broken = FakeQueue {
            broken: true,
            ..FakeQueue::default()
        };
        let later = now + HOUR_MS;
        let events = tick(&connection, &nodes, &up, &mut broken, &mut skips, later).unwrap();
        assert!(
            matches!(&events[..], [TickEvent::Skipped { reason, .. }] if reason == "capture-all-not-built")
        );
        assert_eq!(
            load_state(&connection, "alpha").unwrap().last_start_unix_ms,
            Some(now)
        );
    }

    #[test]
    fn switching_off_disarms_and_on_again_counts_from_then() {
        let mut connection = db();
        let (mut queue, mut skips) = (FakeQueue::default(), SkipLog::default());
        let nodes = vec!["alpha".to_owned()];
        let up = |_: &str| true;
        put(
            &mut connection,
            None,
            json!({"schedule": {"mode": "every", "everyHours": 2}}),
        );
        tick(&connection, &nodes, &up, &mut queue, &mut skips, T0).unwrap();
        put(
            &mut connection,
            None,
            json!({"schedule": {"mode": "off", "everyHours": 2}}),
        );
        let events = tick(
            &connection,
            &nodes,
            &up,
            &mut queue,
            &mut skips,
            T0 + HOUR_MS,
        )
        .unwrap();
        assert!(events.contains(&TickEvent::Disarmed {
            node: "alpha".into()
        }));
        put(
            &mut connection,
            None,
            json!({"schedule": {"mode": "every", "everyHours": 2}}),
        );
        tick(
            &connection,
            &nodes,
            &up,
            &mut queue,
            &mut skips,
            T0 + 5 * HOUR_MS,
        )
        .unwrap();
        // Not at T0 + 2 h (it was off), but 2 h after being switched on again.
        assert!(
            schedules(
                &tick(
                    &connection,
                    &nodes,
                    &up,
                    &mut queue,
                    &mut skips,
                    T0 + 6 * HOUR_MS
                )
                .unwrap()
            )
            .is_empty()
        );
        assert_eq!(
            schedules(
                &tick(
                    &connection,
                    &nodes,
                    &up,
                    &mut queue,
                    &mut skips,
                    T0 + 7 * HOUR_MS
                )
                .unwrap()
            ),
            vec![("alpha".into(), T0 + 7 * HOUR_MS)]
        );
    }

    #[test]
    fn retention_runs_daily_for_every_server() {
        let connection = db();
        let (mut queue, mut skips) = (FakeQueue::default(), SkipLog::default());
        let nodes = vec!["alpha".to_owned(), "beta".to_owned()];
        let up = |node: &str| node == "alpha";
        tick(&connection, &nodes, &up, &mut queue, &mut skips, T0).unwrap();
        assert!(queue.calls.is_empty());
        let mut skipped = 0;
        for now in (T0 + DAY_MS - 60_000..T0 + DAY_MS + 5 * 60_000).step_by(30_000) {
            skipped += tick(&connection, &nodes, &up, &mut queue, &mut skips, now)
                .unwrap()
                .iter()
                .filter(|e| matches!(e, TickEvent::Skipped { node, trigger: Trigger::Retention, .. } if node == "beta"))
                .count();
        }
        assert_eq!(
            queue.calls,
            vec![("alpha".to_owned(), Trigger::Retention, T0 + DAY_MS)]
        );
        assert_eq!(skipped, 1);
    }

    #[test]
    fn a_server_seen_briefly_leaves_no_row() {
        let connection = db();
        let rows = |connection: &Connection| -> i64 {
            connection
                .query_row("SELECT COUNT(*) FROM backup_schedule_state", [], |row| {
                    row.get(0)
                })
                .unwrap()
        };
        let (mut queue, mut skips) = (FakeQueue::default(), SkipLog::default());
        let nodes = vec!["alpha".to_owned()];
        let up = |_: &str| true;
        // Schedule off: nothing to arm, and the retention count is in memory only.
        for now in (T0..T0 + ANCHOR_AFTER_MS).step_by(30_000) {
            assert!(
                tick(&connection, &nodes, &up, &mut queue, &mut skips, now)
                    .unwrap()
                    .is_empty()
            );
        }
        assert_eq!(rows(&connection), 0);
        // Ten minutes after the first sight the count is written, from that sight.
        tick(
            &connection,
            &nodes,
            &up,
            &mut queue,
            &mut skips,
            T0 + ANCHOR_AFTER_MS,
        )
        .unwrap();
        assert_eq!(
            load_state(&connection, "alpha")
                .unwrap()
                .last_retention_unix_ms,
            Some(T0)
        );
        // A restart keeps it, and the pass comes a day after the first sight.
        let mut restarted = SkipLog::default();
        tick(
            &connection,
            &nodes,
            &up,
            &mut queue,
            &mut restarted,
            T0 + DAY_MS,
        )
        .unwrap();
        assert_eq!(
            queue.calls,
            vec![("alpha".to_owned(), Trigger::Retention, T0 + DAY_MS)]
        );
        // Arming a schedule writes the row at once, with the count from the first sight.
        let other = db();
        let mut fresh = SkipLog::default();
        tick(&other, &nodes, &up, &mut queue, &mut fresh, T0).unwrap();
        let mut other = other;
        put(
            &mut other,
            Some("alpha"),
            json!({"schedule": {"mode": "every", "everyHours": 6}}),
        );
        tick(&other, &nodes, &up, &mut queue, &mut fresh, T0 + 60_000).unwrap();
        let state = load_state(&other, "alpha").unwrap();
        assert_eq!(
            (state.armed_unix_ms, state.last_retention_unix_ms),
            (Some(T0 + 60_000), Some(T0))
        );
    }

    #[test]
    fn slot_arithmetic() {
        let times = vec!["04:00".to_owned(), "16:30".to_owned()];
        assert_eq!(
            latest_daily(&times, T0 + 3 * HOUR_MS),
            Some(T0 - DAY_MS + 16 * HOUR_MS + 30 * 60_000)
        );
        assert_eq!(
            latest_daily(&times, T0 + 4 * HOUR_MS),
            Some(T0 + 4 * HOUR_MS)
        );
        assert_eq!(
            next_daily(&times, T0 + 4 * HOUR_MS),
            Some(T0 + 16 * HOUR_MS + 30 * 60_000)
        );
        assert_eq!(
            next_daily(&times, T0 + 17 * HOUR_MS),
            Some(T0 + DAY_MS + 4 * HOUR_MS)
        );
        assert_eq!(daily_minutes("23:59"), Some(23 * 60 + 59));
        assert_eq!(daily_minutes("2359"), None);
        assert_eq!(key(Some("alpha")), "backup:alpha");
        assert!(valid_node("alpha") && !valid_node("../x"));
    }
}
