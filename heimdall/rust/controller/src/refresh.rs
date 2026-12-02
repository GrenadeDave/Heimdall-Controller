//! Block refresh on spawn (L2-12): the owner's settings, the swap rules and their
//! validation, the one-time sweep and the audit trail, as Backup plugin jobs.
//!
//! Why: a block's saved inventory carries its own capacity, and Keen uses the saved
//! value over the current block definition. A prefab, blueprint or archive made
//! before a definition changed spawns with the old capacity. The Backup plugin
//! (`BlockRefresh.cs`, `RefreshPlanner.cs`) hooks `MyCubeGrid.Init` and rewrites
//! each stale capacity before the grid exists, never below what the inventory
//! holds, and applies the owner's swap rules (X becomes Y).
//!
//! The Controller keeps what the owner decides:
//!
//! * `GET/PUT /v1/refresh/settings`: off by default; `mode` is `preview` (log what
//!   would change) or `apply`. `apply` is refused until a revision with preview on
//!   was saved ("preview first"). Saving queues a `configure` job per node.
//! * Swap rules are checked on save against every node's block catalog (the
//!   `catalog` job): same object type, grid size, block size and mount points.
//!   Anything else is refused with a reason per rule.
//! * `POST /v1/refresh/jobs`: `configure`, `status`, `catalog`, `log`,
//!   `sweep-preview` (grids already in the world: changes nothing) and
//!   `sweep-apply` (only from a finished preview of the same node and settings
//!   revision, at most two hours old).
//! * `GET /v1/refresh/audit`: who changed what, newest first.

use crate::backup::BackupConfig;
use crate::backup_jobs::{BackupJobStore, JobError, JobRequest, JobView};
use crate::bridge::{Gate, Principal, Refusal};
use axum::body::Bytes;
use axum::extract::{Path as UrlPath, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use heimdall_authority::NodeId;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

pub const SETTINGS_SCHEMA: &str = "heimdall.refresh.settings/1";
pub const VIEW_SCHEMA: &str = "heimdall.refresh.job/1";
pub const MAX_SWAP_RULES: usize = 200;
pub const MAX_SWEEP_GRIDS: usize = 2000;
pub const PREVIEW_MAX_AGE_MS: u64 = 2 * 60 * 60 * 1000;
const MAX_NODE_OVERRIDES: usize = 64;

/// Every place a grid can enter the world, as the plugin names it.
pub const SOURCES: &[&str] = &[
    "mes",
    "prefab",
    "encounter",
    "cargo-ship",
    "respawn-ship",
    "paste",
    "projector",
    "transfer",
    "restore",
    "fix-ship",
    "npc",
    "other",
    "world-load",
];

pub const MODES: &[&str] = &[
    "configure",
    "status",
    "catalog",
    "log",
    "sweep-preview",
    "sweep-apply",
];

pub const MIGRATION: &str = "
CREATE TABLE IF NOT EXISTS refresh_settings (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    revision INTEGER NOT NULL CHECK (revision >= 1),
    settings TEXT NOT NULL,
    updated_unix_ms INTEGER NOT NULL CHECK (updated_unix_ms >= 0),
    ever_previewed INTEGER NOT NULL DEFAULT 0 CHECK (ever_previewed IN (0, 1))
) STRICT;
CREATE TABLE IF NOT EXISTS refresh_audit (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    unix_ms INTEGER NOT NULL CHECK (unix_ms >= 0),
    actor TEXT NOT NULL CHECK (length(actor) BETWEEN 1 AND 128),
    action TEXT NOT NULL CHECK (length(action) BETWEEN 1 AND 64),
    node TEXT CHECK (node IS NULL OR length(node) BETWEEN 1 AND 64),
    detail TEXT NOT NULL
) STRICT;";

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum RefreshMode {
    /// Log what would change and change nothing.
    #[default]
    Preview,
    Apply,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SwapRule {
    /// `TypeId/SubtypeId`, with or without the `MyObjectBuilder_` prefix.
    pub from: String,
    pub to: String,
    /// Where the rule applies. Absent: every source except restore, transfer,
    /// fix-ship and world-load (those bring a player's own grid back as it was).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sources: Option<Vec<String>>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NodeOverride {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<RefreshMode>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RefreshSettings {
    #[serde(default = "schema")]
    pub schema: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub mode: RefreshMode,
    #[serde(default = "yes")]
    pub refresh_inventories: bool,
    /// Per source on/off. Absent sources keep the plugin default (all on except
    /// `world-load`: grids already in the world are fixed by the sweep).
    #[serde(default)]
    pub sources: BTreeMap<String, bool>,
    #[serde(default)]
    pub swaps: Vec<SwapRule>,
    #[serde(default)]
    pub nodes: BTreeMap<String, NodeOverride>,
}

fn schema() -> String {
    SETTINGS_SCHEMA.into()
}

fn yes() -> bool {
    true
}

impl Default for RefreshSettings {
    fn default() -> Self {
        Self {
            schema: schema(),
            enabled: false,
            mode: RefreshMode::Preview,
            refresh_inventories: true,
            sources: BTreeMap::new(),
            swaps: Vec::new(),
            nodes: BTreeMap::new(),
        }
    }
}

/// `TypeId/SubtypeId`: one slash, both parts present, no control characters.
pub fn is_block_id(id: &str) -> bool {
    if id.is_empty() || id.len() > 200 || id.chars().any(char::is_control) {
        return false;
    }
    let mut parts = id.split('/');
    matches!((parts.next(), parts.next(), parts.next()), (Some(a), Some(b), None) if !a.is_empty() && !b.is_empty())
}

/// The id without the `MyObjectBuilder_` type prefix, so both spellings match.
pub fn normalize_id(id: &str) -> &str {
    id.strip_prefix("MyObjectBuilder_").unwrap_or(id)
}

impl RefreshSettings {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.schema != SETTINGS_SCHEMA {
            return Err("schema");
        }
        if self.sources.keys().any(|s| !SOURCES.contains(&s.as_str())) {
            return Err("sources");
        }
        if self.swaps.len() > MAX_SWAP_RULES {
            return Err("swaps");
        }
        for rule in &self.swaps {
            if !is_block_id(&rule.from) || !is_block_id(&rule.to) {
                return Err("swaps.id");
            }
            if let Some(sources) = &rule.sources
                && (sources.is_empty()
                    || sources.len() > SOURCES.len()
                    || sources.iter().any(|s| !SOURCES.contains(&s.as_str())))
            {
                return Err("swaps.sources");
            }
        }
        if self.nodes.len() > MAX_NODE_OVERRIDES {
            return Err("nodes");
        }
        for node in self.nodes.keys() {
            if NodeId::new(node.as_str()).is_none_or(|id| id.as_str() != node) {
                return Err("nodes.key");
            }
        }
        Ok(())
    }

    /// Whether refresh is on for `node`, and in which mode.
    pub fn effective(&self, node: &str) -> (bool, RefreshMode) {
        let mut enabled = self.enabled;
        let mut mode = self.mode;
        if let Some(o) = self.nodes.get(node) {
            enabled = o.enabled.unwrap_or(enabled);
            mode = o.mode.unwrap_or(mode);
        }
        (enabled, mode)
    }

    /// Does any node (or the cluster default) apply changes?
    pub fn applies_anywhere(&self) -> bool {
        (self.enabled && self.mode == RefreshMode::Apply)
            || self.nodes.values().any(|o| {
                o.enabled.unwrap_or(self.enabled)
                    && o.mode.unwrap_or(self.mode) == RefreshMode::Apply
            })
    }

    /// Is preview on somewhere (the cluster default, or a node)?
    pub fn previews_anywhere(&self) -> bool {
        (self.enabled && self.mode == RefreshMode::Preview)
            || self.nodes.values().any(|o| {
                o.enabled.unwrap_or(self.enabled)
                    && o.mode.unwrap_or(self.mode) == RefreshMode::Preview
            })
    }

    /// The settings a node installs (the plugin's `heimdall.refresh.settings/1`).
    pub fn for_node(&self, node: &str, revision: u64) -> Value {
        let (enabled, mode) = self.effective(node);
        json!({
            "schema": SETTINGS_SCHEMA,
            "enabled": enabled,
            "mode": mode,
            "refreshInventories": self.refresh_inventories,
            "revision": revision,
            "sources": self.sources,
            "swaps": self.swaps,
        })
    }
}

// ----------------------------------------------------------------------------
// Swap validation against a node's block catalog
// ----------------------------------------------------------------------------

/// Null when `from` may become `to`, else why not. Mirrors RefreshPlanner.SwapCheck.
pub fn swap_check(from: Option<&Value>, to: Option<&Value>) -> Option<&'static str> {
    let Some(from) = from else {
        return Some("from-unknown");
    };
    let Some(to) = to else {
        return Some("to-unknown");
    };
    let id = |b: &Value| normalize_id(b["id"].as_str().unwrap_or_default()).to_owned();
    let type_of = |b: &Value| {
        let full = b["id"].as_str().unwrap_or_default();
        normalize_id(full.split('/').next().unwrap_or_default()).to_owned()
    };
    if id(from) == id(to) {
        return Some("same-block");
    }
    if type_of(from) != type_of(to) {
        return Some("type-differs");
    }
    if from["gridSize"] != to["gridSize"] {
        return Some("grid-size-differs");
    }
    if from["size"] != to["size"] || !from["size"].is_array() {
        return Some("block-size-differs");
    }
    if from["mounts"] != to["mounts"] || !from["mounts"].is_string() {
        return Some("mount-points-differ");
    }
    if to["public"] == false {
        return Some("to-not-public");
    }
    None
}

/// Every rule against one catalog: verdicts in rule order, refusing incompatible,
/// chained (a target that is another rule's source) and duplicate rules.
pub fn check_swaps(rules: &[SwapRule], blocks: &[Value]) -> Vec<Value> {
    let index: BTreeMap<String, &Value> = blocks
        .iter()
        .filter_map(|b| Some((normalize_id(b["id"].as_str()?).to_owned(), b)))
        .collect();
    let froms: BTreeSet<&str> = rules.iter().map(|r| normalize_id(&r.from)).collect();
    let mut seen = BTreeSet::new();
    rules
        .iter()
        .map(|rule| {
            let mut why = swap_check(
                index.get(normalize_id(&rule.from)).copied(),
                index.get(normalize_id(&rule.to)).copied(),
            );
            if why.is_none() && froms.contains(normalize_id(&rule.to)) {
                why = Some("chained");
            }
            if why.is_none() && !seen.insert(normalize_id(&rule.from)) {
                why = Some("duplicate-from");
            }
            json!({"from": rule.from, "to": rule.to, "accepted": why.is_none(), "reason": why})
        })
        .collect()
}

/// The newest finished catalog per node: `node -> (job id, blocks)`.
pub fn latest_catalogs(
    store: &BackupJobStore,
) -> Result<BTreeMap<String, (String, Vec<Value>)>, RefreshError> {
    let mut catalogs = BTreeMap::new();
    for job in store.list(None, Some("succeeded"), 500)? {
        if job.kind != "refresh"
            || job.request["mode"] != "catalog"
            || catalogs.contains_key(&job.node)
        {
            continue;
        }
        if let Some(blocks) =
            op_field(&job, "refresh-catalog", "catalog").and_then(|c| c["blocks"].as_array())
        {
            catalogs.insert(job.node.clone(), (job.job_id.clone(), blocks.clone()));
        }
    }
    Ok(catalogs)
}

/// Swaps checked against every node's newest catalog. `Err` lists the refusals.
pub fn validate_swaps(store: &BackupJobStore, rules: &[SwapRule]) -> Result<Value, RefreshError> {
    let catalogs = latest_catalogs(store)?;
    if rules.is_empty() {
        return Ok(json!({"nodes": {}}));
    }
    if catalogs.is_empty() {
        return Err(RefreshError::CatalogMissing);
    }
    let mut nodes = serde_json::Map::new();
    let mut refused = false;
    for (node, (job, blocks)) in &catalogs {
        let verdicts = check_swaps(rules, blocks);
        refused |= verdicts.iter().any(|v| v["accepted"] == false);
        nodes.insert(
            node.clone(),
            json!({"catalogJobId": job, "rules": verdicts}),
        );
    }
    let report = json!({"nodes": nodes});
    if refused {
        return Err(RefreshError::SwapsRefused(report));
    }
    Ok(report)
}

// ----------------------------------------------------------------------------
// Store: settings, audit
// ----------------------------------------------------------------------------

#[derive(Debug)]
pub enum RefreshError {
    Jobs(JobError),
    Sqlite(rusqlite::Error),
    SettingsInvalid(&'static str),
    RevisionConflict { current: u64 },
    PreviewFirst,
    CatalogMissing,
    SwapsRefused(Value),
    Disabled,
    PreviewNotFound,
    PreviewUnusable(&'static str),
    PreviewStale,
    SettingsChanged,
    NothingToFix,
    GridNotInPreview(String),
    ApplyActive(String),
    Invalid(&'static str),
}

impl From<rusqlite::Error> for RefreshError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

impl From<JobError> for RefreshError {
    fn from(error: JobError) -> Self {
        Self::Jobs(error)
    }
}

impl RefreshError {
    pub fn status_code(&self) -> (u16, &'static str) {
        match self {
            Self::Jobs(error) => error.status_code(),
            Self::Sqlite(_) => (500, "refresh-store"),
            Self::SettingsInvalid(_) => (400, "refresh-settings-invalid"),
            Self::RevisionConflict { .. } => (409, "refresh-settings-revision"),
            Self::PreviewFirst => (409, "refresh-preview-first"),
            Self::CatalogMissing => (409, "refresh-catalog-missing"),
            Self::SwapsRefused(_) => (400, "refresh-swaps-refused"),
            Self::Disabled => (409, "refresh-disabled"),
            Self::PreviewNotFound => (404, "refresh-preview-not-found"),
            Self::PreviewUnusable(_) => (409, "refresh-preview-unusable"),
            Self::PreviewStale => (409, "refresh-preview-stale"),
            Self::SettingsChanged => (409, "refresh-settings-changed"),
            Self::NothingToFix => (409, "refresh-nothing-to-fix"),
            Self::GridNotInPreview(_) => (400, "refresh-grid-not-in-preview"),
            Self::ApplyActive(_) => (409, "refresh-apply-active"),
            Self::Invalid(_) => (400, "refresh-request-invalid"),
        }
    }

    pub fn body(&self) -> Value {
        let (_, code) = self.status_code();
        let mut body = json!({"error": code});
        match self {
            Self::SettingsInvalid(field) | Self::Invalid(field) => body["field"] = json!(field),
            Self::Jobs(JobError::Invalid(field)) => body["field"] = json!(field),
            Self::RevisionConflict { current } => body["revision"] = json!(current),
            Self::SwapsRefused(report) => body["swaps"] = report.clone(),
            Self::PreviewUnusable(why) => body["detail"] = json!(why),
            Self::GridNotInPreview(id) => body["grid"] = json!(id),
            Self::ApplyActive(job) => body["jobId"] = json!(job),
            _ => {}
        }
        body
    }
}

pub struct StoredSettings {
    pub settings: RefreshSettings,
    /// 0: never saved (the defaults).
    pub revision: u64,
    pub updated_unix_ms: Option<u64>,
    /// A revision with preview on was saved at some point.
    pub ever_previewed: bool,
}

pub fn load_settings(connection: &Connection) -> Result<StoredSettings, RefreshError> {
    connection.execute_batch(MIGRATION)?;
    let row: Option<(i64, String, i64, i64)> = connection
        .query_row(
            "SELECT revision, settings, updated_unix_ms, ever_previewed FROM refresh_settings WHERE singleton = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    Ok(match row {
        None => StoredSettings {
            settings: RefreshSettings::default(),
            revision: 0,
            updated_unix_ms: None,
            ever_previewed: false,
        },
        Some((revision, text, updated, previewed)) => StoredSettings {
            settings: serde_json::from_str(&text)
                .map_err(|_| RefreshError::SettingsInvalid("stored"))?,
            revision: revision as u64,
            updated_unix_ms: Some(updated as u64),
            ever_previewed: previewed == 1,
        },
    })
}

/// Replace the settings if `expected` is still the current revision. Apply mode is
/// refused until some saved revision had preview on. Swap rules must pass
/// `validate_swaps` first (the route does that).
pub fn save_settings(
    connection: &mut Connection,
    expected: u64,
    settings: &RefreshSettings,
    actor: &str,
    now: u64,
) -> Result<u64, RefreshError> {
    save_settings_if_changed(connection, expected, settings, actor, now)
        .map(|(revision, _)| revision)
}

/// Save the settings, or do nothing when they equal the stored ones: then the
/// revision stays, no audit row is written and the answer is `(current, true)`.
/// A repeated save of the same body (a double click, a retry after a lost reply,
/// even with the older revision) is unchanged rather than a conflict or a new
/// revision (L3-13 saw 3 identical revisions from one save).
pub fn save_settings_if_changed(
    connection: &mut Connection,
    expected: u64,
    settings: &RefreshSettings,
    actor: &str,
    now: u64,
) -> Result<(u64, bool), RefreshError> {
    settings.validate().map_err(RefreshError::SettingsInvalid)?;
    connection.execute_batch(MIGRATION)?;
    let text =
        serde_json::to_string(settings).map_err(|_| RefreshError::SettingsInvalid("settings"))?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let current: Option<(i64, i64, String)> = transaction
        .query_row(
            "SELECT revision, ever_previewed, settings FROM refresh_settings WHERE singleton = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let stored = current
        .as_ref()
        .and_then(|(_, _, text)| serde_json::from_str::<RefreshSettings>(text).ok());
    let (current, previewed) = current.map_or((0, false), |(r, p, _)| (r as u64, p == 1));
    if current > 0 && stored.as_ref() == Some(settings) {
        // Nothing to change: no new revision, no audit row.
        return Ok((current, true));
    }
    if current != expected {
        return Err(RefreshError::RevisionConflict { current });
    }
    let previewed = previewed || settings.previews_anywhere();
    if settings.applies_anywhere() && !previewed {
        return Err(RefreshError::PreviewFirst);
    }
    let next = current + 1;
    transaction.execute(
        "INSERT INTO refresh_settings (singleton, revision, settings, updated_unix_ms, ever_previewed) VALUES (1, ?1, ?2, ?3, ?4)
         ON CONFLICT (singleton) DO UPDATE SET revision = excluded.revision, settings = excluded.settings,
             updated_unix_ms = excluded.updated_unix_ms, ever_previewed = excluded.ever_previewed",
        params![next as i64, text, now as i64, previewed as i64],
    )?;
    audit_in(
        &transaction,
        now,
        actor,
        "settings-saved",
        None,
        &json!({"revision": next, "enabled": settings.enabled, "mode": settings.mode,
                "swaps": settings.swaps.len(), "nodes": settings.nodes.keys().collect::<Vec<_>>()}),
    )?;
    transaction.commit()?;
    Ok((next, false))
}

fn audit_in(
    connection: &Connection,
    now: u64,
    actor: &str,
    action: &str,
    node: Option<&str>,
    detail: &Value,
) -> rusqlite::Result<()> {
    connection.execute(
        "INSERT INTO refresh_audit (unix_ms, actor, action, node, detail) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![now as i64, actor, action, node, detail.to_string()],
    )?;
    Ok(())
}

pub fn audit(
    connection: &Connection,
    now: u64,
    actor: &str,
    action: &str,
    node: Option<&str>,
    detail: &Value,
) -> Result<(), RefreshError> {
    connection.execute_batch(MIGRATION)?;
    Ok(audit_in(connection, now, actor, action, node, detail)?)
}

pub fn audit_page(connection: &Connection, limit: usize) -> Result<Vec<Value>, RefreshError> {
    connection.execute_batch(MIGRATION)?;
    let mut statement = connection.prepare(
        "SELECT id, unix_ms, actor, action, node, detail FROM refresh_audit ORDER BY id DESC LIMIT ?1",
    )?;
    let rows = statement
        .query_map([limit as i64], |row| {
            let detail: String = row.get(5)?;
            Ok(json!({
                "id": row.get::<_, i64>(0)?, "unixMs": row.get::<_, i64>(1)?, "actor": row.get::<_, String>(2)?,
                "action": row.get::<_, String>(3)?, "node": row.get::<_, Option<String>>(4)?,
                "detail": serde_json::from_str::<Value>(&detail).unwrap_or(Value::Null),
            }))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

// ----------------------------------------------------------------------------
// Jobs
// ----------------------------------------------------------------------------

/// A field of the op `op` in a finished job's result.
pub fn op_field<'a>(job: &'a JobView, op: &str, field: &str) -> Option<&'a Value> {
    job.result.as_ref()?["ops"]
        .as_array()?
        .iter()
        .find(|o| o["op"] == op)
        .map(|o| &o[field])
        .filter(|v| !v.is_null())
}

/// The grids a sweep preview found something on.
pub fn preview_grids(job: &JobView) -> Vec<String> {
    op_field(job, "refresh-sweep", "sweep")
        .and_then(|sweep| sweep["grids"].as_array())
        .into_iter()
        .flatten()
        .filter(|row| row["inventoriesFixed"].as_u64().unwrap_or(0) > 0)
        .filter_map(|row| row["grid"].as_str().map(str::to_owned))
        .filter(|id| is_entity_id(id))
        .collect()
}

pub fn is_entity_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 20 && id.bytes().all(|b| b.is_ascii_digit())
}

/// What the operator sees for a refresh job.
pub fn job_view(job: &JobView) -> Value {
    let mut view = json!({"schema": VIEW_SCHEMA, "job": job});
    for (op, field, key) in [
        ("refresh-sweep", "sweep", "sweep"),
        ("refresh-configure", "swaps", "swaps"),
        ("refresh-configure", "refused", "refused"),
        ("refresh-configure", "status", "status"),
        ("refresh-status", "status", "status"),
        ("refresh-status", "recent", "recent"),
        ("refresh-log", "fixes", "fixes"),
        ("refresh-log", "status", "status"),
    ] {
        if let Some(value) = op_field(job, op, field) {
            view[key] = value.clone();
        }
    }
    if let Some(catalog) = op_field(job, "refresh-catalog", "catalog") {
        view["catalogBlocks"] = json!(catalog["blocks"].as_array().map_or(0, Vec::len));
    }
    view
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateRefreshJob {
    pub node: String,
    pub mode: String,
    #[serde(default)]
    pub preview_job_id: Option<String>,
    #[serde(default)]
    pub grids: Option<Vec<String>>,
}

/// Queue a refresh job, checking everything the Controller can check.
pub fn create_job(
    store: &mut BackupJobStore,
    connection: &Connection,
    request: &CreateRefreshJob,
    requested_by: &str,
    idempotency_key: Option<&str>,
    now: u64,
) -> Result<(JobView, bool), RefreshError> {
    let stored = load_settings(connection)?;
    let (enabled, _) = stored.settings.effective(&request.node);
    if !MODES.contains(&request.mode.as_str()) {
        return Err(RefreshError::Invalid("mode"));
    }
    if request.mode != "sweep-apply"
        && (request.preview_job_id.is_some() || request.grids.is_some())
    {
        return Err(RefreshError::Invalid("grids"));
    }
    let mut job = JobRequest::Refresh {
        node: request.node.clone(),
        mode: request.mode.clone(),
        settings: None,
        settings_revision: stored.revision,
        preview_job_id: None,
        grids: Vec::new(),
    };
    match request.mode.as_str() {
        "configure" => {
            if let JobRequest::Refresh { settings, .. } = &mut job {
                *settings = Some(stored.settings.for_node(&request.node, stored.revision));
            }
        }
        "sweep-apply" => {
            if !enabled {
                return Err(RefreshError::Disabled);
            }
            let preview_id = request
                .preview_job_id
                .as_deref()
                .ok_or(RefreshError::Invalid("previewJobId"))?;
            let preview = match store.get(preview_id) {
                Ok(view) => view,
                Err(JobError::NotFound) => return Err(RefreshError::PreviewNotFound),
                Err(error) => return Err(error.into()),
            };
            let stored_request: Option<JobRequest> =
                serde_json::from_value(preview.request.clone()).ok();
            let Some(JobRequest::Refresh {
                node,
                mode,
                settings_revision,
                ..
            }) = stored_request
            else {
                return Err(RefreshError::PreviewUnusable("not-a-refresh-job"));
            };
            if mode != "sweep-preview" {
                return Err(RefreshError::PreviewUnusable("not-a-sweep-preview"));
            }
            if node != request.node {
                return Err(RefreshError::PreviewUnusable("other-node"));
            }
            if preview.state != "succeeded" {
                return Err(RefreshError::PreviewUnusable("not-finished"));
            }
            if preview
                .finished_unix_ms
                .is_none_or(|done| now.saturating_sub(done) > PREVIEW_MAX_AGE_MS)
            {
                return Err(RefreshError::PreviewStale);
            }
            if settings_revision != stored.revision {
                return Err(RefreshError::SettingsChanged);
            }
            for state in ["queued", "claimed"] {
                if let Some(active) = store
                    .list(Some(&request.node), Some(state), 500)?
                    .into_iter()
                    .find(|j| j.kind == "refresh" && j.request["mode"] == "sweep-apply")
                {
                    return Err(RefreshError::ApplyActive(active.job_id));
                }
            }
            let allowed: BTreeSet<String> = preview_grids(&preview).into_iter().collect();
            let chosen: Vec<String> = match &request.grids {
                None => allowed.into_iter().collect(),
                Some(ids) => {
                    let mut seen = BTreeSet::new();
                    for id in ids {
                        if !allowed.contains(id) {
                            return Err(RefreshError::GridNotInPreview(id.clone()));
                        }
                        seen.insert(id.clone());
                    }
                    seen.into_iter().collect()
                }
            };
            if chosen.is_empty() {
                return Err(RefreshError::NothingToFix);
            }
            if chosen.len() > MAX_SWEEP_GRIDS {
                return Err(RefreshError::Invalid("grids"));
            }
            if let JobRequest::Refresh {
                preview_job_id,
                grids,
                ..
            } = &mut job
            {
                *preview_job_id = Some(preview_id.to_owned());
                *grids = chosen;
            }
        }
        _ => {}
    }
    let (view, replayed) = store.create(&job, requested_by, idempotency_key, now)?;
    if !replayed {
        audit(
            connection,
            now,
            requested_by,
            &format!("{}-queued", request.mode),
            Some(&request.node),
            &json!({"jobId": view.job_id, "settingsRevision": stored.revision,
                    "grids": view.request["grids"].as_array().map_or(0, Vec::len)}),
        )?;
    }
    Ok((view, replayed))
}

/// After a save: one `configure` job per node (idempotent per revision).
pub fn configure_all(
    store: &mut BackupJobStore,
    connection: &Connection,
    nodes: &[String],
    actor: &str,
    now: u64,
) -> Result<Vec<String>, RefreshError> {
    let revision = load_settings(connection)?.revision;
    let mut jobs = Vec::new();
    for node in nodes {
        let request = CreateRefreshJob {
            node: node.clone(),
            mode: "configure".into(),
            preview_job_id: None,
            grids: None,
        };
        let key = format!("refresh-configure-{node}-r{revision}");
        let (view, _) = create_job(store, connection, &request, actor, Some(&key), now)?;
        jobs.push(view.job_id);
    }
    Ok(jobs)
}

// ----------------------------------------------------------------------------
// Routes (operator-authenticated)
// ----------------------------------------------------------------------------

#[derive(Clone)]
struct RefreshState {
    jobs: Option<PathBuf>,
    gate: Arc<Gate>,
    nodes: Vec<String>,
}

fn no_store(status: StatusCode, body: Value) -> Response {
    (status, [(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

fn operator(state: &RefreshState, headers: &HeaderMap) -> Result<(), Box<Response>> {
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

fn failure(error: RefreshError) -> Response {
    let (status, _) = error.status_code();
    no_store(
        StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        error.body(),
    )
}

fn open(path: &Path) -> Result<(BackupJobStore, Connection), RefreshError> {
    let store = BackupJobStore::open(path)?;
    let connection = Connection::open(path)?;
    connection.busy_timeout(Duration::from_secs(2))?;
    connection.pragma_update(None, "trusted_schema", false)?;
    connection.execute_batch(MIGRATION)?;
    Ok((store, connection))
}

async fn blocking<T: Send + 'static>(
    state: &RefreshState,
    work: impl FnOnce(&mut BackupJobStore, &mut Connection) -> Result<T, RefreshError> + Send + 'static,
) -> Result<T, Box<Response>> {
    let Some(path) = state.jobs.clone() else {
        return Err(Box::new(no_store(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"error": "backup-jobs-unconfigured"}),
        )));
    };
    match tokio::task::spawn_blocking(move || {
        let (mut store, mut connection) = open(&path)?;
        work(&mut store, &mut connection)
    })
    .await
    {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(error)) => Err(Box::new(failure(error))),
        Err(_) => Err(Box::new(no_store(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"error": "refresh-store"}),
        ))),
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn node_param(node: Option<&str>) -> Result<(), Box<Response>> {
    if node.is_some_and(|node| NodeId::new(node).is_none_or(|id| id.as_str() != node)) {
        return Err(Box::new(no_store(
            StatusCode::BAD_REQUEST,
            json!({"error": "refresh-request-invalid", "field": "node"}),
        )));
    }
    Ok(())
}

async fn get_settings(State(state): State<RefreshState>, headers: HeaderMap) -> Response {
    if let Err(response) = operator(&state, &headers) {
        return *response;
    }
    match blocking(&state, |_, connection| load_settings(connection)).await {
        Ok(stored) => no_store(
            StatusCode::OK,
            json!({
                "settings": stored.settings, "revision": stored.revision, "updatedUnixMs": stored.updated_unix_ms,
                "everPreviewed": stored.ever_previewed,
                "defaults": RefreshSettings::default(),
                "sources": SOURCES,
                "limits": {
                    "maxSwapRules": MAX_SWAP_RULES, "maxSweepGrids": MAX_SWEEP_GRIDS,
                    "previewMaxAgeMinutes": PREVIEW_MAX_AGE_MS / 60_000,
                    "swapsSkipByDefault": ["restore", "transfer", "fix-ship", "world-load"],
                },
            }),
        ),
        Err(response) => *response,
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PutSettings {
    revision: u64,
    settings: RefreshSettings,
}

async fn put_settings(
    State(state): State<RefreshState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(response) = operator(&state, &headers) {
        return *response;
    }
    let Ok(put) = serde_json::from_slice::<PutSettings>(&body) else {
        return no_store(
            StatusCode::BAD_REQUEST,
            json!({"error": "refresh-settings-invalid", "field": "body"}),
        );
    };
    let nodes = state.nodes.clone();
    match blocking(&state, move |store, connection| {
        put.settings
            .validate()
            .map_err(RefreshError::SettingsInvalid)?;
        let swaps = validate_swaps(store, &put.settings.swaps)?;
        let now = now_ms();
        let (revision, unchanged) =
            save_settings_if_changed(connection, put.revision, &put.settings, "operator", now)?;
        // Unchanged: a no-op, so no configure jobs either (the nodes already have it).
        let jobs = if unchanged {
            Vec::new()
        } else {
            configure_all(store, connection, &nodes, "operator", now)?
        };
        Ok((revision, unchanged, jobs, swaps))
    })
    .await
    {
        Ok((revision, unchanged, jobs, swaps)) => no_store(
            StatusCode::OK,
            json!({"revision": revision, "unchanged": unchanged, "configureJobs": jobs, "swaps": swaps}),
        ),
        Err(response) => *response,
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ValidateSwaps {
    swaps: Vec<SwapRule>,
}

/// Check swap rules without saving (the desktop app's inline validation).
async fn validate_route(
    State(state): State<RefreshState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(response) = operator(&state, &headers) {
        return *response;
    }
    let Ok(request) = serde_json::from_slice::<ValidateSwaps>(&body) else {
        return no_store(
            StatusCode::BAD_REQUEST,
            json!({"error": "refresh-request-invalid", "field": "body"}),
        );
    };
    let probe = RefreshSettings {
        swaps: request.swaps,
        ..RefreshSettings::default()
    };
    if let Err(field) = probe.validate() {
        return no_store(
            StatusCode::BAD_REQUEST,
            json!({"error": "refresh-settings-invalid", "field": field}),
        );
    }
    match blocking(&state, move |store, _| {
        Ok(match validate_swaps(store, &probe.swaps) {
            Ok(report) => json!({"accepted": true, "report": report}),
            Err(RefreshError::SwapsRefused(report)) => json!({"accepted": false, "report": report}),
            Err(error) => return Err(error),
        })
    })
    .await
    {
        Ok(view) => no_store(StatusCode::OK, view),
        Err(response) => *response,
    }
}

async fn create_route(
    State(state): State<RefreshState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(response) = operator(&state, &headers) {
        return *response;
    }
    let Ok(request) = serde_json::from_slice::<CreateRefreshJob>(&body) else {
        return no_store(
            StatusCode::BAD_REQUEST,
            json!({"error": "refresh-request-invalid", "field": "body"}),
        );
    };
    let key = headers
        .get("idempotency-key")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    match blocking(&state, move |store, connection| {
        create_job(
            store,
            connection,
            &request,
            "operator",
            key.as_deref(),
            now_ms(),
        )
    })
    .await
    {
        Ok((job, replayed)) => no_store(
            if replayed {
                StatusCode::OK
            } else {
                StatusCode::CREATED
            },
            json!({"job": job, "replayed": replayed}),
        ),
        Err(response) => *response,
    }
}

#[derive(Debug, Default, Deserialize)]
struct ListQuery {
    node: Option<String>,
    limit: Option<usize>,
}

async fn list_route(
    State(state): State<RefreshState>,
    headers: HeaderMap,
    Query(query): Query<ListQuery>,
) -> Response {
    if let Err(response) = operator(&state, &headers) {
        return *response;
    }
    if let Err(response) = node_param(query.node.as_deref()) {
        return *response;
    }
    let limit = query.limit.unwrap_or(50).clamp(1, 200);
    match blocking(&state, move |store, _| {
        Ok(store
            .list(query.node.as_deref(), None, 500)?
            .into_iter()
            .filter(|job| job.kind == "refresh")
            .take(limit)
            .map(|mut job| {
                let counts = op_field(&job, "refresh-sweep", "sweep").map(|s| s["counts"].clone());
                job.result = None;
                json!({"job": job, "counts": counts})
            })
            .collect::<Vec<_>>())
    })
    .await
    {
        Ok(jobs) => no_store(StatusCode::OK, json!({"jobs": jobs})),
        Err(response) => *response,
    }
}

async fn get_route(
    State(state): State<RefreshState>,
    headers: HeaderMap,
    UrlPath(id): UrlPath<String>,
) -> Response {
    if let Err(response) = operator(&state, &headers) {
        return *response;
    }
    match blocking(&state, move |store, _| {
        let job = store.get(&id)?;
        if job.kind != "refresh" {
            return Err(RefreshError::Jobs(JobError::NotFound));
        }
        Ok(job_view(&job))
    })
    .await
    {
        Ok(view) => no_store(StatusCode::OK, view),
        Err(response) => *response,
    }
}

#[derive(Debug, Default, Deserialize)]
struct CatalogQuery {
    node: Option<String>,
}

async fn catalog_route(
    State(state): State<RefreshState>,
    headers: HeaderMap,
    Query(query): Query<CatalogQuery>,
) -> Response {
    if let Err(response) = operator(&state, &headers) {
        return *response;
    }
    if let Err(response) = node_param(query.node.as_deref()) {
        return *response;
    }
    match blocking(&state, move |store, _| {
        let catalogs = latest_catalogs(store)?;
        let pick = match &query.node {
            Some(node) => catalogs.get(node).map(|c| (node.clone(), c.clone())),
            None => catalogs.into_iter().next(),
        };
        Ok(match pick {
            Some((node, (job, blocks))) => {
                json!({"node": node, "catalogJobId": job, "count": blocks.len(), "blocks": blocks})
            }
            None => json!({"node": query.node, "catalogJobId": null, "count": 0, "blocks": []}),
        })
    })
    .await
    {
        Ok(view) => no_store(StatusCode::OK, view),
        Err(response) => *response,
    }
}

#[derive(Debug, Default, Deserialize)]
struct AuditQuery {
    limit: Option<usize>,
}

async fn audit_route(
    State(state): State<RefreshState>,
    headers: HeaderMap,
    Query(query): Query<AuditQuery>,
) -> Response {
    if let Err(response) = operator(&state, &headers) {
        return *response;
    }
    let limit = query.limit.unwrap_or(100).clamp(1, 500);
    match blocking(&state, move |_, connection| audit_page(connection, limit)).await {
        Ok(rows) => no_store(StatusCode::OK, json!({"audit": rows})),
        Err(response) => *response,
    }
}

/// The refresh routes. `config` gives the job store and the nodes a settings save
/// configures.
pub fn routes(config: &BackupConfig, gate: Arc<Gate>) -> Router {
    let state = RefreshState {
        jobs: config.jobs.clone(),
        gate,
        nodes: config.vaults().into_iter().map(|(node, _)| node).collect(),
    };
    Router::new()
        .route("/v1/refresh/settings", get(get_settings).put(put_settings))
        .route("/v1/refresh/swaps/validate", post(validate_route))
        .route("/v1/refresh/jobs", post(create_route).get(list_route))
        .route("/v1/refresh/jobs/{id}", get(get_route))
        .route("/v1/refresh/catalog", get(catalog_route))
        .route("/v1/refresh/audit", get(audit_route))
        .with_state(state)
}
