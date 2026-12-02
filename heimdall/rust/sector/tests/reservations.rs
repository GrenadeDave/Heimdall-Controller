use heimdall_sector::{
    Gate, GateRefusal, GateRequest, ReservationBook, ReservationSnapshot, compile_json,
};
use serde_json::json;
use std::collections::BTreeSet;

fn topology() -> heimdall_sector::CompiledMap {
    let plan = json!({
        "schemaVersion": 1,
        "units": "km",
        "host": { "nodeId": "node-a" },
        "universe": {
            "bodies": [{
                "id": "earth",
                "kind": "planet",
                "name": "earth",
                "position": [0.0, 0.0, 0.0],
                "radius": 5.0
            }],
            "sectors": [
                {
                    "id": "root",
                    "kind": "sphere",
                    "name": "root",
                    "owner": "node-a",
                    "position": [0.0, 0.0, 0.0],
                    "radius": 20.0
                },
                {
                    "id": "destination",
                    "kind": "sphere",
                    "name": "destination",
                    "owner": "node-b",
                    "position": [100.0, 0.0, 0.0],
                    "radius": 20.0
                }
            ]
        }
    })
    .to_string();
    compile_json(&plan, 7).expect("valid reservation map").map
}

fn gate() -> Gate {
    Gate {
        id: "gate-1".into(),
        from_sector: "root".into(),
        to_sector: "destination".into(),
        source_anchor: [0.0, 0.0, 0.0],
        destination_anchor: [100_000.0, 0.0, 0.0],
        yaw_degrees: 90.0,
        arrival_radius: 5_000.0,
        allowed_principals: BTreeSet::from(["player-1".to_string()]),
    }
}

fn reserved_book(map: &heimdall_sector::CompiledMap, gate: &Gate) -> ReservationBook {
    let mut book = ReservationBook::new(4);
    book.reserve(
        map,
        gate,
        GateRequest {
            request_id: 1,
            principal: "player-1".into(),
            point: [1_000.0, 0.0, 0.0],
            radius: 100.0,
            ttl: 10,
        },
        100,
    )
    .expect("valid reservation");
    book
}

#[test]
fn snapshot_round_trips_through_json_and_restores_the_same_state() {
    let map = topology();
    let gate = gate();
    let book = reserved_book(&map, &gate);
    let encoded = serde_json::to_value(book.snapshot()).expect("snapshot serializes");
    assert_eq!(encoded["schemaVersion"], 1);
    assert_eq!(encoded["maxReservations"], 4);
    assert_eq!(encoded["reservations"][0]["requestId"], 1);

    let snapshot: ReservationSnapshot =
        serde_json::from_value(encoded).expect("snapshot deserializes");
    let restored =
        ReservationBook::restore(&map, &[gate], snapshot, 100).expect("valid snapshot restores");
    assert_eq!(restored.reservations(), book.reservations());
}

#[test]
fn restore_refuses_the_whole_snapshot_when_any_record_is_stale_or_invalid() {
    let map = topology();
    let gate = gate();
    let gates = std::slice::from_ref(&gate);
    let book = reserved_book(&map, &gate);
    let valid = book.snapshot();

    let mut wrong_version = valid.clone();
    wrong_version.schema_version = 2;
    assert_eq!(
        ReservationBook::restore(&map, gates, wrong_version, 100)
            .expect_err("unknown snapshot version must refuse"),
        GateRefusal::InvalidSnapshot
    );

    assert_eq!(
        ReservationBook::restore(&map, &[], valid.clone(), 100)
            .expect_err("a removed gate cannot restore a reservation"),
        GateRefusal::InvalidSnapshot
    );
    let expired = ReservationBook::restore(&map, gates, valid.clone(), 110)
        .expect("expired records are reclaimed, not fatal");
    assert!(expired.reservations().is_empty());

    let mut revoked = valid.clone();
    revoked.reservations[0].principal = "player-2".into();
    assert_eq!(
        ReservationBook::restore(&map, gates, revoked, 100)
            .expect_err("a revoked principal cannot restore"),
        GateRefusal::InvalidSnapshot
    );

    let mut duplicate = valid.clone();
    duplicate
        .reservations
        .push(duplicate.reservations[0].clone());
    assert_eq!(
        ReservationBook::restore(&map, gates, duplicate, 100)
            .expect_err("duplicate request IDs cannot restore"),
        GateRefusal::InvalidSnapshot
    );

    let mut overlapping = valid;
    let mut second = overlapping.reservations[0].clone();
    second.request_id = 2;
    overlapping.reservations.push(second);
    assert_eq!(
        ReservationBook::restore(&map, gates, overlapping, 100)
            .expect_err("overlapping arrivals cannot restore"),
        GateRefusal::InvalidSnapshot
    );
}
