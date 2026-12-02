use heimdall_sector::{BoundaryTracker, compile_json};
use serde_json::json;

fn nested_topology() -> heimdall_sector::CompiledMap {
    let plan = json!({
        "schemaVersion": 2,
        "units": "km",
        "world": { "id": "sol", "name": "Sol" },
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
                    "role": "space",
                    "name": "root",
                    "owner": "node-a",
                    "position": [0.0, 0.0, 0.0],
                    "radius": 200.0
                },
                {
                    "id": "planet",
                    "kind": "sphere",
                    "role": "planet",
                    "name": "planet",
                    "owner": "node-b",
                    "parent": "root",
                    "position": [0.0, 0.0, 0.0],
                    "radius": 50.0
                },
                {
                    "id": "local",
                    "kind": "sphere",
                    "role": "space",
                    "name": "local",
                    "owner": "node-c",
                    "parent": "planet",
                    "position": [0.0, 0.0, 0.0],
                    "radius": 20.0
                }
            ],
            "generalSector": {
                "id": "general",
                "name": "General Sector",
                "owner": "node-g",
                "world": "sol"
            }
        }
    })
    .to_string();
    compile_json(&plan, 7).expect("valid nested travel map").map
}

fn same_host_topology() -> heimdall_sector::CompiledMap {
    let plan = json!({
        "schemaVersion": 2,
        "units": "km",
        "world": { "id": "sol", "name": "Sol" },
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
                    "role": "space",
                    "name": "root",
                    "owner": "node-a",
                    "position": [0.0, 0.0, 0.0],
                    "radius": 100.0
                },
                {
                    "id": "child",
                    "kind": "sphere",
                    "role": "space",
                    "name": "child",
                    "owner": "node-a",
                    "parent": "root",
                    "position": [0.0, 0.0, 0.0],
                    "radius": 20.0
                }
            ]
        }
    })
    .to_string();
    compile_json(&plan, 7)
        .expect("valid same-host travel map")
        .map
}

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
                    "id": "alpha",
                    "kind": "sphere",
                    "name": "alpha",
                    "owner": "node-a",
                    "position": [0.0, 0.0, 0.0],
                    "radius": 10.0
                },
                {
                    "id": "beta",
                    "kind": "sphere",
                    "name": "beta",
                    "owner": "node-b",
                    "position": [20.0, 0.0, 0.0],
                    "radius": 10.0
                },
                {
                    "id": "gamma",
                    "kind": "sphere",
                    "name": "gamma",
                    "owner": "node-c",
                    "position": [40.0, 0.0, 0.0],
                    "radius": 10.0
                }
            ]
        }
    })
    .to_string();
    compile_json(&plan, 7).expect("valid travel map").map
}

#[test]
fn a_high_speed_step_skips_intermediate_sectors_but_yields_one_crossing() {
    let map = topology();
    let mut tracker = BoundaryTracker::new();
    assert!(tracker.observe(&map, [0.0, 0.0, 0.0], 1_000.0).is_none());
    let crossing = tracker
        .observe(&map, [40_000.0, 0.0, 0.0], 1_000.0)
        .expect("crossing to gamma");
    assert_eq!(crossing.from_sector, "alpha");
    assert_eq!(crossing.to_sector, "gamma");
    assert_eq!(crossing.owner, "node-c");
    assert_eq!(tracker.crossings(), 1);
}

#[test]
fn hovering_on_a_boundary_does_not_oscillate() {
    let map = topology();
    let mut tracker = BoundaryTracker::new();
    tracker.observe(&map, [0.0, 0.0, 0.0], 1_000.0);
    assert!(
        tracker
            .observe(&map, [9_900.0, 0.0, 0.0], 1_000.0)
            .is_none()
    );
    assert!(
        tracker
            .observe(&map, [10_100.0, 0.0, 0.0], 1_000.0)
            .is_none()
    );
    assert!(
        tracker
            .observe(&map, [9_900.0, 0.0, 0.0], 1_000.0)
            .is_none()
    );
    assert_eq!(tracker.crossings(), 0);
    assert_eq!(tracker.last_sector(), Some("alpha"));
}

#[test]
fn re_entering_after_arming_the_new_sector_crosses_again() {
    let map = topology();
    let mut tracker = BoundaryTracker::new();
    tracker.observe(&map, [0.0, 0.0, 0.0], 1_000.0);
    let first = tracker
        .observe(&map, [20_000.0, 0.0, 0.0], 1_000.0)
        .expect("alpha to beta");
    assert_eq!(
        (first.from_sector.as_str(), first.to_sector.as_str()),
        ("alpha", "beta")
    );
    assert!(
        tracker
            .observe(&map, [10_100.0, 0.0, 0.0], 1_000.0)
            .is_none()
    );
    assert!(
        tracker
            .observe(&map, [9_900.0, 0.0, 0.0], 1_000.0)
            .is_none()
    );
    assert!(
        tracker
            .observe(&map, [20_000.0, 0.0, 0.0], 1_000.0)
            .is_none()
    );
    let second = tracker
        .observe(&map, [0.0, 0.0, 0.0], 1_000.0)
        .expect("beta to alpha after re-arming");
    assert_eq!(
        (second.from_sector.as_str(), second.to_sector.as_str()),
        ("beta", "alpha")
    );
    assert_eq!(tracker.crossings(), 2);
}

#[test]
fn crosses_bounded_sectors_and_then_the_general_sector() {
    let map = nested_topology();
    let mut tracker = BoundaryTracker::new();
    assert!(tracker.observe(&map, [0.0, 0.0, 0.0], 1_000.0).is_none());
    let to_planet = tracker
        .observe(&map, [25_000.0, 0.0, 0.0], 1_000.0)
        .expect("local to planet");
    assert_eq!(
        (to_planet.from_sector.as_str(), to_planet.to_sector.as_str()),
        ("local", "planet")
    );
    assert!(!to_planet.general);

    let to_root = tracker
        .observe(&map, [60_000.0, 0.0, 0.0], 1_000.0)
        .expect("planet to root");
    assert_eq!(
        (to_root.from_sector.as_str(), to_root.to_sector.as_str()),
        ("planet", "root")
    );

    let to_general = tracker
        .observe(&map, [500_000.0, 0.0, 0.0], 1_000.0)
        .expect("root to General Sector");
    assert_eq!(
        (
            to_general.from_sector.as_str(),
            to_general.to_sector.as_str()
        ),
        ("root", "general")
    );
    assert!(to_general.general);
    assert_eq!(to_general.owner, "node-g");

    let back = tracker
        .observe(&map, [0.0, 0.0, 0.0], 1_000.0)
        .expect("General Sector back to local");
    assert_eq!(
        (back.from_sector.as_str(), back.to_sector.as_str()),
        ("general", "local")
    );
    assert!(!back.general);
    assert_eq!(tracker.crossings(), 4);
}

#[test]
fn same_host_parent_and_child_transition_keeps_the_route_owner() {
    let map = same_host_topology();
    let mut tracker = BoundaryTracker::new();
    tracker.observe(&map, [0.0, 0.0, 0.0], 1_000.0);
    let crossing = tracker
        .observe(&map, [50_000.0, 0.0, 0.0], 1_000.0)
        .expect("child to root on the same host");
    assert_eq!(
        (crossing.from_sector.as_str(), crossing.to_sector.as_str()),
        ("child", "root")
    );
    assert_eq!(crossing.owner, "node-a");
}

#[test]
fn uncovered_and_non_finite_points_do_not_authorize_a_crossing() {
    let map = topology();
    let mut tracker = BoundaryTracker::new();
    tracker.observe(&map, [0.0, 0.0, 0.0], 1_000.0);
    assert!(
        tracker
            .observe(&map, [100_000.0, 0.0, 0.0], 1_000.0)
            .is_none()
    );
    assert!(
        tracker
            .observe(&map, [f64::NAN, 0.0, 0.0], 1_000.0)
            .is_none()
    );
    assert!(tracker.observe(&map, [20_000.0, 0.0, 0.0], -1.0).is_none());
    assert_eq!(tracker.crossings(), 0);
    assert_eq!(tracker.last_sector(), Some("alpha"));
}

#[test]
fn an_entry_tracker_crosses_a_slow_mover_once_it_is_margin_deep() {
    let map = topology();
    let mut tracker = heimdall_sector::EntryTracker::new();
    // 10 m steps from deep in alpha, across the boundary at x = 10 km, into beta.
    let mut crossings = Vec::new();
    let mut x = 5_000.0;
    while x <= 12_000.0 {
        if let Some(crossing) = tracker.observe(&map, [x, 0.0, 0.0], 25.0) {
            crossings.push((x, crossing));
        }
        x += 10.0;
    }
    assert_eq!(crossings.len(), 1, "{crossings:?}");
    let (at, crossing) = &crossings[0];
    assert_eq!(
        (crossing.from_sector.as_str(), crossing.to_sector.as_str()),
        ("alpha", "beta")
    );
    // Confirmed only once 25 m inside beta (beta's edge is at 10 km).
    assert!(*at >= 10_025.0 && *at < 10_040.0, "{at}");
    assert_eq!(tracker.crossings(), 1);
}

#[test]
fn an_entry_tracker_never_crosses_while_hovering_on_a_boundary() {
    let map = topology();
    let mut tracker = heimdall_sector::EntryTracker::new();
    tracker.observe(&map, [0.0, 0.0, 0.0], 25.0);
    for x in [9_990.0, 10_010.0, 9_995.0, 10_020.0, 9_980.0] {
        assert!(tracker.observe(&map, [x, 0.0, 0.0], 25.0).is_none(), "{x}");
    }
    assert_eq!(
        (tracker.crossings(), tracker.confirmed()),
        (0, Some("alpha"))
    );
    // Back needs the same depth in alpha.
    assert!(tracker.observe(&map, [10_030.0, 0.0, 0.0], 25.0).is_some());
    assert!(tracker.observe(&map, [9_990.0, 0.0, 0.0], 25.0).is_none());
    assert!(tracker.observe(&map, [9_970.0, 0.0, 0.0], 25.0).is_some());
    assert_eq!(tracker.crossings(), 2);
}

#[test]
fn an_entry_tracker_ignores_uncovered_and_invalid_points() {
    let map = topology();
    let mut tracker = heimdall_sector::EntryTracker::new();
    // A start on the boundary confirms nothing until deep.
    assert!(tracker.observe(&map, [9_990.0, 0.0, 0.0], 25.0).is_none());
    assert_eq!(tracker.confirmed(), None);
    tracker.observe(&map, [0.0, 0.0, 0.0], 25.0);
    assert!(tracker.observe(&map, [100_000.0, 0.0, 0.0], 25.0).is_none());
    assert!(tracker.observe(&map, [f64::NAN, 0.0, 0.0], 25.0).is_none());
    assert!(tracker.observe(&map, [20_000.0, 0.0, 0.0], -1.0).is_none());
    assert_eq!(tracker.crossings(), 0);
}
