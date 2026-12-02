//! L4-27: view and sync distance per server or for the whole cluster.
//!
//! * `GET/PUT /v1/world/distance[?node=<node>]` (operator only, `no-store`):
//!   one cluster row (`distance`) and one optional row per server
//!   (`distance:<node>`), in the same pattern as the backup settings (L1-18):
//!   each row has its own revision, a `PUT` sends the revision it read
//!   (`409 revision-conflict` otherwise), a body equal to the stored one
//!   answers `unchanged: true` without a new revision, `"settings": null`
//!   clears the row, and every change is audited.
//! * `GET /v1/world/distance/audit`: the newest audit rows.
//! * `POST /v1/world/distance/applied?node=<node>`: the host reports what it
//!   wrote into a server's files at that server's start; `GET ?node=` shows
//!   it as `applied`.
//!
//! The effective value is the server's own row, then the cluster row. With
//! neither, `source` is `server-cfg`: Heimdall writes nothing and each server
//! keeps the values in its own files. The host applies a value when the
//! server next starts (`takesEffect: next-restart`): it writes both numbers
//! into the server's cfg `<SessionSettings>` and the world's own settings
//! (`Sandbox_config.sbc`, `Sandbox.sbc`), because Keen loads a world with the
//! world's settings, not the cfg's.
//!
//! Bounds are refusals; a high value or a sync distance beyond the view
//! distance is a warning only.

use crate::bridge::{Gate, Principal, Refusal};
use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use heimdall_authority::NodeId;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

pub const SCHEMA: &str = "heimdall.distance-settings.v1";
pub const CLUSTER_KEY: &str = "distance";
const AUDIT_PAGE: usize = 200;

/// Metres. Keen's own world-settings screen offers sync distance from 1 to
/// 20 km; view distance is the client render limit.
pub const VIEW_MIN: u32 = 1_000;
pub const VIEW_MAX: u32 = 50_000;
pub const VIEW_WARN_ABOVE: u32 = 20_000;
pub const SYNC_MIN: u32 = 1_000;
pub const SYNC_MAX: u32 = 20_000;
pub const SYNC_WARN_ABOVE: u32 = 10_000;

pub const MIGRATION: &str = "
CREATE TABLE IF NOT EXISTS distance_settings (
    key TEXT PRIMARY KEY CHECK (key = 'distance' OR (key LIKE 'distance:%' AND length(key) BETWEEN 10 AND 73)),
    revision INTEGER NOT NULL CHECK (revision >= 1),
    settings TEXT,
    updated_unix_ms INTEGER NOT NULL CHECK (updated_unix_ms >= 0)
) STRICT;
CREATE TABLE IF NOT EXISTS distance_settings_audit (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    unix_ms INTEGER NOT NULL CHECK (unix_ms >= 0),
    actor TEXT NOT NULL CHECK (length(actor) BETWEEN 1 AND 128),
    action TEXT NOT NULL CHECK (action IN ('saved', 'cleared')),
    node TEXT CHECK (node IS NULL OR length(node) BETWEEN 1 AND 64),
    revision INTEGER NOT NULL CHECK (revision >= 1),
    detail TEXT NOT NULL
) STRICT;
CREATE TABLE IF NOT EXISTS distance_applied (
    node TEXT PRIMARY KEY CHECK (length(node) BETWEEN 1 AND 64),
    report TEXT NOT NULL,
    unix_ms INTEGER NOT NULL CHECK (unix_ms >= 0)
) STRICT;";

/// Whole metres.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Distances {
    pub view_distance: u32,
    pub sync_distance: u32,
}

pub fn field_message(field: &str) -> String {
    match field {
        "settings.viewDistance" => format!(
            "View distance must be a whole number of metres from {VIEW_MIN} to {VIEW_MAX}."
        ),
        "settings.syncDistance" => format!(
            "Sync distance must be a whole number of metres from {SYNC_MIN} to {SYNC_MAX}."
        ),
        "settings" => "The settings must be {\"viewDistance\": metres, \"syncDistance\": metres}, or null to clear them.".into(),
        "revision" => "The revision must be the whole number the settings were read with.".into(),
        "node" => "The node must be a server's node ID (letters, digits, - and _).".into(),
        "body" => "The body must be {\"revision\": n, \"settings\": {...} or null}.".into(),
        "report" => "The report must be {\"outcome\": text, \"viewDistance\": metres or null, \"syncDistance\": metres or null, \"source\": text, \"files\": [text], \"detail\": text}.".into(),
        other => format!("{other} is not a distance setting."),
    }
}

/// Parse and bound-check one value object.
pub fn parse_settings(value: &Value) -> Result<Distances, String> {
    let Value::Object(object) = value else {
        return Err("settings".into());
    };
    if let Some(other) = object
        .keys()
        .find(|key| !matches!(key.as_str(), "viewDistance" | "syncDistance"))
    {
        return Err(format!("settings.{other}"));
    }
    let metres = |name: &str, min: u32, max: u32| -> Result<u32, String> {
        object
            .get(name)
            .and_then(Value::as_u64)
            .filter(|value| (min as u64..=max as u64).contains(value))
            .map(|value| value as u32)
            .ok_or_else(|| format!("settings.{name}"))
    };
    Ok(Distances {
        view_distance: metres("viewDistance", VIEW_MIN, VIEW_MAX)?,
        sync_distance: metres("syncDistance", SYNC_MIN, SYNC_MAX)?,
    })
}

/// One warning: a fixed `code` (`above-warn`, `sync-above-view`), the field
/// the app shows it under, and the owner's sentence.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Warning {
    pub code: &'static str,
    pub field: &'static str,
    pub message: String,
}

/// Owner-readable warnings for an accepted value.
pub fn warnings(value: &Distances) -> Vec<Warning> {
    let mut found = Vec::new();
    if value.view_distance > VIEW_WARN_ABOVE {
        found.push(Warning {
            code: "above-warn",
            field: "settings.viewDistance",
            message: format!(
                "View distance above {} m makes players' games draw much more and can lower their frame rate.",
                thousands(VIEW_WARN_ABOVE)
            ),
        });
    }
    if value.sync_distance > SYNC_WARN_ABOVE {
        found.push(Warning {
            code: "above-warn",
            field: "settings.syncDistance",
            message: format!(
                "Sync distance above {} m raises server CPU and bandwidth for every player: the server simulates and sends everything that far from each player.",
                thousands(SYNC_WARN_ABOVE)
            ),
        });
    }
    if value.sync_distance > value.view_distance {
        found.push(Warning {
            code: "sync-above-view",
            field: "settings.syncDistance",
            message: "Sync distance is larger than view distance: the server sends grids players can't see yet."
                .into(),
        });
    }
    found
}

fn thousands(value: u32) -> String {
    let text = value.to_string();
    let mut out = String::new();
    for (index, digit) in text.chars().enumerate() {
        if index > 0 && (text.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Source {
    Node,
    Cluster,
    ServerCfg,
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
    Conflict {
        current: u64,
    },
    /// `?node=` names a server the Controller has never seen.
    UnknownNode,
}

impl From<rusqlite::Error> for SettingsError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Store(error.to_string())
    }
}

/// A server the Controller knows: it has enrolled at least once (L1's
/// `node_enrollments`), or it already has a distance row or an applied report.
/// The host reads its value after enrolling, so a new server's first start
/// is known.
pub fn known_node(connection: &Connection, node: &str) -> Result<bool, SettingsError> {
    connection.execute_batch(MIGRATION)?;
    let enrolled: bool = connection.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'node_enrollments')",
        [],
        |row| row.get(0),
    )?;
    if enrolled
        && connection.query_row(
            "SELECT EXISTS (SELECT 1 FROM node_enrollments WHERE node = ?1)",
            [node],
            |row| row.get::<_, bool>(0),
        )?
    {
        return Ok(true);
    }
    Ok(connection.query_row(
        "SELECT EXISTS (SELECT 1 FROM distance_settings WHERE key = ?1)
             OR EXISTS (SELECT 1 FROM distance_applied WHERE node = ?2)",
        params![key(Some(node)), node],
        |row| row.get::<_, bool>(0),
    )?)
}

fn require_known(connection: &Connection, node: Option<&str>) -> Result<(), SettingsError> {
    match node {
        Some(node) if !known_node(connection, node)? => Err(SettingsError::UnknownNode),
        _ => Ok(()),
    }
}

/// One row: its revision (0 when it never existed) and its value (`None` when
/// it never existed or was cleared).
pub fn read_row(
    connection: &Connection,
    key: &str,
) -> Result<(u64, Option<Distances>), SettingsError> {
    let row: Option<(i64, Option<String>)> = connection
        .query_row(
            "SELECT revision, settings FROM distance_settings WHERE key = ?1",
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
    pub settings: Option<Distances>,
    pub source: Source,
    /// The revision of the row a `PUT` with the same `node` writes.
    pub revision: u64,
    pub own: Option<Distances>,
    pub cluster: Option<Distances>,
}

pub fn effective(connection: &Connection, node: Option<&str>) -> Result<Effective, SettingsError> {
    connection.execute_batch(MIGRATION)?;
    let (cluster_revision, cluster) = read_row(connection, CLUSTER_KEY)?;
    let (revision, own) = match node {
        Some(node) => read_row(connection, &key(Some(node)))?,
        None => (cluster_revision, None),
    };
    let (settings, source) = match (own, cluster) {
        (Some(value), _) => (Some(value), Source::Node),
        (None, Some(value)) => (Some(value), Source::Cluster),
        (None, None) => (None, Source::ServerCfg),
    };
    Ok(Effective {
        settings,
        source,
        revision,
        own,
        cluster,
    })
}

/// Save one row, or clear it with `None` (the backup settings' rules: equal
/// to what is stored is `(current, true)` whatever revision was sent;
/// otherwise `expected` must be the row's current revision).
pub fn save(
    connection: &mut Connection,
    node: Option<&str>,
    expected: u64,
    settings: Option<&Distances>,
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
                "SELECT revision FROM distance_settings WHERE key = ?1",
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
        "INSERT INTO distance_settings (key, revision, settings, updated_unix_ms) VALUES (?1, ?2, ?3, ?4)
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
        "INSERT INTO distance_settings_audit (unix_ms, actor, action, node, revision, detail) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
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
        "event=distance-settings-{action} key={row} revision={next} actor={actor}"
    ));
    Ok((next, false))
}

pub fn audit_page(connection: &Connection, limit: usize) -> Result<Vec<Value>, SettingsError> {
    connection.execute_batch(MIGRATION)?;
    let mut statement = connection.prepare(
        "SELECT id, unix_ms, actor, action, node, revision, detail FROM distance_settings_audit ORDER BY id DESC LIMIT ?1",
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

/// What the host reports after a start: plain strings and numbers only.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AppliedReport {
    /// `applied`, `unchanged`, `kept` (nothing saved), `failed` or `skipped`.
    pub outcome: String,
    pub view_distance: Option<u32>,
    pub sync_distance: Option<u32>,
    pub source: String,
    #[serde(default)]
    pub files: Vec<String>,
    #[serde(default)]
    pub detail: String,
}

pub fn parse_report(body: &[u8]) -> Result<AppliedReport, String> {
    let report: AppliedReport = serde_json::from_slice(body).map_err(|_| "report".to_string())?;
    let short = |text: &str, max: usize| text.len() <= max && !text.chars().any(char::is_control);
    let known = matches!(
        report.outcome.as_str(),
        "applied" | "unchanged" | "kept" | "failed" | "skipped"
    );
    if !known
        || !short(&report.source, 32)
        || !short(&report.detail, 512)
        || report.files.len() > 8
        || !report.files.iter().all(|file| short(file, 64))
    {
        return Err("report".into());
    }
    Ok(report)
}

pub fn record_applied(
    connection: &Connection,
    node: &str,
    report: &AppliedReport,
    now: u64,
) -> Result<(), SettingsError> {
    connection.execute_batch(MIGRATION)?;
    connection.execute(
        "INSERT INTO distance_applied (node, report, unix_ms) VALUES (?1, ?2, ?3)
         ON CONFLICT (node) DO UPDATE SET report = excluded.report, unix_ms = excluded.unix_ms",
        params![
            node,
            serde_json::to_string(report).unwrap_or_default(),
            now as i64
        ],
    )?;
    log_line(&format!(
        "event=distance-applied node={node} outcome={} view={:?} sync={:?}",
        report.outcome, report.view_distance, report.sync_distance
    ));
    Ok(())
}

fn applied(connection: &Connection, node: &str) -> Result<Value, SettingsError> {
    let row: Option<(String, i64)> = connection
        .query_row(
            "SELECT report, unix_ms FROM distance_applied WHERE node = ?1",
            [node],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    Ok(match row {
        None => Value::Null,
        Some((text, unix_ms)) => match serde_json::from_str::<Value>(&text) {
            Ok(mut value) => {
                value["unixMs"] = json!(unix_ms);
                value
            }
            Err(_) => Value::Null,
        },
    })
}

pub fn bounds() -> Value {
    json!({
        "viewDistance": {"min": VIEW_MIN, "max": VIEW_MAX, "warnAbove": VIEW_WARN_ABOVE},
        "syncDistance": {"min": SYNC_MIN, "max": SYNC_MAX, "warnAbove": SYNC_WARN_ABOVE},
    })
}

/// The `GET` answer.
pub fn view(connection: &Connection, node: Option<&str>) -> Result<Value, SettingsError> {
    let found = effective(connection, node)?;
    let mut body = json!({
        "schema": SCHEMA,
        "node": node,
        "revision": found.revision,
        "source": found.source,
        "settings": found.settings,
        "nodeValue": found.own,
        "clusterValue": found.cluster,
        "bounds": bounds(),
        "warnings": found.settings.as_ref().map(warnings).unwrap_or_default(),
        "takesEffect": "next-restart",
    });
    if let Some(node) = node {
        body["applied"] = applied(connection, node)?;
    }
    Ok(body)
}

fn log_line(line: &str) {
    // stdout may be closed (a test that read only `listening=`): never panic.
    let _ = writeln!(std::io::stdout().lock(), "{line}");
}

// ----------------------------------------------------------------------------
// Routes (operator)
// ----------------------------------------------------------------------------

#[derive(Clone)]
struct SettingsState {
    gate: Arc<Gate>,
    database: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NodeQuery {
    node: Option<String>,
}

fn no_store(status: StatusCode, body: Value) -> Response {
    (status, [(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

fn refusal(field: &str) -> Response {
    no_store(
        StatusCode::BAD_REQUEST,
        json!({"error": "invalid-distance-settings", "field": field, "message": field_message(field)}),
    )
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
        SettingsError::UnknownNode => no_store(
            StatusCode::NOT_FOUND,
            json!({"error": "unknown-node",
                   "message": "Heimdall has never seen a server with this node ID. Start it once, then set its distances."}),
        ),
        SettingsError::Corrupt(key) => no_store(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"error": "distance-settings-corrupt", "key": key}),
        ),
        SettingsError::Store(_) => no_store(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"error": "distance-settings-store"}),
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
            json!({"error": "distance-settings-store"}),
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
        require_known(connection, node.as_deref())?;
        view(connection, node.as_deref())
    })
    .await
    {
        Ok(body) => no_store(StatusCode::OK, body),
        Err(response) => response,
    }
}

/// `{revision, settings}`: settings an object, or null to clear the row.
fn parse_put(body: &[u8]) -> Result<(u64, Option<Distances>), String> {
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
        require_known(connection, node.as_deref())?;
        let (saved, unchanged) = save(
            connection,
            node.as_deref(),
            revision,
            settings.as_ref(),
            "operator",
            now_ms(),
        )?;
        let mut body = view(connection, node.as_deref())?;
        body["revision"] = json!(saved);
        body["unchanged"] = json!(unchanged);
        body["key"] = json!(key(node.as_deref()));
        // The warnings for what was sent (a cleared row has none).
        body["warnings"] = json!(settings.as_ref().map(warnings).unwrap_or_default());
        Ok(body)
    })
    .await
    {
        Ok(body) => no_store(StatusCode::OK, body),
        Err(response) => response,
    }
}

async fn applied_post(
    State(state): State<SettingsState>,
    headers: HeaderMap,
    Query(query): Query<NodeQuery>,
    body: Bytes,
) -> Response {
    if let Err(response) = operator(&state, &headers) {
        return *response;
    }
    let node = match node_param(&query) {
        Ok(Some(node)) => node,
        Ok(None) => return refusal("node"),
        Err(response) => return *response,
    };
    let report = match parse_report(&body) {
        Ok(report) => report,
        Err(field) => return refusal(&field),
    };
    match blocking(&state, move |connection| {
        record_applied(connection, &node, &report, now_ms())
    })
    .await
    {
        Ok(()) => no_store(StatusCode::OK, json!({"recorded": true})),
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

/// `GET/PUT /v1/world/distance[?node=]`, `GET /v1/world/distance/audit` and
/// `POST /v1/world/distance/applied?node=` on the Controller's database.
pub fn routes(gate: Arc<Gate>, database: &Path) -> Router {
    // The tables exist before the Controller answers anything.
    if let Err(error) = open(database) {
        eprintln!("event=distance-settings-migrate-failed error={error:?}");
    }
    Router::new()
        .route("/v1/world/distance", get(get_settings).put(put_settings))
        .route("/v1/world/distance/audit", get(audit_route))
        .route("/v1/world/distance/applied", post(applied_post))
        .with_state(SettingsState {
            gate,
            database: database.to_path_buf(),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Connection {
        let connection = Connection::open_in_memory().unwrap();
        connection.execute_batch(MIGRATION).unwrap();
        connection
    }

    fn value(view: u32, sync: u32) -> Distances {
        Distances {
            view_distance: view,
            sync_distance: sync,
        }
    }

    #[test]
    fn nothing_saved_leaves_each_server_its_own_cfg() {
        let connection = db();
        let found = effective(&connection, Some("alpha")).unwrap();
        assert_eq!(found.source, Source::ServerCfg);
        assert_eq!(found.settings, None);
        assert_eq!(found.revision, 0);
        let body = view(&connection, Some("alpha")).unwrap();
        assert_eq!(body["source"], "server-cfg");
        assert_eq!(body["settings"], Value::Null);
        assert_eq!(body["applied"], Value::Null);
        assert_eq!(body["takesEffect"], "next-restart");
    }

    #[test]
    fn a_node_row_wins_over_the_cluster_row_and_clearing_falls_back() {
        let mut connection = db();
        assert_eq!(
            save(
                &mut connection,
                None,
                0,
                Some(&value(15000, 3000)),
                "operator",
                1
            )
            .unwrap(),
            (1, false)
        );
        let found = effective(&connection, Some("alpha")).unwrap();
        assert_eq!(
            (found.source, found.settings),
            (Source::Cluster, Some(value(15000, 3000)))
        );
        assert_eq!(found.revision, 0, "a node PUT writes the node's own row");
        save(
            &mut connection,
            Some("alpha"),
            0,
            Some(&value(20000, 5000)),
            "operator",
            2,
        )
        .unwrap();
        let found = effective(&connection, Some("alpha")).unwrap();
        assert_eq!(
            (found.source, found.settings),
            (Source::Node, Some(value(20000, 5000)))
        );
        assert_eq!(
            effective(&connection, Some("beta")).unwrap().settings,
            Some(value(15000, 3000))
        );
        save(&mut connection, Some("alpha"), 1, None, "operator", 3).unwrap();
        let found = effective(&connection, Some("alpha")).unwrap();
        assert_eq!((found.source, found.revision), (Source::Cluster, 2));
        let audit = audit_page(&connection, 10).unwrap();
        assert_eq!(audit.len(), 3);
        assert_eq!(audit[0]["action"], "cleared");
        assert_eq!(audit[0]["node"], "alpha");
        assert_eq!(audit[0]["detail"]["before"]["syncDistance"], 5000);
    }

    #[test]
    fn a_stale_revision_is_a_conflict_and_an_equal_body_is_unchanged() {
        let mut connection = db();
        save(
            &mut connection,
            None,
            0,
            Some(&value(15000, 3000)),
            "operator",
            1,
        )
        .unwrap();
        assert!(matches!(
            save(
                &mut connection,
                None,
                0,
                Some(&value(15000, 4000)),
                "operator",
                2
            ),
            Err(SettingsError::Conflict { current: 1 })
        ));
        assert_eq!(
            save(
                &mut connection,
                None,
                0,
                Some(&value(15000, 3000)),
                "operator",
                3
            )
            .unwrap(),
            (1, true)
        );
        assert_eq!(audit_page(&connection, 10).unwrap().len(), 1);
    }

    #[test]
    fn bounds_are_refused_with_the_field_and_whole_metres_only() {
        let ok = parse_settings(&json!({"viewDistance": 1000, "syncDistance": 20000})).unwrap();
        assert_eq!(ok, value(1000, 20000));
        for (body, field) in [
            (
                json!({"viewDistance": 999, "syncDistance": 3000}),
                "settings.viewDistance",
            ),
            (
                json!({"viewDistance": 50001, "syncDistance": 3000}),
                "settings.viewDistance",
            ),
            (
                json!({"viewDistance": 15000, "syncDistance": 20001}),
                "settings.syncDistance",
            ),
            (
                json!({"viewDistance": 15000, "syncDistance": 2500.5}),
                "settings.syncDistance",
            ),
            (
                json!({"viewDistance": 15000, "syncDistance": -1}),
                "settings.syncDistance",
            ),
            (json!({"viewDistance": 15000}), "settings.syncDistance"),
            (
                json!({"viewDistance": 15000, "syncDistance": 3000, "x": 1}),
                "settings.x",
            ),
            (json!([1, 2]), "settings"),
        ] {
            assert_eq!(parse_settings(&body).unwrap_err(), field, "{body}");
            assert!(!field_message(&parse_settings(&body).unwrap_err()).is_empty());
        }
        assert_eq!(parse_put(br#"{"revision": 1}"#).unwrap_err(), "settings");
        assert_eq!(parse_put(br#"{"settings": null}"#).unwrap_err(), "revision");
        assert_eq!(
            parse_put(br#"{"revision": 2, "settings": null}"#).unwrap(),
            (2, None)
        );
    }

    #[test]
    fn high_values_and_sync_beyond_view_are_warnings_not_refusals() {
        assert!(warnings(&value(15000, 3000)).is_empty());
        assert_eq!(warnings(&value(15000, 10000)).len(), 0);
        let high = warnings(&value(15000, 12000));
        assert_eq!(high.len(), 1);
        assert_eq!(
            (high[0].code, high[0].field),
            ("above-warn", "settings.syncDistance")
        );
        assert!(high[0].message.contains("10,000 m"), "{high:?}");
        assert_eq!(warnings(&value(25000, 3000)).len(), 1);
        let beyond = warnings(&value(5000, 8000));
        assert!(
            beyond
                .iter()
                .any(|warning| warning.code == "sync-above-view"
                    && warning.message.contains("larger than view distance"))
        );
    }

    #[test]
    fn a_node_is_known_once_enrolled_or_once_it_has_a_row_or_a_report() {
        let mut connection = db();
        assert!(!known_node(&connection, "alpha").unwrap());
        assert!(matches!(
            require_known(&connection, Some("alpha")),
            Err(SettingsError::UnknownNode)
        ));
        assert!(
            require_known(&connection, None).is_ok(),
            "the cluster row needs no node"
        );
        connection
            .execute_batch(
                "CREATE TABLE node_enrollments (node TEXT NOT NULL);
                 INSERT INTO node_enrollments (node) VALUES ('alpha');",
            )
            .unwrap();
        assert!(known_node(&connection, "alpha").unwrap());
        assert!(!known_node(&connection, "beta").unwrap());
        save(&mut connection, Some("gamma"), 0, None, "operator", 1).unwrap();
        assert!(
            !known_node(&connection, "gamma").unwrap(),
            "a no-op clear writes no row"
        );
        let report = parse_report(
            br#"{"outcome":"kept","viewDistance":null,"syncDistance":null,"source":"server-cfg"}"#,
        )
        .unwrap();
        record_applied(&connection, "beta", &report, 2).unwrap();
        assert!(known_node(&connection, "beta").unwrap());
    }

    #[test]
    fn the_host_report_is_checked_and_shown_as_applied() {
        let connection = db();
        let report = parse_report(
            br#"{"outcome":"applied","viewDistance":15000,"syncDistance":3000,"source":"cluster","files":["SpaceEngineers-Dedicated.cfg","Sandbox_config.sbc"],"detail":""}"#,
        )
        .unwrap();
        record_applied(&connection, "alpha", &report, 7).unwrap();
        let body = view(&connection, Some("alpha")).unwrap();
        assert_eq!(body["applied"]["outcome"], "applied");
        assert_eq!(body["applied"]["syncDistance"], 3000);
        assert_eq!(body["applied"]["unixMs"], 7);
        for bad in [
            &br#"{"outcome":"done","source":"x"}"#[..],
            br#"{"outcome":"applied","source":"x","extra":1}"#,
            br#"{"outcome":"applied","source":"line\nbreak"}"#,
        ] {
            assert!(parse_report(bad).is_err());
        }
    }
}
