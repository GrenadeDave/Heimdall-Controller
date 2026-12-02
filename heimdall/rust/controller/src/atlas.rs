//! Read-only Orbital Atlas projection.
//!
//! This module projects the Controller's compiled topology into a browser-safe
//! shape. It is intentionally separate from `/v1/sector`: that route is a
//! routing projection, while this one carries hierarchy, world identity,
//! freshness, host-scoped telemetry and gate destinations.
//!
//! No live host telemetry, presence source or gate registry is wired into the
//! Controller yet. Their input types are explicit so the projection can be
//! exercised with labelled fixtures and later fed by a real source without
//! changing the wire shape.

use heimdall_sector::{
    CompiledMap, GateDirection, SectorRole, Shape, SyncGroupId, SyncMode, WorldGate,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const ATLAS_SCHEMA_VERSION: u32 = 1;
pub const ATLAS_STALE_AFTER_MS: u64 = 5_000;

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum AtlasFreshnessState {
    Fresh,
    Stale,
    Unknown,
    Absent,
    Empty,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AtlasFreshness {
    pub state: AtlasFreshnessState,
    pub source: String,
    pub observed_at_unix_ms: Option<u64>,
    pub age_ms: Option<u64>,
    pub stale_after_ms: Option<u64>,
    pub note: Option<String>,
}

impl AtlasFreshness {
    pub fn fresh(source: impl Into<String>) -> Self {
        Self {
            state: AtlasFreshnessState::Fresh,
            source: source.into(),
            observed_at_unix_ms: None,
            age_ms: None,
            stale_after_ms: None,
            note: None,
        }
    }

    pub fn empty(source: impl Into<String>, note: impl Into<String>) -> Self {
        Self {
            state: AtlasFreshnessState::Empty,
            source: source.into(),
            observed_at_unix_ms: None,
            age_ms: None,
            stale_after_ms: None,
            note: Some(note.into()),
        }
    }

    pub fn absent(source: impl Into<String>, note: impl Into<String>) -> Self {
        Self {
            state: AtlasFreshnessState::Absent,
            source: source.into(),
            observed_at_unix_ms: None,
            age_ms: None,
            stale_after_ms: None,
            note: Some(note.into()),
        }
    }

    pub fn unknown(source: impl Into<String>, note: impl Into<String>) -> Self {
        Self {
            state: AtlasFreshnessState::Unknown,
            source: source.into(),
            observed_at_unix_ms: None,
            age_ms: None,
            stale_after_ms: None,
            note: Some(note.into()),
        }
    }

    /// Derive freshness for a reading. A missing observation is `absent`;
    /// otherwise the reading is fresh through `stale_after_ms` inclusive and
    /// stale after that.
    pub fn at(
        source: impl Into<String>,
        observed_at_unix_ms: Option<u64>,
        now_unix_ms: u64,
        stale_after_ms: u64,
    ) -> Self {
        let Some(observed_at_unix_ms) = observed_at_unix_ms else {
            return Self::absent(source, "no observation timestamp");
        };
        let age_ms = now_unix_ms.saturating_sub(observed_at_unix_ms);
        Self {
            state: if age_ms > stale_after_ms {
                AtlasFreshnessState::Stale
            } else {
                AtlasFreshnessState::Fresh
            },
            source: source.into(),
            observed_at_unix_ms: Some(observed_at_unix_ms),
            age_ms: Some(age_ms),
            stale_after_ms: Some(stale_after_ms),
            note: None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AtlasWorldIdentity {
    Known,
    Unknown,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum AtlasSyncMode {
    LiveSync,
    StartupSnapshot,
    Isolated,
    Unknown,
}

impl From<SyncMode> for AtlasSyncMode {
    fn from(mode: SyncMode) -> Self {
        match mode {
            SyncMode::LiveSync => Self::LiveSync,
            SyncMode::StartupSnapshot => Self::StartupSnapshot,
            SyncMode::Isolated => Self::Isolated,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AtlasWorld {
    /// Stable authored world ID. `None` is a legacy flat map with no world
    /// identity; the UI must render it as unknown, not synthesize a name.
    pub id: Option<String>,
    pub name: Option<String>,
    pub identity: AtlasWorldIdentity,
    pub sync_mode: AtlasSyncMode,
    pub sync_group: Option<String>,
    /// `fixture`, `compiled-map`, or `unknown`.
    pub sync_mode_source: String,
}

impl AtlasWorld {
    fn empty() -> Self {
        Self {
            id: None,
            name: None,
            identity: AtlasWorldIdentity::Unknown,
            sync_mode: AtlasSyncMode::Unknown,
            sync_group: None,
            sync_mode_source: "unknown".into(),
        }
    }

    fn from_map(map: &CompiledMap) -> Self {
        match &map.world {
            Some(world) => Self {
                id: Some(world.id.clone()),
                name: Some(world.name.clone()),
                identity: AtlasWorldIdentity::Known,
                sync_mode: AtlasSyncMode::Unknown,
                sync_group: None,
                sync_mode_source: "unknown".into(),
            },
            None => Self::empty(),
        }
    }
}

/// Fixture-only or future source metadata for a known world. F14 defines the
/// sync policy, but the Controller does not yet load a `WorldRegistry`; the
/// projection labels this input rather than presenting it as live state.
#[derive(Clone, Debug, PartialEq)]
pub struct AtlasWorldMeta {
    pub sync_mode: SyncMode,
    pub sync_group: Option<SyncGroupId>,
    pub source: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AtlasSectorRole {
    Space,
    Planet,
    Moon,
}

impl From<SectorRole> for AtlasSectorRole {
    fn from(role: SectorRole) -> Self {
        match role {
            SectorRole::Space => Self::Space,
            SectorRole::Planet => Self::Planet,
            SectorRole::Moon => Self::Moon,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AtlasGeometry {
    pub kind: String,
    pub center: [f64; 3],
    pub radius: Option<f64>,
    pub half_extents: Option<[f64; 3]>,
}

impl From<&Shape> for AtlasGeometry {
    fn from(shape: &Shape) -> Self {
        match shape {
            Shape::Sphere { radius } => Self {
                kind: "sphere".into(),
                center: [0.0; 3],
                radius: Some(*radius),
                half_extents: None,
            },
            Shape::Box { half_extents } => Self {
                kind: "box".into(),
                center: [0.0; 3],
                radius: None,
                half_extents: Some(*half_extents),
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AtlasSector {
    pub id: String,
    pub name: String,
    pub role: AtlasSectorRole,
    /// Stable host/node identity, not the numeric wire index.
    pub owner: String,
    pub node_index: u8,
    pub parent: Option<String>,
    pub depth: u32,
    pub geometry: AtlasGeometry,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AtlasGeneralSector {
    pub id: String,
    pub name: String,
    pub role: String,
    pub owner: String,
    pub node_index: u8,
    pub world: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AtlasPresenceState {
    Unavailable,
    Unknown,
    Empty,
    /// L5 slice E (coordinator-approved edit): node-reported presence is live.
    Available,
    /// L5 slice E: the Controller started recently and not every host has
    /// reported yet, so a count would be too low. Shown as "Updating…".
    Warming,
}

/// L5 slice E: one node's reported player count.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AtlasPresenceNode {
    pub node: String,
    pub count: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AtlasPresence {
    pub state: AtlasPresenceState,
    /// The projection deliberately has no sector player count until a source
    /// can attribute a player to a sector. A host total is not substituted.
    pub reason: String,
    pub freshness: AtlasFreshness,
    /// L5 slice E: the cluster total over fresh nodes, only when `available`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub count: Option<u64>,
    /// L5 slice E: `node`; players are attributed to the reporting node, never to a sector.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// L5 slice E: per-node counts, only when `available`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nodes: Option<Vec<AtlasPresenceNode>>,
}

impl AtlasPresence {
    fn unavailable() -> Self {
        Self {
            state: AtlasPresenceState::Unavailable,
            reason: "players-not-attributed-to-sector".into(),
            freshness: AtlasFreshness::unknown("presence", "no sector-attributed player source"),
            count: None,
            scope: None,
            nodes: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AtlasSimSpeed {
    pub value: Option<f64>,
    pub unit: String,
    /// Always `host`; sim speed is not copied onto a sector.
    pub scope: String,
    pub freshness: AtlasFreshness,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AtlasHost {
    /// Stable host/node ID from the plan or telemetry source.
    pub id: String,
    /// Present only when the host is part of the loaded topology.
    pub node_index: Option<u8>,
    pub name: Option<String>,
    pub sim_speed: AtlasSimSpeed,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AtlasHostTelemetry {
    pub host_id: String,
    pub name: Option<String>,
    pub sim_speed: Option<f64>,
    pub observed_at_unix_ms: Option<u64>,
    pub stale_after_ms: u64,
    pub source: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum AtlasGateDirection {
    OneWay,
    TwoWay,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AtlasGateEndpoint {
    pub world: String,
    pub sector: String,
    pub anchor: [f64; 3],
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AtlasGate {
    pub id: String,
    pub source: AtlasGateEndpoint,
    pub destination: AtlasGateEndpoint,
    pub direction: AtlasGateDirection,
    pub sync_group: String,
    pub freshness: AtlasFreshness,
    /// `fixture` until the Controller loads a gate registry.
    pub provenance: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AtlasGates {
    pub items: Vec<AtlasGate>,
    pub freshness: AtlasFreshness,
}

impl AtlasGates {
    fn absent() -> Self {
        Self {
            items: Vec::new(),
            freshness: AtlasFreshness::absent(
                "gate-registry",
                "no gate registry is loaded by the Controller",
            ),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AtlasTopology {
    pub revision: Option<u64>,
    pub source: String,
    pub freshness: AtlasFreshness,
    pub world: AtlasWorld,
    pub root_node: Option<String>,
    pub root_sector: Option<String>,
    pub sectors: Vec<AtlasSector>,
    pub bodies: Vec<AtlasBody>,
    pub general_sector: Option<AtlasGeneralSector>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AtlasBody {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub center: [f64; 3],
    pub radius: f64,
    pub definition: Option<String>,
    pub seed: Option<i64>,
    pub sector_id: Option<String>,
}

impl AtlasTopology {
    fn empty() -> Self {
        Self {
            revision: None,
            source: "compiled-map".into(),
            freshness: AtlasFreshness::empty("compiled-map", "no compiled sector map is loaded"),
            world: AtlasWorld::empty(),
            root_node: None,
            root_sector: None,
            sectors: Vec::new(),
            bodies: Vec::new(),
            general_sector: None,
        }
    }

    fn from_map(map: &CompiledMap) -> Self {
        let sectors = map
            .sectors
            .iter()
            .map(|sector| {
                let mut geometry = AtlasGeometry::from(&sector.shape);
                geometry.center = sector.center;
                AtlasSector {
                    id: sector.id.clone(),
                    name: sector.name.clone(),
                    role: sector.role.into(),
                    owner: sector.owner.clone(),
                    node_index: sector.node_index,
                    parent: sector.parent.clone(),
                    depth: sector.depth,
                    geometry,
                }
            })
            .collect();
        let general_sector = map
            .general_sector
            .as_ref()
            .map(|general| AtlasGeneralSector {
                id: general.id.clone(),
                name: general.name.clone(),
                role: "general".into(),
                owner: general.owner.clone(),
                node_index: general.node_index,
                world: general.world.clone(),
            });
        Self {
            revision: Some(map.revision),
            source: "compiled-map".into(),
            freshness: AtlasFreshness::fresh("compiled-map"),
            world: AtlasWorld::from_map(map),
            root_node: Some(map.root_node.clone()),
            root_sector: Some(map.root_sector.clone()),
            sectors,
            bodies: map
                .bodies
                .iter()
                .map(|body| AtlasBody {
                    id: body.id.clone(),
                    name: body.name.clone(),
                    kind: body.kind.clone(),
                    center: body.center,
                    radius: body.radius,
                    definition: body.definition.clone(),
                    seed: body.seed,
                    sector_id: map.route(body.center).map(|route| route.sector_id),
                })
                .collect(),
            general_sector,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AtlasRelayEndpointHealth {
    pub id: String,
    pub host_id: String,
    pub scope: String,
    pub state: String,
    pub last_seen_unix_ms: Option<u64>,
    pub freshness: AtlasFreshness,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AtlasRelayLinkHealth {
    pub source_endpoint: String,
    pub destination_endpoint: String,
    pub state: String,
    pub last_seen_unix_ms: Option<u64>,
    pub freshness: AtlasFreshness,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AtlasRelayExtension {
    pub name: String,
    pub version: u32,
    pub status: String,
    pub fields: Vec<String>,
    pub excludes: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AtlasRelayHealth {
    pub state: String,
    pub reason: String,
    /// Empty until a real relay-health source is implemented.
    pub endpoints: Vec<AtlasRelayEndpointHealth>,
    pub links: Vec<AtlasRelayLinkHealth>,
    pub freshness: AtlasFreshness,
    pub privacy: String,
    pub extension: AtlasRelayExtension,
}

impl AtlasRelayHealth {
    fn unavailable() -> Self {
        Self {
            state: "unavailable".into(),
            reason: "no-relay-health-source".into(),
            endpoints: Vec::new(),
            links: Vec::new(),
            freshness: AtlasFreshness::absent("relay-health", "relay health is not collected"),
            privacy: "no-message-content".into(),
            extension: AtlasRelayExtension {
                name: "relay-health".into(),
                version: 1,
                status: "reserved".into(),
                fields: vec![
                    "endpointId".into(),
                    "hostId".into(),
                    "scope".into(),
                    "lastSeenUnixMs".into(),
                    "freshness".into(),
                    "state".into(),
                ],
                excludes: vec![
                    "message".into(),
                    "body".into(),
                    "ciphertext".into(),
                    "privateKey".into(),
                ],
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AtlasSnapshot {
    pub schema_version: u32,
    pub topology: AtlasTopology,
    pub hosts: Vec<AtlasHost>,
    pub gates: AtlasGates,
    pub presence: AtlasPresence,
    pub relay_health: AtlasRelayHealth,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lobby: Option<AtlasLobby>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lobby_sun: Option<AtlasSun>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sun: Option<AtlasSun>,
    pub sun_tracking: bool,
}

/// Independent presentation metadata. A lobby never participates in sector
/// routing or joins a live synchronization group through this contract.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AtlasLobby {
    pub world_id: String,
    pub name: String,
    pub host: Option<String>,
    pub description: Option<String>,
    pub setting: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AtlasSun {
    pub world_id: String,
    pub observed_at_unix_ms: u64,
    pub direction: [f64; 3],
}

impl AtlasSun {
    pub fn valid_for(&self, world: Option<&str>) -> bool {
        let length_sq: f64 = self
            .direction
            .iter()
            .map(|component| component * component)
            .sum();
        world == Some(self.world_id.as_str())
            && self.observed_at_unix_ms > 0
            && (0.99..=1.01).contains(&length_sq)
    }
}

impl AtlasSnapshot {
    /// Build the projection from the Controller's current map. A missing map is
    /// an explicit empty topology, not an invented sector.
    pub fn from_map(map: Option<&CompiledMap>) -> Self {
        let topology = map
            .map(AtlasTopology::from_map)
            .unwrap_or_else(AtlasTopology::empty);
        let hosts = map
            .map(|map| {
                map.nodes
                    .iter()
                    .map(|node| AtlasHost {
                        id: node.id.clone(),
                        node_index: Some(node.index),
                        name: None,
                        sim_speed: AtlasSimSpeed {
                            value: None,
                            unit: "ratio".into(),
                            scope: "host".into(),
                            freshness: AtlasFreshness::absent(
                                "host-telemetry",
                                "no sim-speed reading for this host",
                            ),
                        },
                    })
                    .collect()
            })
            .unwrap_or_default();
        Self {
            schema_version: ATLAS_SCHEMA_VERSION,
            topology,
            hosts,
            gates: AtlasGates::absent(),
            presence: AtlasPresence::unavailable(),
            relay_health: AtlasRelayHealth::unavailable(),
            lobby: None,
            lobby_sun: None,
            sun: None,
            sun_tracking: false,
        }
    }

    /// Attach host-scoped telemetry. A host absent from the topology can still
    /// be shown as a host; it never creates or changes a sector owner.
    pub fn with_hosts(mut self, telemetry: &[AtlasHostTelemetry], now_unix_ms: u64) -> Self {
        let mut by_id: BTreeMap<String, AtlasHostTelemetry> = BTreeMap::new();
        for reading in telemetry {
            by_id.insert(reading.host_id.clone(), reading.clone());
        }
        let known: BTreeSet<String> = self.hosts.iter().map(|host| host.id.clone()).collect();
        for host in &mut self.hosts {
            if let Some(reading) = by_id.get(&host.id) {
                apply_host_reading(host, reading, now_unix_ms);
            }
        }
        for (host_id, reading) in by_id {
            if known.contains(&host_id) {
                continue;
            }
            let host = AtlasHost {
                id: host_id,
                node_index: None,
                name: reading.name.clone(),
                sim_speed: AtlasSimSpeed {
                    value: None,
                    unit: "ratio".into(),
                    scope: "host".into(),
                    freshness: AtlasFreshness::absent(
                        "host-telemetry",
                        "no sim-speed reading for this host",
                    ),
                },
            };
            let mut host = host;
            apply_host_reading(&mut host, &reading, now_unix_ms);
            self.hosts.push(host);
        }
        self.hosts.sort_by(|left, right| left.id.cmp(&right.id));
        self
    }

    /// Apply a labelled fixture or future registry input to the map's world.
    /// It is ignored for a legacy flat map, which has no stable world identity.
    pub fn with_world_meta(mut self, meta: AtlasWorldMeta) -> Self {
        if self.topology.world.id.is_some() {
            self.topology.world.sync_mode = meta.sync_mode.into();
            self.topology.world.sync_group = meta.sync_group.map(|group| group.as_str().to_owned());
            self.topology.world.sync_mode_source = meta.source;
        }
        self
    }

    pub fn with_gates(mut self, items: Vec<AtlasGate>, freshness: AtlasFreshness) -> Self {
        self.gates = AtlasGates { items, freshness };
        self
    }
}

fn apply_host_reading(host: &mut AtlasHost, reading: &AtlasHostTelemetry, now_unix_ms: u64) {
    host.name = reading.name.clone();
    host.sim_speed = AtlasSimSpeed {
        value: reading.sim_speed,
        unit: "ratio".into(),
        scope: "host".into(),
        freshness: if reading.sim_speed.is_some() {
            AtlasFreshness::at(
                reading.source.clone(),
                reading.observed_at_unix_ms,
                now_unix_ms,
                reading.stale_after_ms,
            )
        } else {
            AtlasFreshness::unknown(
                reading.source.clone(),
                "telemetry source has no sim-speed value",
            )
        },
    };
}

impl AtlasGate {
    /// Project an F14 policy gate. No gate registry is loaded by the Controller
    /// yet; callers must label fixture input and provide its freshness.
    pub fn from_world_gate(
        gate: &WorldGate,
        freshness: AtlasFreshness,
        provenance: impl Into<String>,
    ) -> Self {
        Self {
            id: gate.id.clone(),
            source: AtlasGateEndpoint {
                world: gate.source.world.as_str().into(),
                sector: gate.source.sector.clone(),
                anchor: gate.source.anchor,
            },
            destination: AtlasGateEndpoint {
                world: gate.destination.world.as_str().into(),
                sector: gate.destination.sector.clone(),
                anchor: gate.destination.anchor,
            },
            direction: match gate.direction {
                GateDirection::OneWay => AtlasGateDirection::OneWay,
                GateDirection::TwoWay => AtlasGateDirection::TwoWay,
            },
            sync_group: gate.sync_group.as_str().into(),
            freshness,
            provenance: provenance.into(),
        }
    }
}
