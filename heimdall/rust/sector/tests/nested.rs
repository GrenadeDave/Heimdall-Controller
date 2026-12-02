use heimdall_sector::{AdmissionRefusal, NodeState, compile_json};
use serde_json::{Value, json};

fn body() -> Value {
    json!({
        "id": "earth",
        "kind": "planet",
        "name": "earth",
        "position": [0.0, 0.0, 0.0],
        "radius": 5.0
    })
}

#[allow(clippy::too_many_arguments)]
fn sector(
    id: &str,
    kind: &str,
    role: &str,
    owner: &str,
    parent: Option<&str>,
    position: [f64; 3],
    radius: f64,
    size: Option<[f64; 3]>,
) -> Value {
    json!({
        "id": id,
        "kind": kind,
        "role": role,
        "name": id,
        "owner": owner,
        "parent": parent,
        "position": position,
        "radius": radius,
        "size": size,
        "world": "sol"
    })
}

fn general() -> Value {
    json!({
        "id": "general",
        "name": "General Sector",
        "owner": "node-g",
        "world": "sol"
    })
}

fn plan(sectors: &[Value], general_sector: Option<Value>) -> String {
    let mut universe = json!({
        "bodies": [body()],
        "sectors": sectors
    });
    if let Some(general) = general_sector {
        universe["generalSector"] = general;
    }
    json!({
        "schemaVersion": 2,
        "units": "km",
        "world": { "id": "sol", "name": "Sol" },
        "host": { "nodeId": "node-a" },
        "universe": universe
    })
    .to_string()
}

fn codes(errors: &[heimdall_sector::Diagnostic]) -> Vec<&str> {
    errors.iter().map(|error| error.code).collect()
}

fn nested_plan() -> String {
    plan(
        &[
            sector(
                "root",
                "sphere",
                "space",
                "node-a",
                None,
                [0.0, 0.0, 0.0],
                200.0,
                None,
            ),
            sector(
                "planet",
                "sphere",
                "planet",
                "node-b",
                Some("root"),
                [0.0, 0.0, 0.0],
                50.0,
                None,
            ),
            sector(
                "local",
                "sphere",
                "space",
                "node-c",
                Some("planet"),
                [0.0, 0.0, 0.0],
                20.0,
                None,
            ),
        ],
        Some(general()),
    )
}

fn node(id: &str, online: bool) -> NodeState {
    NodeState {
        id: id.into(),
        online,
        draining: false,
        capacity: 10,
        active: 0,
        build: "26815074".into(),
        content: [7; 32],
    }
}

#[test]
fn resolves_space_planet_space_then_general_by_depth() {
    let compiled = compile_json(&nested_plan(), 7).expect("nested plan");
    assert_eq!(compiled.map.schema_version, 2);
    assert_eq!(compiled.map.world.as_ref().unwrap().id, "sol");
    assert_eq!(compiled.map.general_sector.as_ref().unwrap().id, "general");

    let local = compiled.map.route([0.0, 0.0, 0.0]).expect("local route");
    assert_eq!(local.sector_id, "local");
    assert_eq!(local.owner, "node-c");
    assert!(!local.general);
    assert!(!local.contested);

    let planet = compiled
        .map
        .route([30_000.0, 0.0, 0.0])
        .expect("planet route");
    assert_eq!(planet.sector_id, "planet");
    assert_eq!(planet.owner, "node-b");

    let root = compiled
        .map
        .route([100_000.0, 0.0, 0.0])
        .expect("root route");
    assert_eq!(root.sector_id, "root");
    assert_eq!(root.owner, "node-a");

    let general = compiled
        .map
        .route([500_000.0, 0.0, 0.0])
        .expect("general route");
    assert_eq!(general.sector_id, "general");
    assert_eq!(general.owner, "node-g");
    assert!(general.general);
    assert!(!general.contested);
    assert!(compiled.map.route([f64::NAN, 0.0, 0.0]).is_none());
}

#[test]
fn a_box_parent_can_strictly_contain_sphere_and_box_children() {
    let sectors = [
        sector(
            "root",
            "box",
            "space",
            "node-a",
            None,
            [0.0, 0.0, 0.0],
            0.0,
            Some([200.0, 200.0, 200.0]),
        ),
        sector(
            "round",
            "sphere",
            "space",
            "node-b",
            Some("root"),
            [-50.0, 0.0, 0.0],
            10.0,
            None,
        ),
        sector(
            "square",
            "box",
            "space",
            "node-c",
            Some("root"),
            [50.0, 0.0, 0.0],
            0.0,
            Some([10.0, 10.0, 10.0]),
        ),
    ];
    let compiled = compile_json(&plan(&sectors, None), 1).expect("mixed box children");
    assert_eq!(
        compiled
            .map
            .route([-50_000.0, 0.0, 0.0])
            .expect("sphere route")
            .sector_id,
        "round"
    );
    assert_eq!(
        compiled
            .map
            .route([50_000.0, 0.0, 0.0])
            .expect("box route")
            .sector_id,
        "square"
    );
    assert_eq!(
        compiled
            .map
            .route([0.0, 0.0, 0.0])
            .expect("parent route")
            .sector_id,
        "root"
    );
}

#[test]
fn the_root_diagnostic_prefers_a_depth_zero_sector_over_a_lower_child_id() {
    let sectors = [
        sector(
            "z-root",
            "sphere",
            "space",
            "node-a",
            None,
            [0.0, 0.0, 0.0],
            100.0,
            None,
        ),
        sector(
            "a-child",
            "sphere",
            "space",
            "node-a",
            Some("z-root"),
            [0.0, 0.0, 0.0],
            20.0,
            None,
        ),
    ];
    let compiled = compile_json(&plan(&sectors, None), 1).expect("same-host nested plan");
    assert_eq!(compiled.map.root_sector, "z-root");
    assert_eq!(
        compiled
            .map
            .route([0.0, 0.0, 0.0])
            .expect("child route")
            .sector_id,
        "a-child"
    );
}

#[test]
fn a_child_outage_never_falls_back_to_the_parent_owner() {
    let compiled = compile_json(&nested_plan(), 7).expect("nested plan");
    let refusal = compiled
        .map
        .admit(
            [0.0, 0.0, 0.0],
            7,
            "26815074",
            [7; 32],
            &[
                node("node-a", true),
                node("node-b", true),
                node("node-c", false),
            ],
        )
        .expect_err("the child host is offline");
    assert_eq!(refusal, AdmissionRefusal::Offline);
}

#[test]
fn shared_sibling_boundary_uses_the_lowest_id_and_is_marked_contested() {
    let sectors = [
        sector(
            "root",
            "sphere",
            "space",
            "node-a",
            None,
            [0.0, 0.0, 0.0],
            100.0,
            None,
        ),
        sector(
            "a",
            "box",
            "space",
            "node-b",
            Some("root"),
            [-10.0, 0.0, 0.0],
            0.0,
            Some([20.0, 20.0, 20.0]),
        ),
        sector(
            "b",
            "box",
            "space",
            "node-c",
            Some("root"),
            [10.0, 0.0, 0.0],
            0.0,
            Some([20.0, 20.0, 20.0]),
        ),
    ];
    let compiled = compile_json(&plan(&sectors, Some(general())), 1).expect("touching boxes");
    let route = compiled
        .map
        .route([0.0, 0.0, 0.0])
        .expect("shared boundary");
    assert_eq!(route.sector_id, "a");
    assert!(route.contested);
}

#[test]
fn rejects_missing_and_cyclic_parents() {
    let missing = plan(
        &[
            sector(
                "root",
                "sphere",
                "space",
                "node-a",
                None,
                [0.0, 0.0, 0.0],
                100.0,
                None,
            ),
            sector(
                "orphan",
                "sphere",
                "planet",
                "node-b",
                Some("not-there"),
                [0.0, 0.0, 0.0],
                10.0,
                None,
            ),
        ],
        None,
    );
    let errors = compile_json(&missing, 1).expect_err("missing parent must fail");
    assert!(codes(&errors).contains(&"missing-parent"));

    let cyclic = plan(
        &[
            sector(
                "a",
                "sphere",
                "space",
                "node-a",
                Some("b"),
                [0.0, 0.0, 0.0],
                20.0,
                None,
            ),
            sector(
                "b",
                "sphere",
                "space",
                "node-b",
                Some("a"),
                [0.0, 0.0, 0.0],
                20.0,
                None,
            ),
        ],
        None,
    );
    let errors = compile_json(&cyclic, 1).expect_err("cycle must fail");
    assert!(codes(&errors).contains(&"cyclic-parent"));
}

#[test]
fn rejects_partial_overlap_and_unparented_containment() {
    let partial = plan(
        &[
            sector(
                "root",
                "sphere",
                "space",
                "node-a",
                None,
                [0.0, 0.0, 0.0],
                100.0,
                None,
            ),
            sector(
                "a",
                "sphere",
                "space",
                "node-b",
                Some("root"),
                [0.0, 0.0, 0.0],
                20.0,
                None,
            ),
            sector(
                "b",
                "sphere",
                "space",
                "node-c",
                Some("root"),
                [20.0, 0.0, 0.0],
                20.0,
                None,
            ),
        ],
        None,
    );
    let errors = compile_json(&partial, 1).expect_err("partial overlap must fail");
    assert!(codes(&errors).contains(&"partial-overlap"));

    let ambiguous = plan(
        &[
            sector(
                "root",
                "sphere",
                "space",
                "node-a",
                None,
                [0.0, 0.0, 0.0],
                100.0,
                None,
            ),
            sector(
                "large",
                "sphere",
                "space",
                "node-b",
                Some("root"),
                [0.0, 0.0, 0.0],
                30.0,
                None,
            ),
            sector(
                "small",
                "sphere",
                "space",
                "node-c",
                Some("root"),
                [0.0, 0.0, 0.0],
                10.0,
                None,
            ),
        ],
        None,
    );
    let errors = compile_json(&ambiguous, 1).expect_err("implicit nesting must fail");
    assert!(codes(&errors).contains(&"ambiguous-siblings"));
}

#[test]
fn rejects_invalid_containment_world_mismatch_and_bad_root_role() {
    let invalid = plan(
        &[
            sector(
                "root",
                "sphere",
                "space",
                "node-a",
                None,
                [0.0, 0.0, 0.0],
                50.0,
                None,
            ),
            sector(
                "child",
                "sphere",
                "space",
                "node-b",
                Some("root"),
                [45.0, 0.0, 0.0],
                10.0,
                None,
            ),
        ],
        None,
    );
    let errors = compile_json(&invalid, 1).expect_err("outside child must fail");
    assert!(codes(&errors).contains(&"invalid-containment"));

    let mut wrong_world = json!({
        "schemaVersion": 2,
        "units": "km",
        "world": { "id": "sol", "name": "Sol" },
        "host": { "nodeId": "node-a" },
        "universe": {
            "bodies": [body()],
            "sectors": [sector(
                "root",
                "sphere",
                "space",
                "node-a",
                None,
                [0.0, 0.0, 0.0],
                50.0,
                None,
            )]
        }
    });
    wrong_world["universe"]["sectors"][0]["world"] = json!("andromeda");
    let errors = compile_json(&wrong_world.to_string(), 1).expect_err("world mismatch");
    assert!(codes(&errors).contains(&"world-mismatch"));

    let bad_root = plan(
        &[sector(
            "root",
            "sphere",
            "planet",
            "node-a",
            None,
            [0.0, 0.0, 0.0],
            50.0,
            None,
        )],
        None,
    );
    let errors = compile_json(&bad_root, 1).expect_err("root must be space");
    assert!(codes(&errors).contains(&"sector-role"));
}

#[test]
fn schema_v1_does_not_silently_accept_nested_fields() {
    let legacy = json!({
        "schemaVersion": 1,
        "units": "km",
        "host": { "nodeId": "node-a" },
        "universe": {
            "bodies": [body()],
            "sectors": [{
                "id": "root",
                "kind": "sphere",
                "name": "root",
                "owner": "node-a",
                "position": [0.0, 0.0, 0.0],
                "radius": 100.0,
                "parent": null,
                "role": "space"
            }]
        }
    });
    let errors = compile_json(&legacy.to_string(), 1).expect_err("v1 cannot use roles");
    assert!(codes(&errors).contains(&"schema"));
}
