//! L2-11: terrain reset settings, the job-table upgrade, the sector filter and
//! the preview-then-apply rules the Controller enforces.

use heimdall_authority::ClusterId;
use heimdall_controller::AuthorityStore;
use heimdall_controller::backup_jobs::{BackupJobStore, JobError, JobRequest};
use heimdall_controller::terrain::{
    self, CreateTerrainJob, NodeOverride, PREVIEW_MAX_AGE_MS, TerrainError, TerrainSchedule,
    TerrainSettings,
};
use heimdall_sector::{CompiledMap, compile_json};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::num::NonZeroU128;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

const T0: u64 = 1_760_200_000_000;
static NEXT: AtomicU32 = AtomicU32::new(0);

struct Lab(PathBuf);

impl Lab {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "heimdall-terrain-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        drop(
            AuthorityStore::open(
                &path.join("authority.db"),
                ClusterId(NonZeroU128::new(1).unwrap()),
            )
            .unwrap(),
        );
        Self(path)
    }

    fn db(&self) -> PathBuf {
        self.0.join("authority.db")
    }

    fn store(&self) -> BackupJobStore {
        BackupJobStore::open(&self.db()).unwrap()
    }

    fn connection(&self) -> Connection {
        let connection = Connection::open(self.db()).unwrap();
        connection
            .execute_batch(terrain::SETTINGS_MIGRATION)
            .unwrap();
        connection
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// node-a owns a 200 km sphere at the origin; node-b a 20 km box at x = 1000 km.
fn map() -> CompiledMap {
    let plan = json!({
        "schemaVersion": 1,
        "units": "km",
        "host": { "nodeId": "node-a" },
        "universe": {
            "bodies": [{"id": "earth", "kind": "planet", "name": "Earth", "position": [0.0, 0.0, 0.0],
                        "radius": 5.0, "definition": "EarthLike", "seed": 127}],
            "sectors": [
                {"id": "home", "kind": "sphere", "name": "Home", "owner": "node-a",
                 "position": [0.0, 0.0, 0.0], "radius": 200.0},
                {"id": "far", "kind": "box", "name": "Far", "owner": "node-b",
                 "position": [1000.0, 0.0, 0.0], "size": [20.0, 20.0, 20.0]}
            ]
        }
    })
    .to_string();
    compile_json(&plan, 1).unwrap().map
}

fn cell(id: &str, at: [f64; 3], action: &str) -> Value {
    json!({
        "id": id, "voxelId": "7", "voxelName": "lab", "voxelKind": "asteroid", "sizeM": 64,
        "worldMin": at, "worldMax": [at[0] + 64.0, at[1] + 64.0, at[2] + 64.0],
        "volumeM3": 262144.0, "action": action, "reasons": if action == "reset" { json!([]) } else { json!(["near-grid"]) },
    })
}

/// What the Backup plugin reports for a preview (JobOps.Summarize shape).
fn preview_result() -> Value {
    json!({
        "schema": "heimdall.backup.job-result/1",
        "ops": [{"op": "terrain-preview", "outcome": "previewed", "terrain": {
            "schema": "heimdall.terrain.preview/1",
            "counts": {"candidates": 4, "reset": 3, "protected": 1},
            "cells": [
                cell("v7-0-0-0-s64", [1000.0, 0.0, 0.0], "reset"),
                cell("v7-64-0-0-s64", [2000.0, 0.0, 0.0], "reset"),
                // Inside node-b's box: never node-a's to reset.
                cell("v7-128-0-0-s64", [1_000_000.0, 0.0, 0.0], "reset"),
            ],
            "protectedSample": [cell("v7-192-0-0-s64", [3000.0, 0.0, 0.0], "protected")],
        }}],
    })
}

fn enable(lab: &Lab, change: impl FnOnce(&mut TerrainSettings)) -> u64 {
    let mut connection = lab.connection();
    let (mut settings, revision, _) = terrain::load_settings(&connection).unwrap();
    settings.enabled = true;
    change(&mut settings);
    terrain::save_settings(&mut connection, revision, &settings, T0).unwrap()
}

fn create(
    lab: &Lab,
    store: &mut BackupJobStore,
    map: Option<&CompiledMap>,
    request: Value,
    now: u64,
) -> Result<heimdall_controller::backup_jobs::JobView, TerrainError> {
    let request: CreateTerrainJob = serde_json::from_value(request).unwrap();
    terrain::create_job(
        store,
        &lab.connection(),
        map,
        &request,
        "operator",
        None,
        now,
    )
    .map(|(view, _)| view)
}

/// Queue a preview for node-a and finish it with the plugin's report.
fn finished_preview(lab: &Lab, store: &mut BackupJobStore, now: u64) -> String {
    let job = create(
        lab,
        store,
        None,
        json!({"node": "node-a", "mode": "preview"}),
        now,
    )
    .unwrap();
    let claimed = store.claim("node-a", "session-1", now).unwrap().unwrap();
    assert_eq!(claimed.job_id, job.job_id);
    store
        .complete(
            &job.job_id,
            "session-1",
            true,
            "terrain-previewed",
            &preview_result(),
            now + 1000,
        )
        .unwrap();
    job.job_id
}

#[test]
fn settings_default_off_and_refuse_unsafe_values() {
    let defaults = TerrainSettings::default();
    assert!(!defaults.enabled, "off by default");
    assert!(defaults.validate().is_ok());
    assert!(defaults.schedule.is_none());

    let bad = |change: fn(&mut TerrainSettings), field: &str| {
        let mut s = TerrainSettings::default();
        change(&mut s);
        assert_eq!(s.validate(), Err(field), "{field}");
    };
    bad(|s| s.rules.grid_distance_m = 5.0, "gridDistanceM");
    bad(|s| s.rules.player_distance_m = 10.0, "playerDistanceM");
    bad(|s| s.rules.player_distance_m = f64::NAN, "playerDistanceM");
    bad(|s| s.rules.cell_size_m = 48, "cellSizeM");
    bad(|s| s.rules.max_cells = 0, "maxCells");
    bad(|s| s.rules.max_cells = 2001, "maxCells");
    bad(|s| s.rules.fixed_radius_m = -1.0, "fixedRadiusM");
    bad(|s| s.rules.age_minutes = 600_000.0, "ageMinutes");
    bad(
        |s| {
            s.schedule = Some(TerrainSchedule {
                preview_every_minutes: 5,
            })
        },
        "schedule.previewEveryMinutes",
    );
    bad(
        |s| {
            s.nodes
                .insert("Not A Node!".into(), NodeOverride::default());
        },
        "nodes.key",
    );
    // A per-node override is held to the same floors.
    bad(
        |s| {
            s.nodes.insert(
                "alpha".into(),
                NodeOverride {
                    grid_distance_m: Some(1.0),
                    ..NodeOverride::default()
                },
            );
        },
        "gridDistanceM",
    );
    // Unknown fields are refused, not ignored.
    assert!(
        serde_json::from_value::<TerrainSettings>(json!({"enabled": true, "radius": 5})).is_err()
    );
    assert!(
        serde_json::from_value::<TerrainSettings>(json!({"rules": {"gridDistance": 5}})).is_err()
    );
}

#[test]
fn per_node_override_changes_only_that_node() {
    let mut settings = TerrainSettings {
        enabled: true,
        ..Default::default()
    };
    settings.nodes.insert(
        "beta".into(),
        NodeOverride {
            enabled: Some(false),
            fixed_radius_m: Some(900.0),
            radius_mode: Some(terrain::RadiusMode::Fixed),
            ..NodeOverride::default()
        },
    );
    assert!(settings.validate().is_ok());
    let (alpha_on, alpha) = settings.effective("alpha");
    let (beta_on, beta) = settings.effective("beta");
    assert!(alpha_on && !beta_on);
    assert_eq!(alpha.radius_mode, terrain::RadiusMode::Broadcast);
    assert_eq!(beta.radius_mode, terrain::RadiusMode::Fixed);
    assert_eq!(beta.fixed_radius_m, 900.0);
    assert_eq!(beta.grid_distance_m, alpha.grid_distance_m);
    // The plugin reads these exact names.
    let rules = serde_json::to_value(&beta).unwrap();
    for key in [
        "protectBeacons",
        "radiusMode",
        "fixedRadiusM",
        "minBeaconRadiusM",
        "protectStations",
        "stationRadiusM",
        "minStationBlocks",
        "gridDistanceM",
        "playerDistanceM",
        "ageMinutes",
        "cellSizeM",
        "maxCells",
    ] {
        assert!(rules.get(key).is_some(), "{key}");
    }
    assert_eq!(rules["radiusMode"], "fixed");
}

#[test]
fn settings_save_with_a_revision_check() {
    let lab = Lab::new("revision");
    let mut connection = lab.connection();
    let (settings, revision, updated) = terrain::load_settings(&connection).unwrap();
    assert_eq!((revision, updated), (0, None));
    assert!(!settings.enabled);
    let mut on = settings.clone();
    on.enabled = true;
    assert_eq!(
        terrain::save_settings(&mut connection, 0, &on, T0).unwrap(),
        1
    );
    // A second writer still holding revision 0 is refused and told the current one.
    match terrain::save_settings(&mut connection, 0, &settings, T0) {
        Err(TerrainError::RevisionConflict { current }) => assert_eq!(current, 1),
        other => panic!("{other:?}"),
    }
    let mut invalid = on.clone();
    invalid.rules.grid_distance_m = 0.0;
    assert!(matches!(
        terrain::save_settings(&mut connection, 1, &invalid, T0),
        Err(TerrainError::SettingsInvalid("gridDistanceM"))
    ));
    let (loaded, revision, updated) = terrain::load_settings(&connection).unwrap();
    assert!(loaded.enabled);
    assert_eq!((revision, updated), (1, Some(T0)));
}

#[test]
fn an_old_job_table_gains_the_terrain_kind_and_keeps_its_rows() {
    let lab = Lab::new("upgrade");
    {
        let connection = Connection::open(lab.db()).unwrap();
        // The table as L2-10 created it: no 'terrain' in the CHECK list.
        connection
            .execute_batch(
                "CREATE TABLE backup_jobs (
                    job_id TEXT PRIMARY KEY CHECK (length(job_id) = 36),
                    node TEXT NOT NULL CHECK (length(node) BETWEEN 1 AND 64),
                    kind TEXT NOT NULL CHECK (kind IN ('capture', 'restore', 'cleanup', 'schedules')),
                    request TEXT NOT NULL,
                    requested_by TEXT NOT NULL CHECK (length(requested_by) BETWEEN 1 AND 128),
                    idempotency_key TEXT UNIQUE CHECK (idempotency_key IS NULL OR length(idempotency_key) BETWEEN 1 AND 128),
                    state TEXT NOT NULL CHECK (state IN ('queued', 'claimed', 'succeeded', 'failed', 'cancelled')),
                    attempts INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
                    created_unix_ms INTEGER NOT NULL CHECK (created_unix_ms >= 0),
                    claimed_unix_ms INTEGER,
                    claim_session TEXT,
                    lease_until_unix_ms INTEGER,
                    plan_subjects TEXT NOT NULL DEFAULT '[]',
                    finished_unix_ms INTEGER,
                    outcome TEXT,
                    result TEXT
                ) STRICT;",
            )
            .unwrap();
        let request: JobRequest =
            serde_json::from_value(json!({"kind": "capture", "node": "node-a", "entityId": "1"}))
                .unwrap();
        connection
            .execute(
                "INSERT INTO backup_jobs (job_id, node, kind, request, requested_by, idempotency_key, state, created_unix_ms)
                 VALUES ('job-00000000000000000000000000000001', 'node-a', 'capture', ?1, 'operator', 'old-key', 'queued', 5)",
                [serde_json::to_string(&request).unwrap()],
            )
            .unwrap();
        assert!(
            connection
                .execute(
                    "INSERT INTO backup_jobs (job_id, node, kind, request, requested_by, state, created_unix_ms)
                     VALUES ('job-00000000000000000000000000000002', 'node-a', 'terrain', '{}', 'operator', 'queued', 6)",
                    [],
                )
                .is_err(),
            "the old table refuses the new kind"
        );
    }
    let mut store = lab.store();
    let old = store.get("job-00000000000000000000000000000001").unwrap();
    assert_eq!(
        (old.kind.as_str(), old.state.as_str()),
        ("capture", "queued")
    );
    // The idempotency key survived the copy.
    let replay: JobRequest =
        serde_json::from_value(json!({"kind": "capture", "node": "node-a", "entityId": "1"}))
            .unwrap();
    let (again, replayed) = store
        .create(&replay, "operator", Some("old-key"), T0)
        .unwrap();
    assert!(replayed);
    assert_eq!(again.job_id, old.job_id);
    // And a terrain job is accepted now (the old job is cancelled first so the
    // node claims the preview); opening again is a no-op.
    store.cancel(&old.job_id, T0).unwrap();
    finished_preview(&lab, &mut store, T0);
    drop(lab.store());
}

#[test]
fn cell_ids_match_the_plugin_shape() {
    assert!(terrain::is_cell_id("v126263651061047623-0-64-128-s64"));
    for bad in [
        "",
        "v0-0-0-0-s64",
        "v7-0-0-0-s48",
        "v7-0-0-0-s2048",
        "v7-0-0-s64",
        "v7--1-0-0-s64",
        "x7-0-0-0-s64",
        "v7-0-0-0-64",
        "v7-0-0-0-s64-x",
        "../v7-0-0-0-s64",
    ] {
        assert!(!terrain::is_cell_id(bad), "{bad}");
    }
}

#[test]
fn preview_is_allowed_while_disabled_but_apply_is_not() {
    let lab = Lab::new("disabled");
    let mut store = lab.store();
    let preview = finished_preview(&lab, &mut store, T0);
    let job = store.get(&preview).unwrap();
    assert_eq!(job.request["settingsRevision"], 0);
    assert_eq!(job.request["settings"]["gridDistanceM"], 50.0);
    assert!(matches!(
        create(
            &lab,
            &mut store,
            None,
            json!({"node": "node-a", "mode": "apply", "previewJobId": preview}),
            T0 + 2000
        ),
        Err(TerrainError::Disabled)
    ));
}

#[test]
fn apply_takes_only_resettable_cells_in_the_nodes_own_sector() {
    let lab = Lab::new("sector");
    let map = map();
    enable(&lab, |_| {});
    let mut store = lab.store();
    let preview = finished_preview(&lab, &mut store, T0);

    // The operator view: sectors and the outside-sector cell.
    let view = terrain::job_view(Some(&map), &store.get(&preview).unwrap());
    assert_eq!(view["preview"]["resettableInOwnSector"], 2);
    let cells = view["preview"]["cells"].as_array().unwrap();
    let far = cells.iter().find(|c| c["id"] == "v7-128-0-0-s64").unwrap();
    assert_eq!(far["sector"], "far");
    assert_eq!(far["inOwnSector"], false);
    assert_eq!(far["reasons"], json!(["outside-sector"]));
    let sectors = view["preview"]["sectors"].as_array().unwrap();
    let home = sectors.iter().find(|s| s["sector"] == "home").unwrap();
    assert_eq!(home["resetCells"], 2);
    assert_eq!(home["keptCells"], 1);
    assert_eq!(
        sectors.iter().find(|s| s["sector"] == "far").unwrap()["keptCells"],
        1
    );

    let apply = create(
        &lab,
        &mut store,
        Some(&map),
        json!({"node": "node-a", "mode": "apply", "previewJobId": preview}),
        T0 + 2000,
    )
    .unwrap();
    assert_eq!(apply.kind, "terrain");
    assert_eq!(apply.request["mode"], "apply");
    assert_eq!(
        apply.request["cells"],
        json!([{"id": "v7-0-0-0-s64"}, {"id": "v7-64-0-0-s64"}])
    );
    assert_eq!(apply.request["previewJobId"], json!(preview));

    // One apply per node at a time.
    match create(
        &lab,
        &mut store,
        Some(&map),
        json!({"node": "node-a", "mode": "apply", "previewJobId": preview}),
        T0 + 3000,
    ) {
        Err(TerrainError::ApplyActive(job)) => assert_eq!(job, apply.job_id),
        other => panic!("{other:?}"),
    }
}

#[test]
fn apply_refuses_stale_changed_foreign_or_unknown() {
    let lab = Lab::new("refusals");
    let map = map();
    enable(&lab, |_| {});
    let mut store = lab.store();
    let preview = finished_preview(&lab, &mut store, T0);
    let apply = |store: &mut BackupJobStore, body: Value, now: u64| {
        create(&lab, store, Some(&map), body, now)
    };

    // A cell the preview did not offer for reset (protected, or another sector's).
    for id in ["v7-192-0-0-s64", "v7-128-0-0-s64", "v9-0-0-0-s64"] {
        match apply(
            &mut store,
            json!({"node": "node-a", "mode": "apply", "previewJobId": preview, "cells": [id]}),
            T0 + 2000,
        ) {
            Err(TerrainError::CellNotInPreview(cell)) => assert_eq!(cell, id),
            other => panic!("{id}: {other:?}"),
        }
    }
    // Too old.
    assert!(matches!(
        apply(
            &mut store,
            json!({"node": "node-a", "mode": "apply", "previewJobId": preview}),
            T0 + 1000 + PREVIEW_MAX_AGE_MS + 1
        ),
        Err(TerrainError::PreviewStale)
    ));
    // Another node's preview.
    assert!(matches!(
        apply(
            &mut store,
            json!({"node": "node-b", "mode": "apply", "previewJobId": preview}),
            T0 + 2000
        ),
        Err(TerrainError::Disabled | TerrainError::PreviewUnusable("other-node"))
    ));
    // Unknown preview; a non-terrain job.
    assert!(matches!(
        apply(
            &mut store,
            json!({"node": "node-a", "mode": "apply", "previewJobId": "job-ffffffffffffffffffffffffffffffff"}),
            T0 + 2000
        ),
        Err(TerrainError::PreviewNotFound)
    ));
    let capture: JobRequest =
        serde_json::from_value(json!({"kind": "capture", "node": "node-a", "entityId": "1"}))
            .unwrap();
    let (other, _) = store.create(&capture, "operator", None, T0).unwrap();
    assert!(matches!(
        apply(
            &mut store,
            json!({"node": "node-a", "mode": "apply", "previewJobId": other.job_id}),
            T0 + 2000
        ),
        Err(TerrainError::PreviewUnusable("not-a-terrain-job"))
    ));
    // The settings changed since the preview: preview again.
    enable(&lab, |s| s.rules.grid_distance_m = 80.0);
    assert!(matches!(
        apply(
            &mut store,
            json!({"node": "node-a", "mode": "apply", "previewJobId": preview}),
            T0 + 2000
        ),
        Err(TerrainError::SettingsChanged)
    ));
    // A preview may not carry cells.
    assert!(matches!(
        apply(
            &mut store,
            json!({"node": "node-a", "mode": "preview", "cells": ["v7-0-0-0-s64"]}),
            T0 + 2000
        ),
        Err(TerrainError::Invalid("cells"))
    ));
}

#[test]
fn job_validation_guards_what_reaches_a_node() {
    let lab = Lab::new("validate");
    let mut store = lab.store();
    let rules = serde_json::to_value(terrain::TerrainRules::default()).unwrap();
    let base = |extra: Value| {
        let mut request =
            json!({"kind": "terrain", "node": "node-a", "settings": rules, "settingsRevision": 1});
        for (key, value) in extra.as_object().unwrap() {
            request[key] = value.clone();
        }
        serde_json::from_value::<JobRequest>(request).unwrap()
    };
    let invalid = |store: &mut BackupJobStore, request: JobRequest, field: &str| match store
        .create(&request, "operator", None, T0)
    {
        Err(JobError::Invalid(f)) => assert_eq!(f, field),
        other => panic!("{field}: {other:?}"),
    };
    invalid(&mut store, base(json!({"mode": "reset"})), "mode");
    invalid(
        &mut store,
        base(json!({"mode": "apply", "cells": [{"id": "v7-0-0-0-s64"}]})),
        "previewJobId",
    );
    invalid(
        &mut store,
        base(json!({"mode": "apply", "previewJobId": "job-00000000000000000000000000000001"})),
        "cells",
    );
    invalid(
        &mut store,
        base(
            json!({"mode": "apply", "previewJobId": "job-00000000000000000000000000000001", "cells": [{"id": "../x"}]}),
        ),
        "cells.id",
    );
    let mut loose = base(json!({"mode": "preview"}));
    if let JobRequest::Terrain { settings, .. } = &mut loose {
        settings.grid_distance_m = 1.0;
    }
    invalid(&mut store, loose, "gridDistanceM");
    assert!(
        store
            .create(&base(json!({"mode": "preview"})), "operator", None, T0)
            .is_ok()
    );
}

#[test]
fn a_schedule_only_queues_previews_for_enabled_nodes_once_per_slot() {
    let lab = Lab::new("schedule");
    let mut store = lab.store();
    let nodes = vec!["alpha".to_string(), "beta".to_string()];
    // No schedule: nothing.
    assert!(
        terrain::scheduled_previews(&mut store, &lab.connection(), &nodes, T0)
            .unwrap()
            .is_empty()
    );
    enable(&lab, |s| {
        s.schedule = Some(TerrainSchedule {
            preview_every_minutes: 60,
        });
        s.nodes.insert(
            "beta".into(),
            NodeOverride {
                enabled: Some(false),
                ..NodeOverride::default()
            },
        );
    });
    let first = terrain::scheduled_previews(&mut store, &lab.connection(), &nodes, T0).unwrap();
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].node, "alpha");
    assert_eq!(first[0].request["mode"], "preview");
    assert_eq!(first[0].requested_by, "scheduler");
    assert!(
        terrain::scheduled_previews(&mut store, &lab.connection(), &nodes, T0 + 60_000)
            .unwrap()
            .is_empty(),
        "same slot"
    );
    assert_eq!(
        terrain::scheduled_previews(&mut store, &lab.connection(), &nodes, T0 + 3_600_000)
            .unwrap()
            .len(),
        1
    );
    // Never an apply.
    assert!(
        store
            .list(None, None, 500)
            .unwrap()
            .iter()
            .all(|job| job.request["mode"] == "preview")
    );
}
