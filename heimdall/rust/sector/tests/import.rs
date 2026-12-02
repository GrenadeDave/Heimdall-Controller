use heimdall_sector::{ImportedEntity, compile_json, import_report};
use serde_json::json;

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
                }
            ]
        }
    })
    .to_string();
    compile_json(&plan, 7).expect("valid import map").map
}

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
    compile_json(&plan, 7).expect("valid nested import map").map
}

fn entity(id: u64, position: [f64; 3]) -> ImportedEntity {
    ImportedEntity { id, position }
}

#[test]
fn assigns_entities_and_reconciles_orphans_duplicates_and_collisions() {
    let report = import_report(
        &topology(),
        &[
            entity(1, [0.0, 0.0, 0.0]),
            entity(2, [20_000.0, 0.0, 0.0]),
            entity(3, [100_000.0, 0.0, 0.0]),
            entity(1, [20_000.0, 0.0, 0.0]),
            entity(4, [10_000.0, 0.0, 0.0]),
        ],
    );

    assert_eq!(report.source_count, 5);
    assert_eq!(
        report
            .assigned
            .iter()
            .map(|item| (item.id, item.sector_id.as_str(), item.owner.as_str()))
            .collect::<Vec<_>>(),
        vec![
            (1, "alpha", "node-a"),
            (2, "beta", "node-b"),
            (4, "alpha", "node-a"),
        ]
    );
    assert!(report.assigned[2].contested);
    assert_eq!(report.orphans, vec![3]);
    assert_eq!(report.duplicates, vec![1]);
    assert_eq!(report.boundary_collisions, vec![4]);
    assert!(report.reconciles());
    assert!(!report.is_clean());
}

#[test]
fn nested_import_uses_the_deepest_sector_then_the_general_catch_all() {
    let report = import_report(
        &nested_topology(),
        &[
            entity(1, [0.0, 0.0, 0.0]),
            entity(2, [25_000.0, 0.0, 0.0]),
            entity(3, [60_000.0, 0.0, 0.0]),
            entity(4, [500_000.0, 0.0, 0.0]),
        ],
    );
    assert_eq!(
        report
            .assigned
            .iter()
            .map(|item| (
                item.id,
                item.sector_id.as_str(),
                item.owner.as_str(),
                item.contested
            ))
            .collect::<Vec<_>>(),
        vec![
            (1, "local", "node-c", false),
            (2, "planet", "node-b", false),
            (3, "root", "node-a", false),
            (4, "general", "node-g", false),
        ]
    );
    assert!(report.orphans.is_empty());
    assert!(report.boundary_collisions.is_empty());
    assert!(report.is_clean());
}

#[test]
fn a_clean_import_is_order_independent() {
    let first = import_report(
        &topology(),
        &[entity(2, [20_000.0, 0.0, 0.0]), entity(1, [0.0, 0.0, 0.0])],
    );
    let second = import_report(
        &topology(),
        &[entity(1, [0.0, 0.0, 0.0]), entity(2, [20_000.0, 0.0, 0.0])],
    );
    assert_eq!(first, second);
    assert_eq!(
        first
            .assigned
            .iter()
            .map(|item| item.id)
            .collect::<Vec<_>>(),
        vec![1, 2]
    );
    assert!(first.is_clean());
}

#[test]
fn non_finite_positions_are_unassigned_not_silently_placed() {
    let report = import_report(
        &topology(),
        &[entity(8, [f64::NAN, 0.0, 0.0]), entity(9, [0.0, 0.0, 0.0])],
    );
    assert_eq!(report.orphans, vec![8]);
    assert_eq!(report.assigned.len(), 1);
    assert!(report.reconciles());
}
