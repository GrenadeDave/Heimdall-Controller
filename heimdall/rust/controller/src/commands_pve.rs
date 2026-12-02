//! L5-10: PvE protection (`heimdall/COMMANDS.md` section 18).
//!
//! The operator's `pve` setting turns PvE on for the whole cluster, for named
//! nodes, or inside spheres (zones) on one node. Inside PvE no player-owned
//! thing damages another player's thing; the node's Commands plugin enforces
//! it. Everything is off by default, and each scope has its own switch. The
//! setting is stored like every other operator setting (`command_settings`,
//! audited as `settings.put`), so no schema change.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Most nodes `nodes` may list.
pub const MAX_NODES: usize = 64;
/// Most zones in the whole cluster.
pub const MAX_ZONES: usize = 64;
/// Largest zone radius, metres.
pub const MAX_RADIUS: f64 = 10_000_000.0;
/// Largest absolute coordinate, metres.
pub const MAX_COORDINATE: f64 = 1_000_000_000.0;
/// Longest zone name.
pub const MAX_ZONE_NAME_CHARS: usize = 64;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase", default)]
pub struct Pve {
    /// The whole cluster is PvE.
    pub cluster: bool,
    /// These nodes are PvE everywhere.
    pub nodes: Vec<String>,
    /// Spheres on one node each.
    pub zones: Vec<Zone>,
    /// Inside PvE, a player's turret does not pick another player's character
    /// or grid as a target (the damage rule holds either way).
    pub turret_filter: bool,
}

impl Default for Pve {
    fn default() -> Self {
        Pve {
            cluster: false,
            nodes: Vec::new(),
            zones: Vec::new(),
            turret_filter: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Zone {
    /// `[a-z0-9_-]{1,32}`, unique in the cluster.
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub node: String,
    #[serde(default = "enabled")]
    pub enabled: bool,
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub radius: f64,
}

fn enabled() -> bool {
    true
}

/// A node name as enrollment knows it: 1 to 128 characters, no control
/// characters, no surrounding space.
pub fn valid_node(node: &str) -> bool {
    !node.is_empty()
        && node.len() <= 128
        && node.trim() == node
        && !node.chars().any(char::is_control)
}

fn valid_coordinate(value: f64) -> bool {
    value.is_finite() && value.abs() <= MAX_COORDINATE
}

/// Validate and canonicalise (nodes sorted and deduplicated, zones sorted by id).
pub fn validate(value: &Value) -> Result<Value, &'static str> {
    let mut pve: Pve = serde_json::from_value(value.clone()).map_err(|_| "invalid-settings")?;
    if pve.nodes.len() > MAX_NODES
        || pve.zones.len() > MAX_ZONES
        || pve.nodes.iter().any(|node| !valid_node(node))
    {
        return Err("invalid-settings");
    }
    let mut ids = std::collections::BTreeSet::new();
    for zone in &pve.zones {
        let name_ok = zone.name.as_ref().is_none_or(|name| {
            name.chars().count() <= MAX_ZONE_NAME_CHARS && !name.chars().any(char::is_control)
        });
        if !super::valid_rank_name(&zone.id)
            || !ids.insert(zone.id.clone())
            || !valid_node(&zone.node)
            || !name_ok
            || ![zone.x, zone.y, zone.z].into_iter().all(valid_coordinate)
            || !(zone.radius.is_finite() && (1.0..=MAX_RADIUS).contains(&zone.radius))
        {
            return Err("invalid-settings");
        }
    }
    pve.nodes.sort();
    pve.nodes.dedup();
    pve.zones.sort_by(|a, b| a.id.cmp(&b.id));
    serde_json::to_value(pve).map_err(|_| "invalid-settings")
}

/// The stored setting, or the default when it is missing or unreadable.
pub fn parse(value: &Value) -> Pve {
    serde_json::from_value(value.clone()).unwrap_or_default()
}

/// What one node enforces (`pveHere` in the node's settings): whether the
/// whole node is PvE, and its enabled zones.
pub fn for_node(pve: &Pve, node: &str) -> Value {
    let whole = pve.cluster || pve.nodes.iter().any(|listed| listed == node);
    let zones: Vec<Value> = pve
        .zones
        .iter()
        .filter(|zone| zone.enabled && zone.node == node)
        .map(|zone| json!({"id": zone.id, "x": zone.x, "y": zone.y, "z": zone.z, "radius": zone.radius}))
        .collect();
    json!({
        "schema": "heimdall.pve.v1",
        "node": node,
        "whole": whole,
        "scope": if pve.cluster { "cluster" } else if whole { "node" } else if zones.is_empty() { "off" } else { "zones" },
        "zones": zones,
        "turretFilter": pve.turret_filter,
    })
}

/// Is this position on this node in PvE, and why.
pub fn status(pve: &Pve, node: &str, position: Option<[f64; 3]>) -> Value {
    if pve.cluster {
        return json!({"pve": true, "scope": "cluster"});
    }
    if pve.nodes.iter().any(|listed| listed == node) {
        return json!({"pve": true, "scope": "node"});
    }
    if let Some([x, y, z]) = position {
        for zone in pve
            .zones
            .iter()
            .filter(|zone| zone.enabled && zone.node == node)
        {
            let (dx, dy, dz) = (x - zone.x, y - zone.y, z - zone.z);
            if dx * dx + dy * dy + dz * dz <= zone.radius * zone.radius {
                return json!({"pve": true, "scope": "zone", "zone": zone.id});
            }
        }
    }
    json!({"pve": false, "scope": "off"})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Value {
        json!({
            "nodes": ["beta", "alpha", "beta"],
            "zones": [
                {"id": "spawn", "name": "Spawn", "node": "alpha", "x": 100.0, "y": 0.0, "z": 0.0, "radius": 50.0},
                {"id": "off-zone", "node": "alpha", "enabled": false, "x": 0.0, "y": 0.0, "z": 0.0, "radius": 1e6}
            ]
        })
    }

    #[test]
    fn defaults_are_off_and_validation_is_strict() {
        let off = Pve::default();
        assert!(!off.cluster && off.nodes.is_empty() && off.zones.is_empty() && off.turret_filter);
        assert_eq!(status(&off, "alpha", Some([0.0; 3]))["pve"], false);

        let canonical = validate(&sample()).unwrap();
        assert_eq!(canonical["nodes"], json!(["alpha", "beta"]));
        assert_eq!(canonical["zones"][0]["id"], "off-zone");
        assert_eq!(canonical["turretFilter"], true);

        for bad in [
            json!({"unknown": true}),
            json!({"nodes": [" alpha"]}),
            json!({"nodes": [""]}),
            json!({"zones": [{"id": "Bad", "node": "a", "x": 0, "y": 0, "z": 0, "radius": 5}]}),
            json!({"zones": [{"id": "a", "node": "a", "x": 0, "y": 0, "z": 0, "radius": 0.5}]}),
            json!({"zones": [{"id": "a", "node": "a", "x": 2e9, "y": 0, "z": 0, "radius": 5}]}),
            json!({"zones": [{"id": "a", "node": "a", "x": 0, "y": 0, "z": 0}]}),
            json!({"zones": [
                {"id": "a", "node": "a", "x": 0, "y": 0, "z": 0, "radius": 5},
                {"id": "a", "node": "b", "x": 0, "y": 0, "z": 0, "radius": 5}
            ]}),
        ] {
            assert_eq!(validate(&bad), Err("invalid-settings"), "{bad}");
        }
        let many: Vec<Value> = (0..=MAX_ZONES)
            .map(|i| json!({"id": format!("z{i}"), "node": "a", "x": 0, "y": 0, "z": 0, "radius": 5}))
            .collect();
        assert_eq!(validate(&json!({"zones": many})), Err("invalid-settings"));
    }

    #[test]
    fn scopes_resolve_per_node_and_the_zone_edge_is_inclusive() {
        let pve = parse(&validate(&sample()).unwrap());
        assert_eq!(
            status(&pve, "beta", None),
            json!({"pve": true, "scope": "node"})
        );
        // alpha is listed too; take it off the list to test its zones.
        let mut zoned = pve.clone();
        zoned.nodes.retain(|node| node != "alpha");
        assert_eq!(
            status(&zoned, "alpha", Some([150.0, 0.0, 0.0]))["zone"],
            "spawn"
        );
        assert_eq!(
            status(&zoned, "alpha", Some([150.001, 0.0, 0.0]))["pve"],
            false
        );
        // A disabled zone never applies; another node's zone never applies.
        assert_eq!(status(&zoned, "alpha", Some([0.0, 0.0, 0.0]))["pve"], false);
        assert_eq!(
            status(&zoned, "gamma", Some([100.0, 0.0, 0.0]))["pve"],
            false
        );

        let here = for_node(&zoned, "alpha");
        assert_eq!(
            (here["whole"].as_bool(), here["scope"].as_str()),
            (Some(false), Some("zones"))
        );
        assert_eq!(here["zones"].as_array().map(Vec::len), Some(1));
        assert_eq!(for_node(&zoned, "gamma")["scope"], "off");
        assert_eq!(for_node(&pve, "beta")["scope"], "node");
        let mut cluster = zoned;
        cluster.cluster = true;
        assert_eq!(for_node(&cluster, "gamma")["scope"], "cluster");
        assert_eq!(status(&cluster, "gamma", None)["scope"], "cluster");
    }
}
