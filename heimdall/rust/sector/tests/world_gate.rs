use heimdall_sector::{
    AdmissionRefusal, GateDirection, GateEndpoint, HandoffKind, NodeState, SyncGroup, SyncGroupId,
    SyncMode, WorldDefinition, WorldFrames, WorldGate, WorldGateContext, WorldGateRefusal,
    WorldGateRequest, WorldId, WorldRegistry, WorldReservationBook, WorldRevisions, compile_json,
};
use serde_json::json;
use std::collections::BTreeSet;

fn sol_map() -> heimdall_sector::CompiledMap {
    let plan = json!({
        "schemaVersion": 2,
        "units": "km",
        "world": { "id": "sol", "name": "Sol" },
        "host": { "nodeId": "node-a" },
        "universe": {
            "bodies": [{
                "id": "earth",
                "kind": "planet",
                "name": "Earth",
                "position": [0.0, 0.0, 0.0],
                "radius": 5.0
            }],
            "sectors": [{
                "id": "sol-space",
                "kind": "sphere",
                "role": "space",
                "name": "Sol Space",
                "owner": "node-a",
                "position": [0.0, 0.0, 0.0],
                "radius": 200.0,
                "world": "sol"
            }]
        }
    })
    .to_string();
    compile_json(&plan, 7).expect("valid Sol map").map
}

fn andromeda_map() -> heimdall_sector::CompiledMap {
    let plan = json!({
        "schemaVersion": 2,
        "units": "km",
        "world": { "id": "andromeda", "name": "Andromeda" },
        "host": { "nodeId": "node-c" },
        "universe": {
            "bodies": [{
                "id": "andromeda-world",
                "kind": "planet",
                "name": "Andromeda World",
                "position": [0.0, 0.0, 0.0],
                "radius": 5.0
            }],
            "sectors": [
                {
                    "id": "andromeda-space",
                    "kind": "sphere",
                    "role": "space",
                    "name": "Andromeda Space",
                    "owner": "node-c",
                    "position": [0.0, 0.0, 0.0],
                    "radius": 100.0,
                    "world": "andromeda"
                },
                {
                    "id": "andromeda-arrival",
                    "kind": "sphere",
                    "role": "space",
                    "name": "Andromeda Arrival",
                    "owner": "node-d",
                    "parent": "andromeda-space",
                    "position": [0.0, 0.0, 0.0],
                    "radius": 20.0,
                    "world": "andromeda"
                }
            ]
        }
    })
    .to_string();
    compile_json(&plan, 3).expect("valid Andromeda map").map
}

fn world(id: &str, group: &str, mode: SyncMode) -> WorldDefinition {
    WorldDefinition {
        id: WorldId::new(id).unwrap(),
        name: id.into(),
        sync_group: Some(SyncGroupId::new(group).unwrap()),
        sync_mode: mode,
    }
}

fn setup() -> (
    WorldRegistry,
    heimdall_sector::CompiledMap,
    heimdall_sector::CompiledMap,
) {
    let group = SyncGroup {
        id: SyncGroupId::new("live-link").unwrap(),
        members: BTreeSet::from([
            WorldId::new("sol").unwrap(),
            WorldId::new("andromeda").unwrap(),
        ]),
    };
    let registry = WorldRegistry::new(
        [
            world("sol", "live-link", SyncMode::LiveSync),
            world("andromeda", "live-link", SyncMode::LiveSync),
        ],
        [group],
    )
    .expect("valid sync group");
    (registry, sol_map(), andromeda_map())
}

fn frames<'a>(
    registry: &'a WorldRegistry,
    sol: &'a heimdall_sector::CompiledMap,
    andromeda: &'a heimdall_sector::CompiledMap,
) -> WorldFrames<'a> {
    WorldFrames {
        registry,
        source: sol,
        destination: andromeda,
    }
}

fn gate() -> WorldGate {
    WorldGate {
        id: "sol-andromeda-gate".into(),
        source: GateEndpoint {
            world: WorldId::new("sol").unwrap(),
            sector: "sol-space".into(),
            anchor: [0.0, 0.0, 0.0],
        },
        destination: GateEndpoint {
            world: WorldId::new("andromeda").unwrap(),
            sector: "andromeda-arrival".into(),
            anchor: [0.0, 0.0, 0.0],
        },
        direction: GateDirection::OneWay,
        sync_group: SyncGroupId::new("live-link").unwrap(),
        arrival_radius: 10_000.0,
        allowed_principals: BTreeSet::from(["player-1".to_string()]),
    }
}

fn request(id: u64) -> WorldGateRequest {
    WorldGateRequest {
        request_id: id,
        gate_id: "sol-andromeda-gate".into(),
        principal: "player-1".into(),
        source_world: WorldId::new("sol").unwrap(),
        source_point: [1_000.0, 0.0, 0.0],
        destination_world: WorldId::new("andromeda").unwrap(),
        arrival: [1_000.0, 0.0, 0.0],
        radius: 100.0,
        ttl: 10,
        handoff: HandoffKind::Player,
    }
}

fn node(id: &str, online: bool, draining: bool) -> NodeState {
    NodeState {
        id: id.into(),
        online,
        draining,
        capacity: 10,
        active: 0,
        build: "26815074".into(),
        content: [7; 32],
    }
}

fn make_context<'a>(
    sol: &heimdall_sector::CompiledMap,
    andromeda: &heimdall_sector::CompiledMap,
    source_nodes: &'a [NodeState],
    destination_nodes: &'a [NodeState],
) -> WorldGateContext<'a> {
    WorldGateContext {
        source_revision: sol.revision,
        destination_revision: andromeda.revision,
        source_nodes,
        destination_nodes,
        required_build: "26815074",
        required_content: [7; 32],
    }
}

#[test]
fn admits_a_player_from_sol_into_an_explicit_andromeda_arrival() {
    let (registry, sol, andromeda) = setup();
    let frames = frames(&registry, &sol, &andromeda);
    let source_nodes = [node("node-a", true, false)];
    let destination_nodes = [node("node-d", true, false)];
    let context = make_context(&sol, &andromeda, &source_nodes, &destination_nodes);
    let mut book = WorldReservationBook::new(4);
    let mut explicit_arrival = request(1);
    explicit_arrival.arrival = [5_000.0, 0.0, 0.0];

    let admitted = book
        .admit(frames, &gate(), explicit_arrival, 100, context)
        .expect("valid cross-world gate");

    assert_eq!(admitted.reservation.source_world.as_str(), "sol");
    assert_eq!(admitted.reservation.source_sector, "sol-space");
    assert_eq!(admitted.reservation.destination_world.as_str(), "andromeda");
    assert_eq!(admitted.reservation.destination_sector, "andromeda-arrival");
    assert_eq!(admitted.reservation.arrival, [5_000.0, 0.0, 0.0]);
    assert_eq!(admitted.reservation.handoff, HandoffKind::Player);
    assert_eq!(admitted.source_route.sector_id, "sol-space");
    assert_eq!(admitted.destination_admission.node, "node-d");
    assert_eq!(
        admitted.destination_admission.route.sector_id,
        "andromeda-arrival"
    );
    assert_eq!(book.active(100).len(), 1);
}

#[test]
fn rejects_a_reverse_trigger_at_a_one_way_gate() {
    let (registry, sol, andromeda) = setup();
    let frames = frames(&registry, &sol, &andromeda);
    let source_nodes = [node("node-d", true, false)];
    let destination_nodes = [node("node-a", true, false)];
    let context = make_context(&sol, &andromeda, &source_nodes, &destination_nodes);
    let mut book = WorldReservationBook::new(4);
    let mut reverse = request(1);
    reverse.source_world = WorldId::new("andromeda").unwrap();
    reverse.source_point = [1_000.0, 0.0, 0.0];
    reverse.destination_world = WorldId::new("sol").unwrap();
    reverse.arrival = [1_000.0, 0.0, 0.0];

    assert_eq!(
        book.admit(frames, &gate(), reverse, 100, context)
            .expect_err("one-way gate must reject reverse travel"),
        WorldGateRefusal::WrongDirection
    );
    assert!(book.reservations().is_empty());
}

#[test]
fn a_two_way_gate_accepts_the_reverse_direction() {
    let (registry, sol, andromeda) = setup();
    let frames = frames(&registry, &sol, &andromeda);
    let source_nodes = [node("node-d", true, false)];
    let destination_nodes = [node("node-a", true, false)];
    let context = make_context(&andromeda, &sol, &source_nodes, &destination_nodes);
    let mut two_way = gate();
    two_way.direction = GateDirection::TwoWay;
    let mut reverse = request(1);
    reverse.source_world = WorldId::new("andromeda").unwrap();
    reverse.destination_world = WorldId::new("sol").unwrap();
    reverse.source_point = [1_000.0, 0.0, 0.0];
    reverse.arrival = [1_000.0, 0.0, 0.0];
    let mut book = WorldReservationBook::new(4);

    let admitted = book
        .admit(frames, &two_way, reverse, 100, context)
        .expect("two-way reverse travel");
    assert_eq!(admitted.reservation.source_world.as_str(), "andromeda");
    assert_eq!(admitted.reservation.destination_world.as_str(), "sol");
    assert_eq!(admitted.reservation.source_sector, "andromeda-arrival");
    assert_eq!(admitted.reservation.destination_sector, "sol-space");
}

#[test]
fn rejects_permission_source_and_destination_readiness_failures() {
    let (registry, sol, andromeda) = setup();
    let frames = frames(&registry, &sol, &andromeda);
    let source_nodes = [node("node-a", true, false)];
    let destination_nodes = [node("node-d", true, false)];
    let context = make_context(&sol, &andromeda, &source_nodes, &destination_nodes);
    let mut book = WorldReservationBook::new(4);

    let mut denied = request(1);
    denied.principal = "player-2".into();
    assert_eq!(
        book.admit(frames, &gate(), denied, 100, context)
            .expect_err("principal must be allowed"),
        WorldGateRefusal::PermissionDenied
    );

    let mut wrong_source = request(2);
    wrong_source.source_point = [500_000.0, 0.0, 0.0];
    assert_eq!(
        book.admit(frames, &gate(), wrong_source, 100, context)
            .expect_err("source point must route to the source endpoint"),
        WorldGateRefusal::WrongSourceSector
    );

    let offline_source = [node("node-a", false, false)];
    let source_context = make_context(&sol, &andromeda, &offline_source, &destination_nodes);
    assert_eq!(
        book.admit(frames, &gate(), request(3), 100, source_context)
            .expect_err("source node must be online"),
        WorldGateRefusal::SourceOffline
    );

    let offline_destination = [node("node-d", false, false)];
    let destination_context = make_context(&sol, &andromeda, &source_nodes, &offline_destination);
    assert_eq!(
        book.admit(frames, &gate(), request(4), 100, destination_context)
            .expect_err("destination node must be online"),
        WorldGateRefusal::DestinationAdmission(AdmissionRefusal::Offline)
    );
    assert!(book.reservations().is_empty());
}

#[test]
fn rejects_world_map_sync_group_and_live_sync_mismatches() {
    let (registry, sol, andromeda) = setup();
    let gate = gate();
    let wrong_map_frames = frames(&registry, &sol, &sol);
    assert_eq!(
        gate.validate(wrong_map_frames),
        Err(WorldGateRefusal::WorldMismatch)
    );

    let mut wrong_group = gate.clone();
    wrong_group.sync_group = SyncGroupId::new("missing-group").unwrap();
    assert_eq!(
        wrong_group.validate(frames(&registry, &sol, &andromeda)),
        Err(WorldGateRefusal::SyncGroupIneligible)
    );

    let snapshot_group = SyncGroup {
        id: SyncGroupId::new("live-link").unwrap(),
        members: BTreeSet::from([
            WorldId::new("sol").unwrap(),
            WorldId::new("andromeda").unwrap(),
        ]),
    };
    let snapshot_registry = WorldRegistry::new(
        [
            world("sol", "live-link", SyncMode::LiveSync),
            world("andromeda", "live-link", SyncMode::StartupSnapshot),
        ],
        [snapshot_group],
    )
    .expect("snapshot membership is structurally valid");
    assert_eq!(
        gate.validate(frames(&snapshot_registry, &sol, &andromeda)),
        Err(WorldGateRefusal::WorldNotLiveSynced)
    );
}

#[test]
fn rejects_stale_revisions_and_bad_arrival_coordinates() {
    let (registry, sol, andromeda) = setup();
    let frames = frames(&registry, &sol, &andromeda);
    let source_nodes = [node("node-a", true, false)];
    let destination_nodes = [node("node-d", true, false)];
    let mut context = make_context(&sol, &andromeda, &source_nodes, &destination_nodes);
    let mut book = WorldReservationBook::new(4);

    context.source_revision += 1;
    assert_eq!(
        book.admit(frames, &gate(), request(1), 100, context)
            .expect_err("source revision must match"),
        WorldGateRefusal::SourceTopologyChanged
    );
    context.source_revision -= 1;
    context.destination_revision += 1;
    assert_eq!(
        book.admit(frames, &gate(), request(1), 100, context)
            .expect_err("destination revision must match"),
        WorldGateRefusal::DestinationTopologyChanged
    );
    context.destination_revision -= 1;

    let mut outside = request(2);
    outside.arrival = [500_000.0, 0.0, 0.0];
    assert_eq!(
        book.admit(frames, &gate(), outside, 100, context)
            .expect_err("arrival must be in Andromeda"),
        WorldGateRefusal::ArrivalOutsideDestination
    );

    let mut routed_elsewhere = request(3);
    routed_elsewhere.arrival = [50_000.0, 0.0, 0.0];
    assert_eq!(
        book.admit(frames, &gate(), routed_elsewhere, 100, context)
            .expect_err("arrival must route to the destination endpoint"),
        WorldGateRefusal::ArrivalRoutedElsewhere
    );

    let mut too_large = request(4);
    too_large.arrival = [9_950.0, 0.0, 0.0];
    assert_eq!(
        book.admit(frames, &gate(), too_large, 100, context)
            .expect_err("arrival bubble must fit the gate radius"),
        WorldGateRefusal::ArrivalTooLarge
    );
    assert!(book.reservations().is_empty());
}

#[test]
fn rejects_grid_handoff_until_the_native_proof_exists() {
    let (registry, sol, andromeda) = setup();
    let frames = frames(&registry, &sol, &andromeda);
    let source_nodes = [node("node-a", true, false)];
    let destination_nodes = [node("node-d", true, false)];
    let context = make_context(&sol, &andromeda, &source_nodes, &destination_nodes);
    let mut book = WorldReservationBook::new(4);
    let mut grid = request(1);
    grid.handoff = HandoffKind::Grid;

    assert_eq!(
        book.admit(frames, &gate(), grid, 100, context)
            .expect_err("grid handoff has no native proof"),
        WorldGateRefusal::UnsupportedHandoff
    );
}

#[test]
fn duplicate_requests_and_destination_collisions_do_not_mutate_the_book() {
    let (registry, sol, andromeda) = setup();
    let frames = frames(&registry, &sol, &andromeda);
    let source_nodes = [node("node-a", true, false)];
    let destination_nodes = [node("node-d", true, false)];
    let context = make_context(&sol, &andromeda, &source_nodes, &destination_nodes);
    let mut book = WorldReservationBook::new(4);
    book.admit(frames, &gate(), request(1), 100, context)
        .expect("first reservation");

    let mut duplicate = request(1);
    duplicate.arrival = [2_000.0, 0.0, 0.0];
    assert_eq!(
        book.admit(frames, &gate(), duplicate, 100, context)
            .expect_err("request ID is an idempotency key"),
        WorldGateRefusal::DuplicateRequest
    );
    assert_eq!(book.reservations().len(), 1);

    let mut collision = request(2);
    collision.arrival = [1_050.0, 0.0, 0.0];
    assert_eq!(
        book.admit(frames, &gate(), collision, 100, context)
            .expect_err("destination bubbles overlap"),
        WorldGateRefusal::ArrivalOccupied
    );
    assert_eq!(book.reservations().len(), 1);

    let mut separate = request(3);
    separate.arrival = [5_000.0, 0.0, 0.0];
    book.admit(frames, &gate(), separate, 100, context)
        .expect("non-overlapping arrival");
    assert_eq!(book.active(100).len(), 2);
}

#[test]
fn an_accepted_reservation_restores_after_reopen_and_rejects_replay() {
    let (registry, sol, andromeda) = setup();
    let frames = frames(&registry, &sol, &andromeda);
    let source_nodes = [node("node-a", true, false)];
    let destination_nodes = [node("node-d", true, false)];
    let context = make_context(&sol, &andromeda, &source_nodes, &destination_nodes);
    let mut book = WorldReservationBook::new(4);
    book.admit(frames, &gate(), request(1), 100, context)
        .expect("accepted reservation");
    let snapshot = book.snapshot();
    let wire = serde_json::to_string(&snapshot).expect("snapshot serializes");
    let decoded: heimdall_sector::WorldReservationSnapshot =
        serde_json::from_str(&wire).expect("snapshot deserializes");
    assert_eq!(decoded.schema_version, 1);
    assert_eq!(decoded.reservations[0].arrival, [1_000.0, 0.0, 0.0]);
    drop(book);

    assert_eq!(
        WorldReservationBook::restore(
            frames,
            std::slice::from_ref(&gate()),
            decoded.clone(),
            100,
            WorldRevisions {
                source: sol.revision + 1,
                destination: andromeda.revision,
            },
        )
        .expect_err("a stale revision cannot restore"),
        WorldGateRefusal::InvalidSnapshot
    );

    let mut restored = WorldReservationBook::restore(
        frames,
        std::slice::from_ref(&gate()),
        decoded,
        100,
        WorldRevisions {
            source: sol.revision,
            destination: andromeda.revision,
        },
    )
    .expect("snapshot restores in a fresh book");
    assert_eq!(restored.reservations().len(), 1);
    assert_eq!(
        restored
            .admit(frames, &gate(), request(1), 100, context)
            .expect_err("a restored request cannot be replayed"),
        WorldGateRefusal::DuplicateRequest
    );
    assert_eq!(restored.reservations().len(), 1);
}
