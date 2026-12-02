//! L5 slice H: shared faction respawn points, Controller side
//! (`heimdall/COMMANDS.md` section 15).
//!
//! The game server is the authority on grants. Each node posts its whole list
//! of live grants (and the grant / revoke / use / refused events since its last
//! post) to `POST /v1/respawn/points`. The Controller keeps the newest list per
//! node **in memory** (no schema change, like presence), writes every event to
//! the command audit log, and hands the node any operator revokes waiting for
//! it. Pending revokes are stored in `command_settings` under
//! [`super::settings::RESPAWN_REVOKES_KEY`], so a Controller restart never
//! loses one.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub const REPORT_SCHEMA: &str = "heimdall.respawn-report.v1";
pub const LIST_SCHEMA: &str = "heimdall.respawn-points.v1";
/// Most live grants one node may report.
pub const MAX_POINTS_PER_NODE: usize = 256;
/// Most events per report (the plugin sends more in the next one).
pub const MAX_EVENTS: usize = 64;
pub const MAX_FACTIONS: usize = 16;
pub const MAX_PENDING_REVOKES: usize = 1024;
pub const MAX_NAME_CHARS: usize = 64;
/// A node's list is current for this long after its last post (the plugin
/// posts every 30 s and on every change).
pub const STALE_AFTER_MS: i64 = 120_000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Point {
    /// The spawn block's entity ID (decimal text: JSON numbers lose precision).
    pub block: String,
    pub grid: String,
    #[serde(default)]
    pub name: String,
    /// The granting identity (the block owner when the grant was made).
    pub grantor: String,
    /// Its Steam ID; empty for an identity with no Steam account (a scripted lab identity).
    #[serde(default)]
    pub grantor_steam: String,
    #[serde(default)]
    pub grantor_faction: String,
    pub factions: Vec<String>,
    pub at_unix_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Event {
    /// `grant`, `revoke`, `use` (a shared respawn happened) or `refused` (a
    /// grant was not made, or a shared respawn was refused).
    pub kind: String,
    pub block: String,
    #[serde(default)]
    pub grid: String,
    #[serde(default)]
    pub grantor: String,
    #[serde(default)]
    pub grantor_steam: String,
    #[serde(default)]
    pub player: String,
    #[serde(default)]
    pub factions: Vec<String>,
    #[serde(default)]
    pub reason: String,
    pub at_unix_ms: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ReportBody {
    pub schema: String,
    pub points: Vec<Point>,
    #[serde(default)]
    pub events: Vec<Event>,
}

/// An entity ID: 1-19 decimal digits, positive `i64`.
pub fn valid_entity(value: &str) -> bool {
    (1..=19).contains(&value.len())
        && value.bytes().all(|byte| byte.is_ascii_digit())
        && value.parse::<i64>().is_ok_and(|id| id > 0)
}

/// An identity ID: a nonzero `i64` in decimal (identities may be negative in old saves).
pub fn valid_identity(value: &str) -> bool {
    (1..=20).contains(&value.len()) && value.parse::<i64>().is_ok_and(|id| id != 0)
}

fn valid_steam(value: &str) -> bool {
    (1..=20).contains(&value.len())
        && value.bytes().all(|byte| byte.is_ascii_digit())
        && value.parse::<u64>().is_ok_and(|steam| steam != 0)
}

/// A faction tag as Space Engineers allows it: 1-8 letters or digits.
pub fn valid_tag(value: &str) -> bool {
    (1..=8).contains(&value.len()) && value.chars().all(|c| c.is_ascii_alphanumeric())
}

fn valid_reason(value: &str) -> bool {
    value.len() <= 48
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

fn clean_name(value: &str) -> String {
    value
        .trim()
        .chars()
        .filter(|c| !c.is_control() && !crate::presence::invisible(*c))
        .take(MAX_NAME_CHARS)
        .collect()
}

/// Validate a node's report. A bad report is refused whole, so a bad list
/// never replaces a good one.
pub fn validate(body: ReportBody) -> Result<(Vec<Point>, Vec<Event>), &'static str> {
    if body.schema != REPORT_SCHEMA {
        return Err("invalid-respawn-report");
    }
    if body.points.len() > MAX_POINTS_PER_NODE {
        return Err("too-many-points");
    }
    if body.events.len() > MAX_EVENTS {
        return Err("too-many-events");
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut points = Vec::with_capacity(body.points.len());
    for mut point in body.points {
        if !valid_entity(&point.block)
            || !valid_entity(&point.grid)
            || !valid_identity(&point.grantor)
            || !(point.grantor_steam.is_empty() || valid_steam(&point.grantor_steam))
            || !(point.grantor_faction.is_empty() || valid_tag(&point.grantor_faction))
            || point.factions.is_empty()
            || point.factions.len() > MAX_FACTIONS
            || !point.factions.iter().all(|tag| valid_tag(tag))
            || point.at_unix_ms < 0
            || !seen.insert(point.block.clone())
        {
            return Err("invalid-respawn-report");
        }
        point.name = clean_name(&point.name);
        points.push(point);
    }
    let mut events = Vec::with_capacity(body.events.len());
    for event in body.events {
        if !matches!(event.kind.as_str(), "grant" | "revoke" | "use" | "refused")
            || !valid_entity(&event.block)
            || !(event.grid.is_empty() || valid_entity(&event.grid))
            || !(event.grantor.is_empty() || valid_identity(&event.grantor))
            || !(event.grantor_steam.is_empty() || valid_steam(&event.grantor_steam))
            || !(event.player.is_empty() || valid_steam(&event.player))
            || event.factions.len() > MAX_FACTIONS
            || !event.factions.iter().all(|tag| valid_tag(tag))
            || !valid_reason(&event.reason)
            || event.at_unix_ms < 0
        {
            return Err("invalid-respawn-report");
        }
        events.push(event);
    }
    points.sort_by(|left, right| left.block.cmp(&right.block));
    Ok((points, events))
}

/// The newest list per node (in memory).
#[derive(Default)]
pub struct Mirror {
    nodes: BTreeMap<String, (Vec<Point>, i64)>,
}

impl Mirror {
    pub fn replace(&mut self, node: &str, points: Vec<Point>, now: i64) {
        self.nodes.insert(node.to_owned(), (points, now));
    }

    pub fn has(&self, node: &str, block: &str) -> bool {
        self.nodes
            .get(node)
            .is_some_and(|(points, _)| points.iter().any(|point| point.block == block))
    }

    pub fn point(&self, node: &str, block: &str) -> Option<&Point> {
        self.nodes
            .get(node)
            .and_then(|(points, _)| points.iter().find(|point| point.block == block))
    }

    pub fn blocks(&self, node: &str) -> Vec<String> {
        self.nodes
            .get(node)
            .map(|(points, _)| points.iter().map(|point| point.block.clone()).collect())
            .unwrap_or_default()
    }

    pub fn to_json(&self, pending: &[Pending], now: i64) -> Value {
        let nodes: Vec<Value> = self
            .nodes
            .iter()
            .map(|(node, (points, at))| {
                json!({
                    "node": node,
                    "atUnixMs": at,
                    "ageMs": now.saturating_sub(*at),
                    "stale": now.saturating_sub(*at) > STALE_AFTER_MS,
                    "points": points.iter().map(|point| {
                        let mut value = serde_json::to_value(point).unwrap_or(Value::Null);
                        value["revokePending"] = json!(pending.iter().any(|p| p.node == *node && p.block == point.block));
                        value
                    }).collect::<Vec<_>>(),
                })
            })
            .collect();
        json!({
            "schema": LIST_SCHEMA,
            "nodes": nodes,
            "pendingRevokes": pending,
            "staleAfterMs": STALE_AFTER_MS,
        })
    }
}

/// An operator revoke waiting for its node to confirm it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pending {
    pub node: String,
    pub block: String,
    pub at_unix_ms: i64,
}

/// L5-13: an event's audit key, from everything the node said about it
/// (including its own time), so a resent or re-batched event is audited once.
/// `respawn:` plus 32 hex digits, which no client request ID can be.
pub fn event_key(node: &str, event: &Event) -> String {
    use sha2::{Digest, Sha256};
    let fields = json!([
        node,
        event.kind,
        event.block,
        event.grid,
        event.grantor,
        event.grantor_steam,
        event.player,
        event.factions,
        event.reason,
        event.at_unix_ms
    ]);
    let digest = Sha256::digest(fields.to_string().as_bytes());
    let hex: String = digest[..16]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("respawn:{hex}")
}

pub fn pending_from(value: &Value) -> Vec<Pending> {
    serde_json::from_value(value.clone()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point(block: &str) -> Value {
        json!({"block": block, "grid": "77", "name": " Med\u{202E}bay\n", "grantor": "144115188075855873", "grantorSteam": "76561198000000001",
               "grantorFaction": "RED", "factions": ["BLU"], "atUnixMs": 5})
    }

    fn body(points: Vec<Value>, events: Vec<Value>) -> ReportBody {
        serde_json::from_value(json!({"schema": REPORT_SCHEMA, "points": points, "events": events}))
            .unwrap()
    }

    #[test]
    fn reports_are_validated_whole() {
        let (points, events) = validate(body(
            vec![point("12"), point("11")],
            vec![
                json!({"kind": "grant", "block": "11", "grantorSteam": "76561198000000001",
                         "factions": ["BLU"], "reason": "owner-granted", "atUnixMs": 5}),
            ],
        ))
        .unwrap();
        assert_eq!(points[0].block, "11");
        assert_eq!(points[0].name, "Medbay");
        assert_eq!(events.len(), 1);
        for bad in [
            body(vec![point("0")], vec![]),
            body(vec![point("11"), point("11")], vec![]),
            body(
                vec![
                    json!({"block": "11", "grid": "77", "grantor": "5", "grantorSteam": "76561198000000001", "factions": [], "atUnixMs": 1}),
                ],
                vec![],
            ),
            body(
                vec![
                    json!({"block": "11", "grid": "77", "grantor": "5", "grantorSteam": "76561198000000001", "factions": ["TOO-LONG!"], "atUnixMs": 1}),
                ],
                vec![],
            ),
            body(
                vec![],
                vec![json!({"kind": "teleport", "block": "11", "atUnixMs": 1})],
            ),
            body(
                vec![],
                vec![json!({"kind": "use", "block": "11", "reason": "Not Allowed", "atUnixMs": 1})],
            ),
        ] {
            assert!(validate(bad).is_err());
        }
        let wrong: ReportBody =
            serde_json::from_value(json!({"schema": "other", "points": []})).unwrap();
        assert!(validate(wrong).is_err());
    }

    #[test]
    fn the_mirror_lists_points_with_pending_revokes() {
        let mut mirror = Mirror::default();
        let (points, _) = validate(body(vec![point("11")], vec![])).unwrap();
        mirror.replace("alpha", points, 1_000);
        assert!(mirror.has("alpha", "11") && !mirror.has("beta", "11"));
        let pending = vec![Pending {
            node: "alpha".into(),
            block: "11".into(),
            at_unix_ms: 900,
        }];
        let listed = mirror.to_json(&pending, 2_000);
        assert_eq!(listed["nodes"][0]["points"][0]["revokePending"], true);
        assert_eq!(listed["nodes"][0]["stale"], false);
        assert_eq!(
            mirror.to_json(&[], 1_000 + STALE_AFTER_MS + 1)["nodes"][0]["stale"],
            true
        );
    }
}
