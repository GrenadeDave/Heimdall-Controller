//! L5 slice E: cluster-wide player presence.
//!
//! Each node's Commands plugin posts its **whole** online-player list on join,
//! on leave and every 15 s (`POST /v1/presence`, node credential). The
//! Controller keeps the latest list per node **in memory**: presence is
//! short-lived, so there is no schema change. A node silent for longer than
//! [`STALE_AFTER_MS`] drops out, and after a Controller restart presence
//! refills within one refresh.
//!
//! Reads:
//! - `GET /v1/presence` (operator or node): every fresh node's players, for
//!   L3's Players page and for the SDK's cluster-wide `HeimdallCluster`.
//! - [`Registry::atlas_presence`]: the `presence` block of `/v1/atlas` in the
//!   shape L3's atlas model parses (`state == "available"`, `count`), plus a
//!   per-node breakdown. A player is attributed to the node that reported
//!   them, never to a sector: the plugin does not know which sector a player
//!   is in.

use crate::atlas::{AtlasFreshness, AtlasPresence, AtlasPresenceNode, AtlasPresenceState};
use crate::bridge::{Gate, Principal, Refusal};
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

pub const REPORT_SCHEMA: &str = "heimdall.presence-report.v1";
pub const SCHEMA: &str = "heimdall.presence.v1";
/// Most players one node may report.
pub const MAX_PLAYERS_PER_NODE: usize = 512;
pub const MAX_NAME_CHARS: usize = 64;
pub const MAX_FACTION_TAG_CHARS: usize = 8;
/// A node's list counts as current for this long after its last report
/// (three missed 15 s refreshes).
pub const STALE_AFTER_MS: i64 = 45_000;
pub const BODY_LIMIT: usize = 128 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Player {
    pub steam_id: String,
    pub name: String,
    pub faction_tag: String,
    pub joined_unix_ms: i64,
}

#[derive(Clone, Debug)]
struct NodeReport {
    players: Vec<Player>,
    at_unix_ms: i64,
    reason: String,
}

/// After a Controller (re)start, presence is `warming` for at most this long,
/// until every expected node has reported: a count would be too low.
pub const WARMING_MS: i64 = 20_000;
/// The atlas `presence.reason` whenever there is no count: unchanged from
/// before slice E (L1's tests and L3's fixtures read it). The `state`
/// (`warming` or `unavailable`) and `freshness.note` carry the detail.
pub const UNATTRIBUTED: &str = "players-not-attributed-to-sector";

/// The latest report per node.
pub struct Registry {
    nodes: BTreeMap<String, NodeReport>,
    started_unix_ms: i64,
}

impl Default for Registry {
    fn default() -> Self {
        Self::new(now_ms())
    }
}

impl Registry {
    pub fn new(started_unix_ms: i64) -> Self {
        Self {
            nodes: BTreeMap::new(),
            started_unix_ms,
        }
    }

    /// Warming: within [`WARMING_MS`] of start, and some expected node has
    /// not reported yet (with no expected list: no node has reported yet).
    pub fn warming(&self, expected: &[String], now: i64) -> bool {
        if now.saturating_sub(self.started_unix_ms) >= WARMING_MS {
            return false;
        }
        if expected.is_empty() {
            return self.nodes.is_empty();
        }
        expected.iter().any(|node| !self.nodes.contains_key(node))
    }

    /// Replace `node`'s list. The list is the node's whole truth: a player
    /// missing from it has left.
    pub fn replace(&mut self, node: &str, players: Vec<Player>, reason: &str, now: i64) {
        self.nodes.insert(
            node.to_owned(),
            NodeReport {
                players,
                at_unix_ms: now,
                reason: reason.to_owned(),
            },
        );
    }

    fn fresh(&self, now: i64) -> impl Iterator<Item = (&String, &NodeReport)> {
        self.nodes
            .iter()
            .filter(move |(_, report)| now.saturating_sub(report.at_unix_ms) <= STALE_AFTER_MS)
    }

    /// `GET /v1/presence`.
    pub fn to_json(&self, now: i64) -> Value {
        let mut players = Vec::new();
        let mut nodes = Vec::new();
        for (node, report) in self.fresh(now) {
            nodes.push(json!({
                "node": node,
                "count": report.players.len(),
                "atUnixMs": report.at_unix_ms,
                "ageMs": now.saturating_sub(report.at_unix_ms),
                "reason": report.reason,
            }));
            for player in &report.players {
                players.push(json!({
                    "steamId": player.steam_id,
                    "name": player.name,
                    "factionTag": player.faction_tag,
                    "joinedUnixMs": player.joined_unix_ms,
                    "node": node,
                }));
            }
        }
        let stale: Vec<&String> = self
            .nodes
            .iter()
            .filter(|(_, report)| now.saturating_sub(report.at_unix_ms) > STALE_AFTER_MS)
            .map(|(node, _)| node)
            .collect();
        json!({
            "schema": SCHEMA,
            "state": if self.warming(&[], now) { "warming" } else if nodes.is_empty() { "unavailable" } else { "available" },
            "count": players.len(),
            "nodes": nodes,
            "staleNodes": stale,
            "players": players,
            "staleAfterMs": STALE_AFTER_MS,
        })
    }

    /// The atlas `presence` block (`AtlasPresence`, in the shape L3's atlas
    /// model parses). `warming` right after a Controller start until every
    /// expected host has reported; `available` once any node reported within
    /// [`STALE_AFTER_MS`], with the cluster total over fresh nodes.
    pub fn atlas_presence(&self, expected: &[String], now: i64) -> AtlasPresence {
        if self.warming(expected, now) {
            return AtlasPresence {
                state: AtlasPresenceState::Warming,
                reason: UNATTRIBUTED.into(),
                freshness: AtlasFreshness::unknown(
                    "presence",
                    "waiting for every node's first report",
                ),
                count: None,
                scope: None,
                nodes: None,
            };
        }
        let nodes: Vec<AtlasPresenceNode> = self
            .fresh(now)
            .map(|(node, report)| AtlasPresenceNode {
                node: node.clone(),
                count: report.players.len() as u64,
            })
            .collect();
        if nodes.is_empty() {
            return AtlasPresence {
                state: AtlasPresenceState::Unavailable,
                reason: UNATTRIBUTED.into(),
                freshness: AtlasFreshness::unknown("presence", "no node reported players recently"),
                count: None,
                scope: None,
                nodes: None,
            };
        }
        let newest = self
            .fresh(now)
            .map(|(_, report)| report.at_unix_ms)
            .max()
            .unwrap_or(now);
        AtlasPresence {
            state: AtlasPresenceState::Available,
            reason: "players-attributed-to-node".into(),
            freshness: AtlasFreshness::at(
                "presence",
                u64::try_from(newest).ok(),
                u64::try_from(now).unwrap_or(0),
                STALE_AFTER_MS as u64,
            ),
            count: Some(nodes.iter().map(|node| node.count).sum()),
            scope: Some("node".into()),
            nodes: Some(nodes),
        }
    }
}

/// The Controller's one registry. Process-global so `/v1/atlas` can read it
/// without new state in the main router.
pub fn global() -> &'static Arc<Mutex<Registry>> {
    static REGISTRY: OnceLock<Arc<Mutex<Registry>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Arc::new(Mutex::new(Registry::default())))
}

/// For `/v1/atlas`: the presence block now. `expected` is the topology's host
/// IDs (for `warming`).
pub fn atlas_presence(expected: &[String]) -> AtlasPresence {
    let now = now_ms();
    match global().lock() {
        Ok(registry) => registry.atlas_presence(expected, now),
        Err(_) => AtlasPresence {
            state: AtlasPresenceState::Unavailable,
            reason: UNATTRIBUTED.into(),
            freshness: AtlasFreshness::unknown("presence", "registry unavailable"),
            count: None,
            scope: None,
            nodes: None,
        },
    }
}
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

// ---- validation ---------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ReportBody {
    schema: String,
    #[serde(default)]
    reason: String,
    players: Vec<PlayerBody>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct PlayerBody {
    steam_id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    faction_tag: String,
    joined_unix_ms: i64,
}

/// A Steam ID: 1-20 decimal digits, nonzero.
pub fn valid_steam(value: &str) -> bool {
    (1..=20).contains(&value.len())
        && value.bytes().all(|byte| byte.is_ascii_digit())
        && value.parse::<u64>().is_ok_and(|steam| steam != 0)
}

/// Display text: no control characters, and (slice G security review) none of
/// the invisible direction or zero-width characters that make a name look
/// like another (U+202A-202E, U+2066-2069, U+200B-200F, U+FEFF, U+061C).
fn label(value: &str, max: usize) -> String {
    value
        .trim()
        .chars()
        .filter(|character| !character.is_control() && !invisible(*character))
        .take(max)
        .collect()
}

pub fn invisible(character: char) -> bool {
    matches!(
        character,
        '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200B}'..='\u{200F}' | '\u{FEFF}' | '\u{061C}'
    )
}

/// Validate a report. Names and tags are display text: trimmed to their
/// limits, never refused. A duplicate Steam ID, a bad Steam ID or a negative
/// time refuses the whole report, so a bad list never replaces a good one.
pub fn validate(body: &[u8]) -> Result<(Vec<Player>, String), &'static str> {
    let body: ReportBody = serde_json::from_slice(body).map_err(|_| "invalid-presence")?;
    if body.schema != REPORT_SCHEMA {
        return Err("invalid-presence");
    }
    if body.players.len() > MAX_PLAYERS_PER_NODE {
        return Err("too-many-players");
    }
    let reason = match body.reason.as_str() {
        "" => "refresh",
        "join" | "leave" | "refresh" | "start" | "stop" => body.reason.as_str(),
        _ => return Err("invalid-presence"),
    }
    .to_owned();
    let mut seen = std::collections::BTreeSet::new();
    let mut players = Vec::with_capacity(body.players.len());
    for player in body.players {
        if !valid_steam(&player.steam_id)
            || player.joined_unix_ms < 0
            || !seen.insert(player.steam_id.clone())
        {
            return Err("invalid-presence");
        }
        players.push(Player {
            name: label(&player.name, MAX_NAME_CHARS),
            faction_tag: label(&player.faction_tag, MAX_FACTION_TAG_CHARS),
            steam_id: player.steam_id,
            joined_unix_ms: player.joined_unix_ms,
        });
    }
    players.sort_by(|left, right| left.steam_id.cmp(&right.steam_id));
    Ok((players, reason))
}

// ---- HTTP -----------------------------------------------------------------------

struct Shared {
    gate: Arc<Gate>,
    registry: Arc<Mutex<Registry>>,
}

/// `POST /v1/presence` (node) and `GET /v1/presence` (operator or node), over
/// the process-global registry that `/v1/atlas` reads.
pub fn routes(gate: Arc<Gate>) -> Router {
    routes_with(gate, global().clone())
}

pub fn routes_with(gate: Arc<Gate>, registry: Arc<Mutex<Registry>>) -> Router {
    Router::new()
        .route("/v1/presence", get(read_presence).post(post_presence))
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
        .with_state(Arc::new(Shared { gate, registry }))
}

fn respond(status: StatusCode, body: Value) -> Response {
    let mut response = (status, Json(body)).into_response();
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    if status == StatusCode::UNAUTHORIZED {
        response.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            header::HeaderValue::from_static("Bearer"),
        );
    }
    response
}

fn refused(refusal: Refusal) -> Response {
    respond(
        StatusCode::from_u16(refusal.status).unwrap_or(StatusCode::FORBIDDEN),
        json!({"error": refusal.code}),
    )
}

fn principal(shared: &Shared, headers: &HeaderMap) -> Result<Principal, Refusal> {
    let authorization = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok());
    shared.gate.authenticate(authorization)
}

async fn post_presence(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let session = match principal(&shared, &headers) {
        Ok(Principal::Node(session)) => session,
        Ok(Principal::Operator) => return refused(Refusal::NODE_REQUIRED),
        Err(refusal) => return refused(refusal),
    };
    let (players, reason) = match validate(&body) {
        Ok(valid) => valid,
        Err(code) => return respond(StatusCode::BAD_REQUEST, json!({"error": code})),
    };
    let node = session.node.as_str().to_owned();
    let count = players.len();
    let now = now_ms();
    match shared.registry.lock() {
        Ok(mut registry) => registry.replace(&node, players, &reason, now),
        Err(_) => {
            return respond(
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({"error": "internal"}),
            );
        }
    }
    respond(
        StatusCode::OK,
        json!({"schema": SCHEMA, "node": node, "count": count, "atUnixMs": now}),
    )
}

async fn read_presence(State(shared): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    if let Err(refusal) = principal(&shared, &headers) {
        return refused(refusal);
    }
    let now = now_ms();
    match shared.registry.lock() {
        Ok(registry) => respond(StatusCode::OK, registry.to_json(now)),
        Err(_) => respond(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"error": "internal"}),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(players: &[(&str, &str)]) -> Vec<u8> {
        json!({
            "schema": REPORT_SCHEMA,
            "reason": "join",
            "players": players.iter().map(|(steam, name)| json!({
                "steamId": steam, "name": name, "factionTag": "ABCDEFGHIJ", "joinedUnixMs": 5
            })).collect::<Vec<_>>(),
        })
        .to_string()
        .into_bytes()
    }

    #[test]
    fn reports_replace_per_node_and_go_stale() {
        // Started long ago: no warming.
        let mut registry = Registry::new(-WARMING_MS);
        let atlas = |registry: &Registry, now: i64| {
            serde_json::to_value(registry.atlas_presence(&[], now)).unwrap()
        };
        assert_eq!(atlas(&registry, 0)["state"], "unavailable");
        assert!(atlas(&registry, 0).get("count").is_none());
        let (alpha, reason) = validate(&report(&[("2", "Bea"), ("1", " Ada\n")])).unwrap();
        assert_eq!(reason, "join");
        assert_eq!(alpha[0].steam_id, "1");
        assert_eq!(alpha[0].name, "Ada");
        assert_eq!(alpha[0].faction_tag, "ABCDEFGH");
        assert_eq!(label("A\u{202E}d\u{200B}a\n", 64), "Ada");
        registry.replace("alpha", alpha, &reason, 1_000);
        let (beta, _) = validate(&report(&[("3", "Cy")])).unwrap();
        registry.replace("beta", beta, "refresh", 2_000);
        let block = atlas(&registry, 3_000);
        assert_eq!(block["state"], "available");
        assert_eq!(block["count"], 3);
        assert_eq!(block["scope"], "node");
        assert_eq!(block["freshness"]["state"], "fresh");
        assert_eq!(
            block["nodes"],
            json!([{"node": "alpha", "count": 2}, {"node": "beta", "count": 1}])
        );
        let listed = registry.to_json(3_000);
        assert_eq!(listed["state"], "available");
        assert_eq!(listed["players"].as_array().unwrap().len(), 3);
        assert_eq!(listed["players"][2]["node"], "beta");

        // A leave is a shorter list.
        let (alpha, _) = validate(&report(&[("2", "Bea")])).unwrap();
        registry.replace("alpha", alpha, "leave", 4_000);
        assert_eq!(atlas(&registry, 4_000)["count"], 2);

        // alpha stops reporting: it drops out after STALE_AFTER_MS.
        let later = 4_000 + STALE_AFTER_MS + 1;
        registry.replace("beta", vec![], "refresh", later);
        let block = atlas(&registry, later);
        assert_eq!(block["count"], 0);
        assert_eq!(block["nodes"], json!([{"node": "beta", "count": 0}]));
        assert_eq!(registry.to_json(later)["staleNodes"], json!(["alpha"]));
        assert_eq!(
            atlas(&registry, later + STALE_AFTER_MS + 1)["state"],
            "unavailable"
        );
    }

    #[test]
    fn a_restarted_controller_is_warming_until_every_host_reports() {
        let hosts = vec!["alpha".to_string(), "beta".to_string()];
        let mut registry = Registry::new(100_000);
        let state = |registry: &Registry, now: i64| {
            serde_json::to_value(registry.atlas_presence(&hosts, now)).unwrap()["state"].clone()
        };
        assert_eq!(state(&registry, 100_500), "warming");
        assert_eq!(registry.to_json(100_500)["state"], "warming");
        registry.replace("alpha", vec![], "start", 101_000);
        // One host reported: a count would still be too low.
        assert_eq!(state(&registry, 101_000), "warming");
        assert_eq!(registry.to_json(101_000)["state"], "available");
        registry.replace("beta", vec![], "start", 102_000);
        assert_eq!(state(&registry, 102_000), "available");
        // Or the window ends.
        let quiet = Registry::new(100_000);
        assert_eq!(state(&quiet, 100_000 + WARMING_MS - 1), "warming");
        assert_eq!(state(&quiet, 100_000 + WARMING_MS), "unavailable");
    }
    #[test]
    fn bad_reports_are_refused_whole() {
        assert!(validate(&report(&[("1", "a"), ("1", "b")])).is_err());
        assert!(validate(&report(&[("0", "a")])).is_err());
        assert!(validate(&report(&[("12a", "a")])).is_err());
        assert!(validate(b"{\"schema\":\"other\",\"players\":[]}").is_err());
        assert!(
            validate(
                json!({"schema": REPORT_SCHEMA, "reason": "party", "players": []})
                    .to_string()
                    .as_bytes()
            )
            .is_err()
        );
        let many: Vec<(String, &str)> = (1..=MAX_PLAYERS_PER_NODE + 1)
            .map(|n| (n.to_string(), "x"))
            .collect();
        let refs: Vec<(&str, &str)> = many.iter().map(|(s, n)| (s.as_str(), *n)).collect();
        assert_eq!(validate(&report(&refs)), Err("too-many-players"));
        assert!(
            validate(
                json!({"schema": REPORT_SCHEMA, "players": [], "extra": 1})
                    .to_string()
                    .as_bytes()
            )
            .is_err()
        );
    }
}
