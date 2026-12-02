//! L7-07a: the player panel's owner switches (`GET/PUT /v1/panel/settings`).
//!
//! The supervisor removes every `HEIMDALL_*` variable from Keen's environment,
//! so the owner's `HEIMDALL_PANEL_FIX` and `HEIMDALL_PANEL_GAMES` never reached
//! a real server. The switches now live with the other command settings, in
//! `command_settings`:
//!
//! * row `panel`: the cluster default, written by `PUT` with no `node`;
//! * row `panel:<node>`: one node's own value, written by `PUT ?node=<node>`.
//!
//! The value is `{"fixEnabled": bool, "gamesEnabled": bool}`. A node gets its
//! effective value through L5's `GET /v1/commands/settings` (the `panel` key),
//! and Commands hands it to the Panel plugin through the
//! `heimdall.commands.v1.panel` slot, which the plugin reads at start. So a
//! change takes effect when that node next starts.
//!
//! Writes go through L5's `CommandStore::put_setting`, which audits them
//! (`settings.put`, actor `operator`, the row's key as target). Reads use a
//! plain read-only query, because `CommandStore::setting` answers a missing
//! key with another setting's default.

use crate::bridge::{Gate, Principal, Refusal};
use crate::commands::store::CommandStore;
use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use heimdall_authority::NodeId;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The cluster default's row.
pub const CLUSTER_KEY: &str = "panel";

/// Fix ship on, Games off: what a node uses when neither row exists.
pub const DEFAULTS: PanelSwitches = PanelSwitches {
    fix_enabled: true,
    games_enabled: false,
    spawn: None,
    keep_limit_hours: None,
};

/// The panel's limits, the same as the plugin's (`TeleportRules.CoordinateLimit`,
/// `KeepRules.MaxLimitHours`).
pub const COORDINATE_LIMIT: f64 = 1.0e9;
pub const MAX_KEEP_LIMIT_HOURS: u32 = 168;

/// L7-10: the one refusal for a keep limit out of range, on every write path
/// (this route, the app, and the plugin's own check) — 0 to 168, everywhere.
pub const KEEP_LIMIT_MESSAGE: &str =
    "The keep limit must be a whole number of hours from 0 to 168 (one week).";
pub const SPAWN_MESSAGE: &str =
    "The spawn point must be three numbers, each within 1,000,000,000 metres of the centre.";
pub const BODY_MESSAGE: &str = "The settings must be {\"fixEnabled\": true or false, \"gamesEnabled\": true or false}, with optional \"spawn\" and \"keepLimitHours\".";

/// The owner's switches. `fixEnabled` and `gamesEnabled` are required; `spawn`
/// (the Teleport page's point, world metres) and `keepLimitHours` (one respawn
/// ship kept per this many hours; 0 = no limit) are optional, and missing or
/// null means unset (L7-07b). Nothing else is allowed.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PanelSwitches {
    pub fix_enabled: bool,
    pub games_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spawn: Option<SpawnPoint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_limit_hours: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpawnPoint {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

impl PanelSwitches {
    /// The field that is out of range, if one is.
    pub fn invalid_field(&self) -> Option<&'static str> {
        if let Some(spawn) = self.spawn
            && [spawn.x, spawn.y, spawn.z]
                .iter()
                .any(|v| !v.is_finite() || v.abs() > COORDINATE_LIMIT)
        {
            return Some("spawn");
        }
        if self
            .keep_limit_hours
            .is_some_and(|hours| hours > MAX_KEEP_LIMIT_HOURS)
        {
            return Some("keepLimitHours");
        }
        None
    }

    /// L7-10: a stored keep limit over 168 (written before the limit applied
    /// everywhere) is read as 168. Returns the value as read, and the stored
    /// hours when they were lowered.
    pub fn read_as_allowed(mut self) -> (Self, Option<u32>) {
        match self.keep_limit_hours {
            Some(hours) if hours > MAX_KEEP_LIMIT_HOURS => {
                self.keep_limit_hours = Some(MAX_KEEP_LIMIT_HOURS);
                (self, Some(hours))
            }
            _ => (self, None),
        }
    }
}

/// The plain sentence for a refused field.
pub fn field_message(field: &str) -> &'static str {
    match field {
        "keepLimitHours" => KEEP_LIMIT_MESSAGE,
        "spawn" => SPAWN_MESSAGE,
        _ => BODY_MESSAGE,
    }
}

/// L7-10: a body serde refuses names the keep limit when that is what is wrong
/// (-1, 1.5, "24", 500000000000), so the refusal is the same sentence as for 169.
fn refused_field(body: &[u8]) -> &'static str {
    let Ok(value) = serde_json::from_slice::<Value>(body) else {
        return "body";
    };
    match value.get("keepLimitHours") {
        Some(Value::Null) | None => {}
        Some(hours) => {
            if !hours
                .as_u64()
                .is_some_and(|hours| hours <= u64::from(MAX_KEEP_LIMIT_HOURS))
            {
                return "keepLimitHours";
            }
        }
    }
    "body"
}

fn refusal(field: &str) -> Response {
    no_store(
        StatusCode::BAD_REQUEST,
        json!({"error": "panel-settings-invalid", "field": field, "message": field_message(field)}),
    )
}

/// Where the effective value came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Node,
    Cluster,
    Default,
}

/// The row for a node's own value, or the cluster default's row.
pub fn key(node: Option<&str>) -> String {
    match node {
        Some(node) => format!("{CLUSTER_KEY}:{node}"),
        None => CLUSTER_KEY.to_owned(),
    }
}

/// A node's own value wins, then the cluster default, then [`DEFAULTS`].
pub fn effective(
    node: Option<PanelSwitches>,
    cluster: Option<PanelSwitches>,
) -> (PanelSwitches, Source) {
    match (node, cluster) {
        (Some(value), _) => (value, Source::Node),
        (None, Some(value)) => (value, Source::Cluster),
        (None, None) => (DEFAULTS, Source::Default),
    }
}

/// A node name exactly as the cluster spells node IDs.
pub fn valid_node(node: &str) -> bool {
    NodeId::new(node).is_some_and(|id| id.as_str() == node)
}

#[derive(Debug)]
pub enum PanelError {
    Store(String),
    /// A stored row that is not a valid value (written by hand, or damaged).
    Corrupt(String),
}

/// The stored value of one row, if there is one.
pub fn read_row(connection: &Connection, key: &str) -> Result<Option<PanelSwitches>, PanelError> {
    let text: Option<String> = connection
        .query_row(
            "SELECT value FROM command_settings WHERE key = ?1",
            [key],
            |row| row.get(0),
        )
        .optional()
        .map_err(|error| PanelError::Store(error.to_string()))?;
    match text {
        None => Ok(None),
        Some(text) => serde_json::from_str(&text)
            .map(Some)
            .map_err(|_| PanelError::Corrupt(key.to_owned())),
    }
}

/// The GET answer for one node (or the cluster default when `node` is `None`).
pub fn view(connection: &Connection, node: Option<&str>) -> Result<Value, PanelError> {
    let mut notes = Vec::new();
    let mut allowed = |row: &str, value: Option<PanelSwitches>| {
        value.map(|value| {
            let (value, stored) = value.read_as_allowed();
            if let Some(stored) = stored {
                notes.push(json!({
                    "row": row,
                    "field": "keepLimitHours",
                    "stored": stored,
                    "readAs": MAX_KEEP_LIMIT_HOURS,
                    "text": format!(
                        "The stored keep limit of {stored} hours is over the 168-hour maximum, so it is read as 168. Save the settings to store 168."
                    ),
                }));
            }
            value
        })
    };
    let cluster = allowed(CLUSTER_KEY, read_row(connection, CLUSTER_KEY)?);
    let own = match node {
        Some(node) => {
            let row = key(Some(node));
            allowed(&row, read_row(connection, &row)?)
        }
        None => None,
    };
    let (settings, source) = effective(own, cluster);
    let mut body = json!({
        "node": node,
        "settings": settings,
        "source": source,
        "nodeValue": own,
        "clusterValue": cluster,
        "defaults": DEFAULTS,
        "takesEffect": "next-start",
    });
    if !notes.is_empty() {
        body["notes"] = Value::Array(notes);
    }
    Ok(body)
}

// ----------------------------------------------------------------------------
// Routes (operator-authenticated)
// ----------------------------------------------------------------------------

#[derive(Clone)]
struct PanelState {
    gate: Arc<Gate>,
    database: PathBuf,
    store: Arc<Mutex<CommandStore>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NodeQuery {
    node: Option<String>,
}

fn no_store(status: StatusCode, body: Value) -> Response {
    (status, [(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

fn operator(state: &PanelState, headers: &HeaderMap) -> Result<(), Box<Response>> {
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
        Some(_) => Err(Box::new(no_store(
            StatusCode::BAD_REQUEST,
            json!({"error": "panel-settings-invalid", "field": "node"}),
        ))),
    }
}

fn failure(error: PanelError) -> Response {
    match error {
        PanelError::Corrupt(key) => no_store(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"error": "panel-settings-corrupt", "key": key}),
        ),
        PanelError::Store(_) => no_store(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"error": "panel-settings-store"}),
        ),
    }
}

fn read_only(path: &Path) -> Result<Connection, PanelError> {
    let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|error| PanelError::Store(error.to_string()))?;
    connection
        .busy_timeout(Duration::from_secs(2))
        .map_err(|error| PanelError::Store(error.to_string()))?;
    Ok(connection)
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

async fn get_settings(
    State(state): State<PanelState>,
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
    let path = state.database.clone();
    match tokio::task::spawn_blocking(move || view(&read_only(&path)?, node.as_deref())).await {
        Ok(Ok(body)) => no_store(StatusCode::OK, body),
        Ok(Err(error)) => failure(error),
        Err(_) => no_store(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"error": "panel-settings-store"}),
        ),
    }
}

async fn put_settings(
    State(state): State<PanelState>,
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
    let Ok(switches) = serde_json::from_slice::<PanelSwitches>(&body) else {
        return refusal(refused_field(&body));
    };
    if let Some(field) = switches.invalid_field() {
        return refusal(field);
    }
    let row = key(node.as_deref());
    let value = serde_json::to_value(switches).unwrap_or(Value::Null);
    let store = state.store.clone();
    let path = state.database.clone();
    let written = row.clone();
    let result = tokio::task::spawn_blocking(move || -> Result<Value, PanelError> {
        {
            let mut store = store
                .lock()
                .map_err(|_| PanelError::Store("poisoned".into()))?;
            // Audited by L5's store: settings.put, actor operator, target = the row's key.
            store
                .put_setting(&written, &value, now_ms())
                .map_err(|error| PanelError::Store(format!("{error:?}")))?;
        }
        view(&read_only(&path)?, node.as_deref())
    })
    .await;
    match result {
        Ok(Ok(mut body)) => {
            body["key"] = json!(row);
            no_store(StatusCode::OK, body)
        }
        Ok(Err(error)) => failure(error),
        Err(_) => no_store(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"error": "panel-settings-store"}),
        ),
    }
}

/// `GET/PUT /v1/panel/settings[?node=<node>]` on the Controller's database (at
/// the commands schema; the authority store opens it first).
pub fn routes(gate: Arc<Gate>, database: &Path) -> Result<Router, String> {
    let store = CommandStore::open(database).map_err(|error| {
        format!("could not open the command store for panel settings: {error:?}")
    })?;
    let state = PanelState {
        gate,
        database: database.to_path_buf(),
        store: Arc::new(Mutex::new(store)),
    };
    Ok(Router::new()
        .route("/v1/panel/settings", get(get_settings).put(put_settings))
        .with_state(state))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_per_node_and_cluster() {
        assert_eq!(key(None), "panel");
        assert_eq!(key(Some("alpha")), "panel:alpha");
    }

    #[test]
    fn precedence_node_then_cluster_then_defaults() {
        let off = PanelSwitches {
            fix_enabled: false,
            games_enabled: false,
            ..DEFAULTS
        };
        let games = PanelSwitches {
            fix_enabled: true,
            games_enabled: true,
            ..DEFAULTS
        };
        assert_eq!(effective(Some(off), Some(games)), (off, Source::Node));
        assert_eq!(effective(None, Some(games)), (games, Source::Cluster));
        assert_eq!(effective(None, None), (DEFAULTS, Source::Default));
        const { assert!(DEFAULTS.fix_enabled && !DEFAULTS.games_enabled) };
    }

    #[test]
    fn body_needs_both_booleans_and_nothing_else() {
        let ok: PanelSwitches =
            serde_json::from_str(r#"{"fixEnabled":false,"gamesEnabled":true}"#).unwrap();
        assert_eq!(
            ok,
            PanelSwitches {
                fix_enabled: false,
                games_enabled: true,
                ..DEFAULTS
            }
        );
        for bad in [
            r#"{"fixEnabled":false}"#,
            r#"{"fixEnabled":"false","gamesEnabled":true}"#,
            r#"{"fixEnabled":false,"gamesEnabled":1}"#,
            r#"{"fixEnabled":false,"gamesEnabled":true,"extra":1}"#,
            r#"[]"#,
            "",
        ] {
            assert!(serde_json::from_str::<PanelSwitches>(bad).is_err(), "{bad}");
        }
        assert_eq!(
            serde_json::to_value(ok).unwrap(),
            json!({"fixEnabled": false, "gamesEnabled": true})
        );
    }

    #[test]
    fn spawn_and_keep_limit_are_optional_and_checked() {
        let set: PanelSwitches = serde_json::from_str(
            r#"{"fixEnabled":true,"gamesEnabled":false,"spawn":{"x":10000,"y":-5.5,"z":0},"keepLimitHours":24}"#,
        )
        .unwrap();
        assert_eq!(
            set.spawn,
            Some(SpawnPoint {
                x: 10000.0,
                y: -5.5,
                z: 0.0
            })
        );
        assert_eq!(set.keep_limit_hours, Some(24));
        assert_eq!(set.invalid_field(), None);
        let null: PanelSwitches = serde_json::from_str(
            r#"{"fixEnabled":true,"gamesEnabled":false,"spawn":null,"keepLimitHours":null}"#,
        )
        .unwrap();
        assert_eq!(null, DEFAULTS);
        // Unset fields are left out when stored and served.
        assert_eq!(
            serde_json::to_value(null).unwrap(),
            json!({"fixEnabled": true, "gamesEnabled": false})
        );
        let far = PanelSwitches {
            spawn: Some(SpawnPoint {
                x: 2.0e9,
                y: 0.0,
                z: 0.0,
            }),
            ..DEFAULTS
        };
        assert_eq!(far.invalid_field(), Some("spawn"));
        let week = PanelSwitches {
            keep_limit_hours: Some(169),
            ..DEFAULTS
        };
        assert_eq!(week.invalid_field(), Some("keepLimitHours"));
        for bad in [
            r#"{"fixEnabled":true,"gamesEnabled":false,"spawn":{"x":1,"y":2}}"#,
            r#"{"fixEnabled":true,"gamesEnabled":false,"spawn":{"x":1,"y":2,"z":3,"w":4}}"#,
            r#"{"fixEnabled":true,"gamesEnabled":false,"spawn":"1,2,3"}"#,
            r#"{"fixEnabled":true,"gamesEnabled":false,"keepLimitHours":-1}"#,
            r#"{"fixEnabled":true,"gamesEnabled":false,"keepLimitHours":1.5}"#,
        ] {
            assert!(serde_json::from_str::<PanelSwitches>(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn rows_read_back_and_a_bad_row_is_corrupt() {
        let connection = Connection::open_in_memory().unwrap();
        connection
            .execute_batch("CREATE TABLE command_settings (key TEXT PRIMARY KEY, value TEXT NOT NULL, updated_unix_ms INTEGER NOT NULL);")
            .unwrap();
        assert_eq!(read_row(&connection, "panel").unwrap(), None);
        let body = view(&connection, Some("alpha")).unwrap();
        assert_eq!(body["source"], "default");
        assert_eq!(
            body["settings"],
            json!({"fixEnabled": true, "gamesEnabled": false})
        );
        connection
            .execute("INSERT INTO command_settings VALUES ('panel', '{\"fixEnabled\":true,\"gamesEnabled\":true}', 1)", [])
            .unwrap();
        assert_eq!(
            view(&connection, Some("alpha")).unwrap()["source"],
            "cluster"
        );
        connection
            .execute("INSERT INTO command_settings VALUES ('panel:alpha', '{\"fixEnabled\":false,\"gamesEnabled\":true}', 2)", [])
            .unwrap();
        let alpha = view(&connection, Some("alpha")).unwrap();
        assert_eq!(alpha["source"], "node");
        assert_eq!(
            alpha["settings"],
            json!({"fixEnabled": false, "gamesEnabled": true})
        );
        assert_eq!(
            view(&connection, Some("beta")).unwrap()["source"],
            "cluster"
        );
        assert_eq!(view(&connection, None).unwrap()["source"], "cluster");
        connection
            .execute(
                "INSERT INTO command_settings VALUES ('panel:beta', 'nope', 3)",
                [],
            )
            .unwrap();
        assert!(matches!(
            view(&connection, Some("beta")),
            Err(PanelError::Corrupt(_))
        ));
        assert!(valid_node("alpha") && !valid_node("../x") && !valid_node(""));
    }

    #[test]
    fn keep_limit_is_0_to_168_with_one_message() {
        // Every out-of-range keep limit names the field and gets the same sentence.
        for bad in [
            r#"{"fixEnabled":true,"gamesEnabled":false,"keepLimitHours":169}"#,
            r#"{"fixEnabled":true,"gamesEnabled":false,"keepLimitHours":500}"#,
            r#"{"fixEnabled":true,"gamesEnabled":false,"keepLimitHours":8760}"#,
            r#"{"fixEnabled":true,"gamesEnabled":false,"keepLimitHours":-1}"#,
            r#"{"fixEnabled":true,"gamesEnabled":false,"keepLimitHours":1.5}"#,
            r#"{"fixEnabled":true,"gamesEnabled":false,"keepLimitHours":"24"}"#,
            r#"{"fixEnabled":true,"gamesEnabled":false,"keepLimitHours":500000000000}"#,
        ] {
            let field = match serde_json::from_str::<PanelSwitches>(bad) {
                Ok(switches) => switches.invalid_field().unwrap_or("none"),
                Err(_) => refused_field(bad.as_bytes()),
            };
            assert_eq!(field, "keepLimitHours", "{bad}");
            assert_eq!(field_message(field), KEEP_LIMIT_MESSAGE);
        }
        for good in [0, 1, 24, 168] {
            let body =
                format!(r#"{{"fixEnabled":true,"gamesEnabled":false,"keepLimitHours":{good}}}"#);
            let switches: PanelSwitches = serde_json::from_str(&body).unwrap();
            assert_eq!(switches.invalid_field(), None, "{good}");
        }
        // Other mistakes keep their own sentence.
        assert_eq!(refused_field(br#"{"fixEnabled":true}"#), "body");
        assert_eq!(refused_field(b"nope"), "body");
        assert_eq!(field_message("spawn"), SPAWN_MESSAGE);
        assert!(KEEP_LIMIT_MESSAGE.contains("0 to 168"));
    }

    #[test]
    fn a_stored_keep_limit_over_168_is_read_as_168_with_a_note() {
        let connection = Connection::open_in_memory().unwrap();
        connection
            .execute_batch("CREATE TABLE command_settings (key TEXT PRIMARY KEY, value TEXT NOT NULL, updated_unix_ms INTEGER NOT NULL);")
            .unwrap();
        connection
            .execute("INSERT INTO command_settings VALUES ('panel', '{\"fixEnabled\":true,\"gamesEnabled\":false,\"keepLimitHours\":500}', 1)", [])
            .unwrap();
        let body = view(&connection, Some("alpha")).unwrap();
        assert_eq!(body["settings"]["keepLimitHours"], 168);
        assert_eq!(body["clusterValue"]["keepLimitHours"], 168);
        assert_eq!(body["notes"][0]["stored"], 500);
        assert_eq!(body["notes"][0]["readAs"], 168);
        assert_eq!(body["notes"][0]["row"], "panel");
        assert!(
            body["notes"][0]["text"]
                .as_str()
                .unwrap()
                .contains("read as 168")
        );
        // What the app reads back, it can save: the served value passes the PUT check.
        let served: PanelSwitches = serde_json::from_value(body["settings"].clone()).unwrap();
        assert_eq!(served.invalid_field(), None);
        // A node row over the limit is noted too; values in range carry no note.
        connection
            .execute("INSERT INTO command_settings VALUES ('panel:alpha', '{\"fixEnabled\":true,\"gamesEnabled\":false,\"keepLimitHours\":169}', 2)", [])
            .unwrap();
        let alpha = view(&connection, Some("alpha")).unwrap();
        assert_eq!(alpha["notes"].as_array().unwrap().len(), 2);
        assert_eq!(alpha["nodeValue"]["keepLimitHours"], 168);
        connection
            .execute("UPDATE command_settings SET value = '{\"fixEnabled\":true,\"gamesEnabled\":false,\"keepLimitHours\":168}'", [])
            .unwrap();
        assert!(
            view(&connection, Some("alpha"))
                .unwrap()
                .get("notes")
                .is_none()
        );
    }
}
