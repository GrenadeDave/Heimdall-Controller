use heimdall_controller::atlas::{
    ATLAS_SCHEMA_VERSION, AtlasFreshness, AtlasFreshnessState, AtlasGate, AtlasGateDirection,
    AtlasHostTelemetry, AtlasPresenceState, AtlasSectorRole, AtlasSnapshot, AtlasSun,
    AtlasSyncMode, AtlasWorldIdentity, AtlasWorldMeta,
};
use heimdall_sector::{
    GateDirection, GateEndpoint, SyncGroupId, SyncMode, WorldGate, WorldId, compile_json,
};
use serde_json::{Value, json};
use std::collections::BTreeSet;

fn body() -> Value {
    json!({
        "id": "earth",
        "kind": "planet",
        "name": "Earth",
        "position": [0.0, 0.0, 0.0],
        "radius": 5.0,
        "definition": "EarthLike",
        "seed": 127
    })
}

#[test]
fn sun_readings_require_a_matching_world_and_normalized_direction() {
    let reading = AtlasSun {
        world_id: "lobby".into(),
        observed_at_unix_ms: 123,
        direction: [0.6, 0.0, 0.8],
    };
    assert!(reading.valid_for(Some("lobby")));
    assert!(!reading.valid_for(Some("sol")));
    assert!(
        !AtlasSun {
            direction: [2.0, 0.0, 0.0],
            ..reading
        }
        .valid_for(Some("lobby"))
    );
}

#[test]
fn atlas_uses_placed_body_size_and_seed_instead_of_sector_radius() {
    let compiled = compile_json(&flat_plan("Space"), 7).unwrap();
    let snapshot = AtlasSnapshot::from_map(Some(&compiled.map));
    let body = &snapshot.topology.bodies[0];
    assert_eq!(body.radius, 5_000.);
    assert_eq!(body.seed, Some(127));
    assert_eq!(body.definition.as_deref(), Some("EarthLike"));
    assert_eq!(body.sector_id.as_deref(), Some("root"));
}

fn flat_plan(revision_name: &str) -> String {
    json!({
        "schemaVersion": 1,
        "units": "km",
        "host": { "nodeId": "node-a" },
        "universe": {
            "bodies": [body()],
            "sectors": [
                {
                    "id": "root",
                    "kind": "sphere",
                    "name": revision_name,
                    "owner": "node-a",
                    "position": [0.0, 0.0, 0.0],
                    "radius": 200.0
                },
                {
                    "id": "far",
                    "kind": "box",
                    "name": "Far",
                    "owner": "node-b",
                    "position": [1000.0, 0.0, 0.0],
                    "size": [20.0, 20.0, 20.0]
                }
            ]
        }
    })
    .to_string()
}

fn nested_plan() -> String {
    json!({
        "schemaVersion": 2,
        "units": "km",
        "world": { "id": "sol", "name": "Sol" },
        "host": { "nodeId": "node-a" },
        "universe": {
            "bodies": [body()],
            "sectors": [
                {
                    "id": "root",
                    "kind": "sphere",
                    "role": "space",
                    "name": "Sol Space",
                    "owner": "node-a",
                    "position": [0.0, 0.0, 0.0],
                    "radius": 200.0,
                    "world": "sol"
                },
                {
                    "id": "planet",
                    "kind": "sphere",
                    "role": "planet",
                    "name": "Earth Planet",
                    "owner": "node-b",
                    "parent": "root",
                    "position": [0.0, 0.0, 0.0],
                    "radius": 50.0,
                    "world": "sol"
                },
                {
                    "id": "local",
                    "kind": "sphere",
                    "role": "space",
                    "name": "Earth Local Space",
                    "owner": "node-c",
                    "parent": "planet",
                    "position": [0.0, 0.0, 0.0],
                    "radius": 20.0,
                    "world": "sol"
                }
            ],
            "generalSector": {
                "id": "general",
                "name": "Sol General Sector",
                "owner": "node-g",
                "world": "sol"
            }
        }
    })
    .to_string()
}

fn standalone_plan() -> String {
    json!({
        "schemaVersion": 2,
        "units": "km",
        "world": { "id": "andromeda", "name": "Andromeda" },
        "host": { "nodeId": "node-c" },
        "universe": {
            "bodies": [body()],
            "sectors": [{
                "id": "andromeda-space",
                "kind": "sphere",
                "role": "space",
                "name": "Andromeda Space",
                "owner": "node-c",
                "position": [0.0, 0.0, 0.0],
                "radius": 100.0,
                "world": "andromeda"
            }]
        }
    })
    .to_string()
}

fn fixture_gate() -> WorldGate {
    WorldGate {
        id: "andromeda-sol-gate".into(),
        source: GateEndpoint {
            world: WorldId::new("andromeda").unwrap(),
            sector: "andromeda-space".into(),
            anchor: [0.0, 0.0, 0.0],
        },
        destination: GateEndpoint {
            world: WorldId::new("sol").unwrap(),
            sector: "sol-space".into(),
            anchor: [0.0, 0.0, 0.0],
        },
        direction: GateDirection::OneWay,
        sync_group: SyncGroupId::new("fixture-link").unwrap(),
        arrival_radius: 10_000.0,
        allowed_principals: BTreeSet::new(),
    }
}

#[test]
fn legacy_flat_map_has_an_unknown_world_and_no_hierarchy() {
    let compiled = compile_json(&flat_plan("Root"), 11).expect("legacy flat map");
    let atlas = AtlasSnapshot::from_map(Some(&compiled.map));

    assert_eq!(atlas.schema_version, ATLAS_SCHEMA_VERSION);
    assert_eq!(atlas.topology.revision, Some(11));
    assert_eq!(atlas.topology.source, "compiled-map");
    assert_eq!(atlas.topology.freshness.state, AtlasFreshnessState::Fresh);
    assert_eq!(atlas.topology.world.identity, AtlasWorldIdentity::Unknown);
    assert_eq!(atlas.topology.world.id, None);
    assert_eq!(atlas.topology.world.sync_mode, AtlasSyncMode::Unknown);
    assert_eq!(atlas.topology.root_node.as_deref(), Some("node-a"));
    assert_eq!(atlas.topology.general_sector, None);
    assert_eq!(atlas.topology.sectors.len(), 2);
    let root = atlas
        .topology
        .sectors
        .iter()
        .find(|sector| sector.id == "root")
        .expect("root sector");
    assert_eq!(root.name, "Root");
    assert_eq!(root.parent, None);
    assert_eq!(root.depth, 0);
    assert_eq!(root.role, AtlasSectorRole::Space);
    assert_eq!(root.owner, "node-a");
    assert_eq!(
        atlas
            .hosts
            .iter()
            .map(|host| host.id.as_str())
            .collect::<Vec<_>>(),
        vec!["node-a", "node-b"]
    );
}

#[test]
fn nested_space_exposes_parents_roles_and_the_general_sector() {
    let compiled = compile_json(&nested_plan(), 7).expect("nested map");
    let atlas = AtlasSnapshot::from_map(Some(&compiled.map));
    let sector = |id: &str| {
        atlas
            .topology
            .sectors
            .iter()
            .find(|sector| sector.id == id)
            .expect("projected sector")
    };

    assert_eq!(atlas.topology.world.id.as_deref(), Some("sol"));
    assert_eq!(atlas.topology.world.name.as_deref(), Some("Sol"));
    assert_eq!(atlas.topology.world.identity, AtlasWorldIdentity::Known);
    assert_eq!(sector("root").role, AtlasSectorRole::Space);
    assert_eq!(sector("planet").role, AtlasSectorRole::Planet);
    assert_eq!(sector("local").role, AtlasSectorRole::Space);
    assert_eq!(sector("planet").parent.as_deref(), Some("root"));
    assert_eq!(sector("local").parent.as_deref(), Some("planet"));
    assert_eq!(sector("local").depth, 2);
    assert_eq!(sector("local").name, "Earth Local Space");
    assert_eq!(
        sector("local").geometry.radius,
        Some(20_000.0),
        "Atlas geometry is metres"
    );
    let general = atlas.topology.general_sector.as_ref().expect("general");
    assert_eq!(general.id, "general");
    assert_eq!(general.role, "general");
    assert_eq!(general.owner, "node-g");
    assert!(atlas.hosts.iter().any(|host| host.id == "node-g"));
}

#[test]
fn standalone_world_uses_labelled_fixture_sync_mode_and_gate_destination() {
    let compiled = compile_json(&standalone_plan(), 3).expect("standalone map");
    let atlas = AtlasSnapshot::from_map(Some(&compiled.map))
        .with_world_meta(AtlasWorldMeta {
            sync_mode: SyncMode::Isolated,
            sync_group: None,
            source: "fixture".into(),
        })
        .with_gates(
            vec![AtlasGate::from_world_gate(
                &fixture_gate(),
                AtlasFreshness::fresh("fixture"),
                "fixture",
            )],
            AtlasFreshness::fresh("fixture"),
        );

    assert_eq!(atlas.topology.world.id.as_deref(), Some("andromeda"));
    assert_eq!(atlas.topology.world.sync_mode, AtlasSyncMode::Isolated);
    assert_eq!(atlas.topology.world.sync_mode_source, "fixture");
    assert_eq!(atlas.gates.items.len(), 1);
    let gate = &atlas.gates.items[0];
    assert_eq!(gate.direction, AtlasGateDirection::OneWay);
    assert_eq!(gate.source.world, "andromeda");
    assert_eq!(gate.source.sector, "andromeda-space");
    assert_eq!(gate.destination.world, "sol");
    assert_eq!(gate.destination.sector, "sol-space");
    assert_eq!(gate.provenance, "fixture");
}

#[test]
fn absent_telemetry_and_empty_sources_are_explicit() {
    let compiled = compile_json(&flat_plan("Root"), 11).expect("legacy flat map");
    let atlas = AtlasSnapshot::from_map(Some(&compiled.map));

    assert_eq!(atlas.presence.state, AtlasPresenceState::Unavailable);
    assert_eq!(atlas.presence.reason, "players-not-attributed-to-sector");
    assert_eq!(atlas.topology.sectors[0].role, AtlasSectorRole::Space);
    for host in &atlas.hosts {
        assert_eq!(host.sim_speed.value, None);
        assert_eq!(host.sim_speed.scope, "host");
        assert_eq!(host.sim_speed.freshness.state, AtlasFreshnessState::Absent);
    }
    assert_eq!(atlas.gates.freshness.state, AtlasFreshnessState::Absent);
    assert_eq!(atlas.relay_health.state, "unavailable");
    assert_eq!(atlas.relay_health.links.len(), 0);

    let json: Value = serde_json::to_value(&atlas).expect("Atlas serializes");
    assert!(json["topology"]["sectors"][0].get("players").is_none());
    assert!(json["topology"]["sectors"][0].get("simSpeed").is_none());
    assert_eq!(json["hosts"][0]["simSpeed"]["scope"], "host");
    assert!(json["hosts"][0]["simSpeed"]["value"].is_null());
    assert_eq!(
        json["presence"]["reason"],
        "players-not-attributed-to-sector"
    );
    assert_eq!(json["relayHealth"]["privacy"], "no-message-content");
    assert_eq!(json["relayHealth"]["extension"]["status"], "reserved");
}

#[test]
fn stale_telemetry_stays_host_scoped_and_does_not_fill_sector_counts() {
    let compiled = compile_json(&flat_plan("Root"), 11).expect("legacy flat map");
    let atlas = AtlasSnapshot::from_map(Some(&compiled.map)).with_hosts(
        &[AtlasHostTelemetry {
            host_id: "node-a".into(),
            name: Some("Alpha".into()),
            sim_speed: Some(0.93),
            observed_at_unix_ms: Some(1_000),
            stale_after_ms: 5_000,
            source: "fixture".into(),
        }],
        10_000,
    );

    let host = atlas
        .hosts
        .iter()
        .find(|host| host.id == "node-a")
        .expect("node-a");
    assert_eq!(host.name.as_deref(), Some("Alpha"));
    assert_eq!(host.sim_speed.value, Some(0.93));
    assert_eq!(host.sim_speed.scope, "host");
    assert_eq!(host.sim_speed.freshness.state, AtlasFreshnessState::Stale);
    assert_eq!(host.sim_speed.freshness.age_ms, Some(9_000));
    assert_eq!(atlas.presence.state, AtlasPresenceState::Unavailable);

    let json: Value = serde_json::to_value(&atlas).expect("Atlas serializes");
    assert!(json["topology"]["sectors"][0].get("players").is_none());
    assert!(json["topology"]["sectors"][0].get("simSpeed").is_none());
    assert_eq!(json["hosts"][0]["id"], "node-a");
    assert_eq!(json["hosts"][0]["simSpeed"]["freshness"]["state"], "stale");
}

#[test]
fn no_map_is_an_explicit_empty_topology() {
    let atlas = AtlasSnapshot::from_map(None);
    assert_eq!(atlas.topology.freshness.state, AtlasFreshnessState::Empty);
    assert_eq!(atlas.topology.revision, None);
    assert!(atlas.topology.sectors.is_empty());
    assert!(atlas.hosts.is_empty());
    assert!(atlas.topology.general_sector.is_none());
    assert_eq!(atlas.presence.state, AtlasPresenceState::Unavailable);
    assert_eq!(
        serde_json::to_value(&atlas)
            .unwrap()
            .pointer("/topology/freshness/state")
            .and_then(Value::as_str),
        Some("empty")
    );
}

#[test]
fn revision_changes_are_projected_without_reusing_a_previous_revision() {
    let first = compile_json(&flat_plan("First"), 7).expect("first map");
    let second = compile_json(&flat_plan("Second"), 8).expect("second map");
    let first_atlas = AtlasSnapshot::from_map(Some(&first.map));
    let second_atlas = AtlasSnapshot::from_map(Some(&second.map));

    assert_eq!(first_atlas.topology.revision, Some(7));
    assert_eq!(second_atlas.topology.revision, Some(8));
    assert_eq!(
        first_atlas
            .topology
            .sectors
            .iter()
            .find(|sector| sector.id == "root")
            .expect("first root")
            .name,
        "First"
    );
    assert_eq!(
        second_atlas
            .topology
            .sectors
            .iter()
            .find(|sector| sector.id == "root")
            .expect("second root")
            .name,
        "Second"
    );
    assert_eq!(
        first_atlas.topology.freshness.state,
        AtlasFreshnessState::Fresh
    );
    assert_eq!(
        second_atlas.topology.freshness.state,
        AtlasFreshnessState::Fresh
    );
}
