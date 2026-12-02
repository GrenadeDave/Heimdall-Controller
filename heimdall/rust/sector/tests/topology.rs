use heimdall_sector::{AdmissionRefusal, Diagnostic, NodeState, Shape, compile_json};
use serde_json::{Value, json};

fn body(id: &str, position: [f64; 3], radius: f64) -> Value {
    json!({
        "id": id,
        "kind": "planet",
        "name": id,
        "position": position,
        "radius": radius
    })
}

fn sector(
    id: &str,
    kind: &str,
    owner: &str,
    position: [f64; 3],
    radius: f64,
    size: Option<[f64; 3]>,
) -> Value {
    json!({
        "id": id,
        "kind": kind,
        "name": id,
        "owner": owner,
        "position": position,
        "radius": radius,
        "size": size
    })
}

fn plan(sectors: &[Value], bodies: &[Value]) -> String {
    json!({
        "schemaVersion": 1,
        "units": "km",
        "host": { "nodeId": "node-a" },
        "universe": { "bodies": bodies, "sectors": sectors }
    })
    .to_string()
}

fn codes(errors: &[Diagnostic]) -> Vec<&str> {
    errors.iter().map(|error| error.code).collect()
}

fn routed_plan() -> String {
    plan(
        &[
            sector("root", "sphere", "node-a", [0.0, 0.0, 0.0], 20.0, None),
            sector(
                "far",
                "box",
                "node-b",
                [100.0, 0.0, 0.0],
                0.0,
                Some([20.0, 20.0, 20.0]),
            ),
        ],
        &[body("earth", [0.0, 0.0, 0.0], 5.0)],
    )
}

fn destination(online: bool, draining: bool, active: u32, capacity: u32) -> NodeState {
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
fn compiles_sphere_and_box_in_metres_with_stable_node_mapping() {
    let sectors = [
        sector("root", "sphere", "node-a", [0.0, 0.0, 0.0], 20.0, None),
        sector(
            "far",
            "box",
            "node-b",
            [100.0, 0.0, 0.0],
            0.0,
            Some([20.0, 20.0, 20.0]),
        ),
    ];
    let compiled = compile_json(&plan(&sectors, &[body("earth", [0.0, 0.0, 0.0], 5.0)]), 7)
        .expect("valid plan");

    assert_eq!(compiled.map.schema_version, 1);
    assert_eq!(compiled.map.revision, 7);
    assert_eq!(compiled.map.units, "m");
    assert_eq!(compiled.map.root_node, "node-a");
    assert_eq!(compiled.map.root_sector, "root");
    assert_eq!(
        compiled
            .map
            .nodes
            .iter()
            .map(|node| (node.id.as_str(), node.index))
            .collect::<Vec<_>>(),
        vec![("node-a", 1), ("node-b", 2)]
    );

    let far = compiled.map.sector("far").expect("far sector");
    assert_eq!(far.center, [100_000.0, 0.0, 0.0]);
    assert_eq!(
        far.shape,
        Shape::Box {
            half_extents: [10_000.0, 10_000.0, 10_000.0]
        }
    );
    assert_eq!(
        compiled.map.route([0.0, 0.0, 0.0]).unwrap().sector_id,
        "root"
    );
    assert_eq!(
        compiled.map.route([100_000.0, 0.0, 0.0]).unwrap().sector_id,
        "far"
    );
    assert!(compiled.warnings.is_empty());
}

#[test]
fn rejects_overlapping_spheres_before_compiling() {
    let sectors = [
        sector("root", "sphere", "node-a", [0.0, 0.0, 0.0], 20.0, None),
        sector("other", "sphere", "node-b", [30.0, 0.0, 0.0], 20.0, None),
    ];
    let errors = compile_json(&plan(&sectors, &[body("earth", [0.0, 0.0, 0.0], 5.0)]), 1)
        .expect_err("overlap must fail");
    assert!(codes(&errors).contains(&"sector-overlap"));
}

#[test]
fn touching_boundaries_are_legal_and_route_is_order_independent() {
    let alpha = sector("alpha", "sphere", "node-a", [0.0, 0.0, 0.0], 10.0, None);
    let beta = sector("beta", "sphere", "node-b", [20.0, 0.0, 0.0], 10.0, None);
    let first = compile_json(
        &plan(
            &[alpha.clone(), beta.clone()],
            &[body("earth", [0.0, 0.0, 0.0], 5.0)],
        ),
        1,
    )
    .expect("touching spheres are legal");
    let second = compile_json(
        &plan(&[beta, alpha], &[body("earth", [0.0, 0.0, 0.0], 5.0)]),
        1,
    )
    .expect("array order must not change the map");

    assert_eq!(
        first.map.route([10_000.0, 0.0, 0.0]),
        second.map.route([10_000.0, 0.0, 0.0])
    );
    let route = first
        .map
        .route([10_000.0, 0.0, 0.0])
        .expect("boundary route");
    assert_eq!(route.sector_id, "alpha");
    assert_eq!(route.owner, "node-a");
    assert!(route.contested);
}

#[test]
fn root_is_the_lowest_sector_owned_by_the_host_node() {
    let sectors = [
        sector("zeta", "sphere", "node-a", [100.0, 0.0, 0.0], 20.0, None),
        sector("alpha", "sphere", "node-a", [200.0, 0.0, 0.0], 20.0, None),
        sector("beta", "sphere", "node-b", [0.0, 0.0, 0.0], 20.0, None),
    ];
    let compiled = compile_json(&plan(&sectors, &[body("earth", [0.0, 0.0, 0.0], 5.0)]), 1)
        .expect("a host sector elsewhere in the universe is valid");
    assert_eq!(compiled.map.root_node, "node-a");
    assert_eq!(compiled.map.root_sector, "alpha");
}

#[test]
fn host_must_own_at_least_one_sector() {
    let sectors = [sector(
        "only",
        "sphere",
        "node-b",
        [0.0, 0.0, 0.0],
        20.0,
        None,
    )];
    let errors = compile_json(&plan(&sectors, &[body("earth", [0.0, 0.0, 0.0], 5.0)]), 1)
        .expect_err("a host without a sector must fail");
    assert!(codes(&errors).contains(&"root-node"));
}

#[test]
fn body_outside_a_sector_is_a_warning_not_a_silent_pass() {
    let sectors = [sector(
        "root",
        "sphere",
        "node-a",
        [0.0, 0.0, 0.0],
        20.0,
        None,
    )];
    let compiled = compile_json(&plan(&sectors, &[body("earth", [100.0, 0.0, 0.0], 5.0)]), 1)
        .expect("topology is still usable");
    assert!(
        compiled
            .warnings
            .iter()
            .any(|warning| warning.code == "body-coverage")
    );
}

#[test]
fn rejects_duplicate_ids_and_invalid_owners() {
    let duplicate = [
        sector("same", "sphere", "node-a", [0.0, 0.0, 0.0], 20.0, None),
        sector("same", "sphere", "node-b", [100.0, 0.0, 0.0], 20.0, None),
    ];
    let duplicate_errors =
        compile_json(&plan(&duplicate, &[body("earth", [0.0, 0.0, 0.0], 5.0)]), 1)
            .expect_err("duplicate IDs must fail");
    assert!(codes(&duplicate_errors).contains(&"duplicate-id"));

    let invalid = [sector(
        "root",
        "sphere",
        "node a",
        [0.0, 0.0, 0.0],
        20.0,
        None,
    )];
    let invalid_errors = compile_json(&plan(&invalid, &[body("earth", [0.0, 0.0, 0.0], 5.0)]), 1)
        .expect_err("invalid owner must fail");
    assert!(codes(&invalid_errors).contains(&"owner"));
}

#[test]
fn admits_a_compatible_online_destination() {
    let compiled = compile_json(&routed_plan(), 7).expect("valid plan");
    let admission = compiled
        .map
        .admit(
            [100_000.0, 0.0, 0.0],
            7,
            "26815074",
            [7; 32],
            &[destination(true, false, 3, 10)],
        )
        .expect("compatible destination");
    assert_eq!(admission.node, "node-b");
    assert_eq!(admission.route.sector_id, "far");
    assert_eq!(admission.active, 3);
    assert_eq!(admission.capacity, 10);
}

#[test]
fn admission_refuses_before_any_source_fence() {
    let compiled = compile_json(&routed_plan(), 7).expect("valid plan");
    let point = [100_000.0, 0.0, 0.0];
    let cases = [
        (
            compiled.map.admit(
                point,
                6,
                "26815074",
                [7; 32],
                &[destination(true, false, 0, 10)],
            ),
            AdmissionRefusal::TopologyChanged,
        ),
        (
            compiled
                .map
                .admit([500_000.0, 0.0, 0.0], 7, "26815074", [7; 32], &[]),
            AdmissionRefusal::Uncovered,
        ),
        (
            compiled.map.admit(point, 7, "26815074", [7; 32], &[]),
            AdmissionRefusal::UnknownNode,
        ),
        (
            compiled.map.admit(
                point,
                7,
                "26815074",
                [7; 32],
                &[destination(false, false, 0, 10)],
            ),
            AdmissionRefusal::Offline,
        ),
        (
            compiled.map.admit(
                point,
                7,
                "26815074",
                [7; 32],
                &[destination(true, true, 0, 10)],
            ),
            AdmissionRefusal::Draining,
        ),
        (
            compiled.map.admit(
                point,
                7,
                "26815074",
                [7; 32],
                &[destination(true, false, 10, 10)],
            ),
            AdmissionRefusal::Full,
        ),
        (
            compiled.map.admit(
                point,
                7,
                "other-build",
                [7; 32],
                &[destination(true, false, 0, 10)],
            ),
            AdmissionRefusal::BuildMismatch,
        ),
        (
            compiled.map.admit(
                point,
                7,
                "26815074",
                [8; 32],
                &[destination(true, false, 0, 10)],
            ),
            AdmissionRefusal::ContentMismatch,
        ),
    ];
    for (result, expected) in cases {
        assert_eq!(result.expect_err("admission must refuse"), expected);
    }
}

#[test]
fn invalid_json_is_reported_and_uncovered_points_have_no_route() {
    let errors = compile_json("{}", 1).expect_err("missing plan fields must fail");
    assert!(codes(&errors).contains(&"invalid-json"));

    let sectors = [sector(
        "root",
        "sphere",
        "node-a",
        [0.0, 0.0, 0.0],
        20.0,
        None,
    )];
    let compiled = compile_json(&plan(&sectors, &[body("earth", [0.0, 0.0, 0.0], 5.0)]), 1)
        .expect("valid plan");
    assert!(compiled.map.route([500_000.0, 0.0, 0.0]).is_none());
}
