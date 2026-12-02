//! Toolkit-free Atlas view-model: parses the Controller's `/v1/atlas`
//! document, orders sectors for the roster, projects geometry onto the map
//! square and formats inspector rows and tooltips.
//! Folded from `desktop-spike-model` (L3-01).

use serde_json::Value;

#[derive(Clone, Debug, PartialEq)]
pub enum Shape {
    Sphere { radius: f64 },
    Box { half_x: f64, half_z: f64 },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Sector {
    pub id: String,
    pub name: String,
    pub owner: String,
    pub parent: Option<String>,
    pub role: String,
    pub depth: u32,
    pub center: [f64; 3],
    pub shape: Shape,
    /// Map-square coordinates in 0..1 (X/Z projection, +Z downwards).
    pub nx: f32,
    pub ny: f32,
    /// Map-square half size in 0..1 (sphere: rx == ry == radius).
    pub nrx: f32,
    pub nry: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Body {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub sector_id: String,
    pub radius: f64,
    pub nx: f32,
    pub ny: f32,
    pub nr: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Host {
    pub id: String,
    pub node_index: Option<u64>,
    /// Host-scoped simulation speed. Never a per-planet measurement.
    pub sim_speed: Option<f64>,
    pub sim_age_ms: Option<u64>,
    pub sim_note: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Lobby {
    pub world_id: String,
    pub name: String,
    pub description: String,
    pub host: String,
    pub setting: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Atlas {
    pub world: String,
    pub world_id: String,
    pub revision: i64,
    pub hosts: Vec<Host>,
    /// Depth-first order (parent before children, siblings by id).
    pub sectors: Vec<Sector>,
    pub bodies: Vec<Body>,
    pub general_name: Option<String>,
    pub general_owner: Option<String>,
    pub lobby: Option<Lobby>,
    pub presence: Presence,
}

pub const UNAVAILABLE: &str = "Unavailable";
/// Presence is refilling after a Controller restart (L5 slice E).
pub const UPDATING: &str = "Updating…";

/// Who is online, from `/v1/atlas` `presence` (L5 slice E). Players are
/// attributed to the node that reported them, never to a sector, and a
/// warming or unavailable state is never shown as zero.
#[derive(Clone, Debug, PartialEq, Default)]
pub enum Presence {
    #[default]
    Unavailable,
    Warming,
    Available {
        count: u64,
        nodes: Vec<(String, u64)>,
    },
}

impl Presence {
    pub fn parse(value: &Value) -> Presence {
        match value["state"].as_str() {
            Some("available") => match value["count"].as_u64() {
                Some(count) => Presence::Available {
                    count,
                    nodes: value["nodes"]
                        .as_array()
                        .map(|n| {
                            n.iter()
                                .filter_map(|n| {
                                    Some((n["node"].as_str()?.to_string(), n["count"].as_u64()?))
                                })
                                .collect()
                        })
                        .unwrap_or_default(),
                },
                None => Presence::Unavailable,
            },
            Some("warming") => Presence::Warming,
            _ => Presence::Unavailable,
        }
    }

    /// The cluster total: "3", "Updating…" or "Unavailable".
    pub fn total_text(&self) -> String {
        match self {
            Presence::Available { count, .. } => count.to_string(),
            Presence::Warming => UPDATING.into(),
            Presence::Unavailable => UNAVAILABLE.into(),
        }
    }

    /// Players on one node. A node missing from a fresh list has not
    /// reported in the last 45 s: that is "Not reporting", never 0.
    pub fn node_text(&self, node: &str) -> String {
        match self {
            Presence::Available { nodes, .. } => nodes
                .iter()
                .find(|(n, _)| n == node)
                .map(|(_, c)| c.to_string())
                .unwrap_or_else(|| "Not reporting".into()),
            Presence::Warming => UPDATING.into(),
            Presence::Unavailable => UNAVAILABLE.into(),
        }
    }
}

fn s(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

fn v3(value: &Value) -> [f64; 3] {
    let a = value.as_array();
    let at = |i: usize| {
        a.and_then(|a| a.get(i))
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
    };
    [at(0), at(1), at(2)]
}

pub fn title_case(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

pub fn km(metres: f64) -> String {
    if metres >= 1000.0 {
        format!("{:.0} km", metres / 1000.0)
    } else {
        format!("{metres:.0} m")
    }
}

/// Human age such as "4 s", "3 min", "2 h 5 min".
pub fn age(ms: u64) -> String {
    let s = ms / 1000;
    if s < 60 {
        format!("{s} s")
    } else if s < 3600 {
        format!("{} min", s / 60)
    } else if s < 86_400 {
        format!("{} h {} min", s / 3600, (s % 3600) / 60)
    } else {
        format!("{} d {} h", s / 86_400, (s % 86_400) / 3600)
    }
}

/// Parses a schema-1 Atlas document. Returns `None` for an unknown schema.
pub fn parse(value: &Value) -> Option<Atlas> {
    if value["schemaVersion"] != 1 {
        return None;
    }
    let topology = &value["topology"];
    let mut raw: Vec<Sector> = topology["sectors"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|sector| {
            let geometry = &sector["geometry"];
            let shape = if geometry["kind"] == "box" {
                let half = v3(&geometry["halfExtents"]);
                Shape::Box {
                    half_x: half[0],
                    half_z: half[2],
                }
            } else {
                Shape::Sphere {
                    radius: geometry["radius"].as_f64().unwrap_or(0.0),
                }
            };
            Sector {
                id: s(&sector["id"]),
                name: s(&sector["name"]),
                owner: s(&sector["owner"]),
                parent: sector["parent"].as_str().map(str::to_owned),
                role: s(&sector["role"]),
                depth: sector["depth"].as_u64().unwrap_or(0) as u32,
                center: v3(&geometry["center"]),
                shape,
                nx: 0.5,
                ny: 0.5,
                nrx: 0.0,
                nry: 0.0,
            }
        })
        .collect();
    raw.sort_by(|a, b| a.id.cmp(&b.id));
    let mut sectors = Vec::with_capacity(raw.len());
    fn visit(parent: Option<&str>, raw: &[Sector], out: &mut Vec<Sector>, guard: usize) {
        if guard == 0 {
            return;
        }
        for sector in raw.iter().filter(|s| s.parent.as_deref() == parent) {
            out.push(sector.clone());
            visit(Some(&sector.id), raw, out, guard - 1);
        }
    }
    visit(None, &raw, &mut sectors, 64);
    for sector in &raw {
        if !sectors.iter().any(|s| s.id == sector.id) {
            sectors.push(sector.clone());
        }
    }

    let mut bodies: Vec<Body> = topology["bodies"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|body| {
            let c = v3(&body["center"]);
            Body {
                id: s(&body["id"]),
                name: s(&body["name"]),
                kind: s(&body["kind"]),
                sector_id: s(&body["sectorId"]),
                radius: body["radius"].as_f64().unwrap_or(0.0),
                nx: c[0] as f32,
                ny: c[2] as f32,
                nr: 0.0,
            }
        })
        .collect();

    // X/Z projection into a unit map square with a small margin.
    let extent = sectors
        .iter()
        .map(|s| {
            let r = match s.shape {
                Shape::Sphere { radius } => radius,
                Shape::Box { half_x, half_z } => half_x.max(half_z),
            };
            s.center[0].abs().max(s.center[2].abs()) + r
        })
        .fold(1.0f64, f64::max)
        * 1.06;
    let scale = 0.5 / extent;
    for sector in &mut sectors {
        sector.nx = (0.5 + sector.center[0] * scale) as f32;
        sector.ny = (0.5 + sector.center[2] * scale) as f32;
        let (rx, ry) = match sector.shape {
            Shape::Sphere { radius } => (radius, radius),
            Shape::Box { half_x, half_z } => (half_x, half_z),
        };
        sector.nrx = (rx * scale) as f32;
        sector.nry = (ry * scale) as f32;
    }
    for body in &mut bodies {
        body.nx = (0.5 + body.nx as f64 * scale) as f32;
        body.ny = (0.5 + body.ny as f64 * scale) as f32;
        body.nr = (body.radius * scale) as f32;
    }

    let hosts = value["hosts"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|host| {
            let sim = &host["simSpeed"];
            Host {
                id: s(&host["id"]),
                node_index: host["nodeIndex"].as_u64(),
                sim_speed: sim["value"].as_f64(),
                sim_age_ms: sim["freshness"]["ageMs"].as_u64(),
                sim_note: sim["freshness"]["note"].as_str().map(str::to_owned),
            }
        })
        .collect();
    let general = &topology["generalSector"];
    let lobby = &value["lobby"];
    let world = &topology["world"];
    Some(Atlas {
        world: world["name"]
            .as_str()
            .or_else(|| world.as_str())
            .map(title_case)
            .unwrap_or_else(|| "World".into()),
        world_id: world["id"].as_str().unwrap_or_default().to_owned(),
        revision: topology["revision"].as_i64().unwrap_or(0),
        hosts,
        sectors,
        bodies,
        general_name: general["name"].as_str().map(str::to_owned),
        general_owner: general["owner"].as_str().map(str::to_owned),
        lobby: lobby["name"].as_str().map(|name| Lobby {
            world_id: s(&lobby["worldId"]),
            name: name.to_owned(),
            description: s(&lobby["description"]),
            host: s(&lobby["host"]),
            setting: s(&lobby["setting"]),
        }),
        presence: Presence::parse(&value["presence"]),
    })
}

impl Atlas {
    pub fn index_of(&self, id: &str) -> Option<usize> {
        self.sectors.iter().position(|s| s.id == id)
    }

    pub fn body_in(&self, sector_id: &str) -> Option<&Body> {
        self.bodies.iter().find(|b| b.sector_id == sector_id)
    }

    pub fn host(&self, id: &str) -> Option<&Host> {
        self.hosts.iter().find(|h| h.id == id)
    }

    /// Default selection: the sector holding the first body, else the first sector.
    pub fn default_selection(&self) -> Option<String> {
        self.bodies
            .first()
            .map(|b| b.sector_id.clone())
            .or_else(|| self.sectors.first().map(|s| s.id.clone()))
    }

    pub fn players_text(&self) -> String {
        self.presence.total_text()
    }

    pub fn sectors_owned(&self, host: &str) -> usize {
        self.sectors.iter().filter(|s| s.owner == host).count()
    }

    /// "1.02 · 4 s old" or "Unavailable". Labelled as host-scoped by callers.
    pub fn sim_text(&self, host: &str) -> String {
        match self.host(host) {
            Some(Host {
                sim_speed: Some(v),
                sim_age_ms,
                ..
            }) => match sim_age_ms {
                Some(ms) => format!("{v:.2} · {} old", age(*ms)),
                None => format!("{v:.2}"),
            },
            _ => UNAVAILABLE.into(),
        }
    }

    pub fn boundary_text(sector: &Sector) -> String {
        match sector.shape {
            Shape::Sphere { radius } => format!("Sphere · {} radius", km(radius)),
            Shape::Box { half_x, half_z } => {
                format!("Box · {} × {}", km(half_x * 2.0), km(half_z * 2.0))
            }
        }
    }

    pub fn kicker(&self, sector: &Sector) -> String {
        match self.body_in(&sector.id) {
            Some(body) => format!("{} sector", title_case(&body.kind)),
            None if sector.parent.is_none() => "World root sector".into(),
            None => format!("{} sector", title_case(&sector.role)),
        }
    }

    pub fn inspector_rows(&self, sector: &Sector) -> Vec<(&'static str, String)> {
        let mut rows = vec![("Sector ID", sector.id.clone())];
        if let Some(body) = self.body_in(&sector.id) {
            rows.push((
                "Body",
                format!("{} · {} radius", body.name, km(body.radius)),
            ));
        }
        let parent = sector
            .parent
            .as_deref()
            .and_then(|p| self.sectors.iter().find(|s| s.id == p))
            .map(|p| p.name.clone())
            .unwrap_or_else(|| "World root".into());
        rows.extend([
            ("Server node", sector.owner.clone()),
            ("Boundary", Self::boundary_text(sector)),
            ("Parent", parent),
            (
                "Players on its server",
                self.presence.node_text(&sector.owner),
            ),
            ("Host sim speed", self.sim_text(&sector.owner)),
        ]);
        rows
    }

    /// Hover/focus tooltip: world and sector, player coverage, host speed and age.
    pub fn tooltip(&self, sector: &Sector) -> String {
        let shape = match sector.shape {
            Shape::Sphere { .. } => "sphere",
            Shape::Box { .. } => "box",
        };
        let speed = match self.host(&sector.owner) {
            Some(Host {
                sim_speed: Some(v), ..
            }) => format!("{v:.2}"),
            _ => "unavailable".into(),
        };
        let sample_age = match self.host(&sector.owner) {
            Some(Host {
                sim_speed: Some(_),
                sim_age_ms: Some(ms),
                ..
            }) => age(*ms),
            _ => "unavailable".into(),
        };
        format!(
            "{} · {shape} sector in {}\nPlayers on {}: {}\nHost {} sim speed: {speed}\nSample age: {sample_age}",
            sector.name,
            self.world,
            sector.owner,
            self.presence.node_text(&sector.owner),
            sector.owner,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fixture() -> Value {
        json!({
            "schemaVersion": 1,
            "hosts": [
                {"id": "node-a", "nodeIndex": 1, "simSpeed": {"value": null, "freshness": {"ageMs": null, "note": "none"}}},
                {"id": "node-b", "nodeIndex": 2, "simSpeed": {"value": 0.98, "freshness": {"ageMs": 4200}}}
            ],
            "presence": {"state": "unavailable"},
            "lobby": {"name": "Arrival", "host": "node-l", "worldId": "arrival", "description": "d", "setting": "interior"},
            "topology": {
                "world": {"id": "sol", "name": "sol"}, "revision": 8,
                "sectors": [
                    {"id": "planet", "name": "P", "owner": "node-b", "parent": "root", "role": "planet", "depth": 1,
                     "geometry": {"kind": "sphere", "center": [0,0,0], "radius": 50.0}},
                    {"id": "root", "name": "R", "owner": "node-a", "parent": null, "role": "space", "depth": 0,
                     "geometry": {"kind": "sphere", "center": [0,0,0], "radius": 200.0}},
                    {"id": "belt", "name": "B", "owner": "node-a", "parent": "root", "role": "space", "depth": 1,
                     "geometry": {"kind": "box", "center": [100,0,0], "halfExtents": [10,5,10]}}
                ],
                "bodies": [{"id": "e", "name": "E", "kind": "planet", "sectorId": "planet", "radius": 5.0, "center": [0,0,0]}]
            }
        })
    }

    #[test]
    fn parses_fixture_in_depth_first_order() {
        let atlas = parse(&fixture()).unwrap();
        let ids: Vec<_> = atlas.sectors.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["root", "belt", "planet"]);
        assert_eq!(atlas.world, "Sol");
        assert!(atlas.sectors.iter().all(|s| (0.0..=1.0).contains(&s.nx)));
        assert_eq!(atlas.default_selection().as_deref(), Some("planet"));
        assert_eq!(atlas.lobby.as_ref().unwrap().name, "Arrival");
    }

    #[test]
    fn rejects_unknown_schema() {
        assert!(parse(&json!({"schemaVersion": 2})).is_none());
    }

    #[test]
    fn missing_observations_read_unavailable_and_speed_is_host_scoped() {
        let atlas = parse(&fixture()).unwrap();
        let root = &atlas.sectors[0];
        assert_eq!(atlas.sim_text(&root.owner), UNAVAILABLE);
        assert_eq!(atlas.players_text(), UNAVAILABLE);
        let planet = &atlas.sectors[2];
        assert_eq!(atlas.sim_text(&planet.owner), "0.98 · 4 s old");
        let tip = atlas.tooltip(planet);
        assert!(tip.contains("Host node-b sim speed: 0.98"), "{tip}");
        assert!(tip.contains("Players on node-b: Unavailable"), "{tip}");
        assert!(tip.contains("Sample age: 4 s"), "{tip}");
    }

    #[test]
    fn presence_is_per_node_and_never_zero_while_warming() {
        let available = Presence::parse(&json!({"state": "available", "count": 3, "scope": "node",
            "nodes": [{"node": "node-a", "count": 2}, {"node": "node-b", "count": 1}]}));
        assert_eq!(available.total_text(), "3");
        assert_eq!(available.node_text("node-a"), "2");
        assert_eq!(available.node_text("node-c"), "Not reporting");
        let warming = Presence::parse(&json!({"state": "warming"}));
        assert_eq!(warming.total_text(), UPDATING);
        assert_eq!(warming.node_text("node-a"), UPDATING);
        assert_eq!(
            Presence::parse(&json!({"state": "available"})),
            Presence::Unavailable
        );
        assert_eq!(
            Presence::parse(&json!({"state": "unavailable"})).total_text(),
            UNAVAILABLE
        );
        let mut atlas = parse(&fixture()).unwrap();
        atlas.presence = available;
        let planet = atlas.sectors[2].clone();
        assert!(
            atlas
                .inspector_rows(&planet)
                .contains(&("Players on its server", "1".to_string()))
        );
    }

    #[test]
    fn ages_read_naturally() {
        assert_eq!(age(4_200), "4 s");
        assert_eq!(age(185_000), "3 min");
        assert_eq!(age(7_500_000), "2 h 5 min");
    }
}
