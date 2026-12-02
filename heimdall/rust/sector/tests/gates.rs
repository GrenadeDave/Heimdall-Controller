use heimdall_sector::{
    AdmissionContext, AdmissionRefusal, Gate, GateAdmissionRefusal, GateRefusal, GateRequest,
    NodeState, ReservationBook, compile_json,
};
use serde_json::json;
use std::collections::BTreeSet;

fn topology(destination_radius: f64) -> heimdall_sector::CompiledMap {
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
                    "radius": destination_radius
                }
            ]
        }
    })
    .to_string();
    compile_json(&plan, 7).expect("valid gate map").map
}

fn gate(arrival_radius: f64) -> Gate {
    Gate {
        id: "gate-1".into(),
        from_sector: "root".into(),
        to_sector: "destination".into(),
        source_anchor: [0.0, 0.0, 0.0],
        destination_anchor: [100_000.0, 0.0, 0.0],
        yaw_degrees: 90.0,
        arrival_radius,
        allowed_principals: BTreeSet::from(["player-1".to_string()]),
    }
}

fn request(id: u64, point: [f64; 3]) -> GateRequest {
    GateRequest {
        request_id: id,
        principal: "player-1".into(),
        point,
        radius: 100.0,
        ttl: 10,
    }
}

fn destination_node(online: bool, draining: bool, active: u32, capacity: u32) -> NodeState {
    NodeState {
        id: "node-b".into(),
        online,
        draining,
        capacity,
        active,
        build: "26815074".into(),
        content: [7; 32],
    }
}

#[test]
fn transforms_the_source_offset_and_reserves_a_bounded_arrival() {
    let map = topology(20.0);
    let mut book = ReservationBook::new(4);
    let reservation = book
        .reserve(&map, &gate(5_000.0), request(1, [1_000.0, 0.0, 0.0]), 100)
        .expect("valid reservation");

    assert!((reservation.arrival[0] - 100_000.0).abs() < 0.001);
    assert!((reservation.arrival[1]).abs() < 0.001);
    assert!((reservation.arrival[2] - 1_000.0).abs() < 0.001);
    assert_eq!(reservation.expires_at, 110);
    assert_eq!(book.active(100).len(), 1);
}

#[test]
fn refuses_permission_source_and_invalid_gate_before_reserving() {
    let map = topology(20.0);
    let mut book = ReservationBook::new(4);
    let mut wrong_principal = request(1, [1_000.0, 0.0, 0.0]);
    wrong_principal.principal = "player-2".into();
    assert_eq!(
        book.reserve(&map, &gate(5_000.0), wrong_principal, 100)
            .expect_err("permission must be explicit"),
        GateRefusal::PermissionDenied
    );
    assert_eq!(
        book.reserve(&map, &gate(5_000.0), request(2, [50_000.0, 0.0, 0.0]), 100)
            .expect_err("source point must be in the source sector"),
        GateRefusal::WrongSourceSector
    );

    let mut invalid = gate(5_000.0);
    invalid.from_sector = "missing".into();
    assert_eq!(
        book.reserve(&map, &invalid, request(3, [1_000.0, 0.0, 0.0]), 100)
            .expect_err("unknown source sector must fail"),
        GateRefusal::InvalidGate
    );
    assert!(book.reservations().is_empty());
}

#[test]
fn refuses_duplicate_requests_and_capacity_without_mutating() {
    let map = topology(20.0);
    let mut book = ReservationBook::new(1);
    book.reserve(&map, &gate(5_000.0), request(1, [1_000.0, 0.0, 0.0]), 100)
        .expect("first reservation");
    assert_eq!(
        book.reserve(&map, &gate(5_000.0), request(1, [2_000.0, 0.0, 0.0]), 100)
            .expect_err("same request id must not reserve twice"),
        GateRefusal::DuplicateRequest
    );
    assert_eq!(
        book.reserve(&map, &gate(5_000.0), request(2, [2_000.0, 0.0, 0.0]), 100)
            .expect_err("capacity is bounded"),
        GateRefusal::Capacity
    );
    assert_eq!(book.reservations().len(), 1);
}

#[test]
fn refuses_occupied_arrival_and_reclaims_it_after_expiry() {
    let map = topology(20.0);
    let mut book = ReservationBook::new(4);
    book.reserve(&map, &gate(5_000.0), request(1, [1_000.0, 0.0, 0.0]), 100)
        .expect("first reservation");
    assert_eq!(
        book.reserve(&map, &gate(5_000.0), request(2, [1_100.0, 0.0, 0.0]), 100)
            .expect_err("arrival bubbles overlap"),
        GateRefusal::ArrivalOccupied
    );

    book.purge_expired(110);
    assert!(book.reservations().is_empty());
    let reclaimed = book
        .reserve(&map, &gate(5_000.0), request(1, [1_000.0, 0.0, 0.0]), 110)
        .expect("expired request id is reusable");
    assert_eq!(reclaimed.expires_at, 120);
}

#[test]
fn admitted_gate_reserves_only_after_destination_admission() {
    let map = topology(20.0);
    let mut book = ReservationBook::new(4);
    let admitted = book
        .reserve_admitted(
            &map,
            &gate(5_000.0),
            request(1, [1_000.0, 0.0, 0.0]),
            100,
            AdmissionContext {
                topology_revision: 7,
                required_build: "26815074",
                required_content: [7; 32],
                nodes: &[destination_node(true, false, 3, 10)],
            },
        )
        .expect("online compatible destination");

    assert_eq!(admitted.admission.node, "node-b");
    assert_eq!(admitted.admission.route.sector_id, "destination");
    assert_eq!(admitted.reservation.request_id, 1);
    assert_eq!(book.reservations().len(), 1);
}

#[test]
fn admission_refusals_leave_the_reservation_book_untouched() {
    let map = topology(20.0);
    let mut book = ReservationBook::new(4);
    let cases = [
        (
            6,
            "26815074",
            [7; 32],
            true,
            false,
            0,
            AdmissionRefusal::TopologyChanged,
        ),
        (
            7,
            "26815074",
            [7; 32],
            false,
            false,
            0,
            AdmissionRefusal::Offline,
        ),
        (
            7,
            "26815074",
            [7; 32],
            true,
            true,
            0,
            AdmissionRefusal::Draining,
        ),
        (
            7,
            "26815074",
            [7; 32],
            true,
            false,
            10,
            AdmissionRefusal::Full,
        ),
        (
            7,
            "other-build",
            [7; 32],
            true,
            false,
            0,
            AdmissionRefusal::BuildMismatch,
        ),
        (
            7,
            "26815074",
            [8; 32],
            true,
            false,
            0,
            AdmissionRefusal::ContentMismatch,
        ),
    ];
    for (revision, build, content, online, draining, active, expected) in cases {
        let nodes = [destination_node(online, draining, active, 10)];
        let result = book.reserve_admitted(
            &map,
            &gate(5_000.0),
            request(1, [1_000.0, 0.0, 0.0]),
            100,
            AdmissionContext {
                topology_revision: revision,
                required_build: build,
                required_content: content,
                nodes: &nodes,
            },
        );
        assert_eq!(
            result.expect_err("admission must refuse"),
            GateAdmissionRefusal::Admission(expected)
        );
        assert!(book.reservations().is_empty());
    }

    let mut wrong_principal = request(1, [1_000.0, 0.0, 0.0]);
    wrong_principal.principal = "player-2".into();
    assert_eq!(
        book.reserve_admitted(
            &map,
            &gate(5_000.0),
            wrong_principal,
            100,
            AdmissionContext {
                topology_revision: 7,
                required_build: "26815074",
                required_content: [7; 32],
                nodes: &[destination_node(true, false, 0, 10)],
            },
        )
        .expect_err("gate permission is checked before admission"),
        GateAdmissionRefusal::Gate(GateRefusal::PermissionDenied)
    );
    assert!(book.reservations().is_empty());
}

#[test]
fn refuses_arrival_outside_destination_and_oversized_bubble() {
    let map = topology(5.0);
    let mut book = ReservationBook::new(4);
    assert_eq!(
        book.reserve(&map, &gate(5_000.0), request(1, [19_000.0, 0.0, 0.0]), 100)
            .expect_err("transformed point is outside the destination"),
        GateRefusal::ArrivalOutsideDestination
    );

    let map = topology(20.0);
    let mut book = ReservationBook::new(4);
    assert_eq!(
        book.reserve(&map, &gate(5_000.0), request(2, [6_000.0, 0.0, 0.0]), 100)
            .expect_err("arrival exceeds the gate bubble"),
        GateRefusal::ArrivalTooLarge
    );

    let mut expired = request(3, [1_000.0, 0.0, 0.0]);
    expired.ttl = 0;
    assert_eq!(
        book.reserve(&map, &gate(5_000.0), expired, 100)
            .expect_err("zero ttl is invalid"),
        GateRefusal::InvalidRequest
    );
    assert_eq!(
        book.reserve(
            &map,
            &gate(5_000.0),
            request(4, [1_000.0, 0.0, 0.0]),
            u64::MAX
        )
        .expect_err("expiry overflow is invalid"),
        GateRefusal::InvalidTtl
    );
}
