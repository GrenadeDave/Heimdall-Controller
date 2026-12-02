//! L2-12: block refresh settings (preview first), swap validation against the
//! node catalogs, the sweep's preview-then-apply rules, the audit trail and the
//! job-table upgrade.

use heimdall_authority::ClusterId;
use heimdall_controller::AuthorityStore;
use heimdall_controller::backup_jobs::{BackupJobStore, JobError, JobRequest, JobView};
use heimdall_controller::refresh::{
    self, CreateRefreshJob, NodeOverride, PREVIEW_MAX_AGE_MS, RefreshError, RefreshMode,
    RefreshSettings, SwapRule,
};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::num::NonZeroU128;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

const T0: u64 = 1_760_300_000_000;
static NEXT: AtomicU32 = AtomicU32::new(0);

struct Lab(PathBuf);

impl Lab {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "heimdall-refresh-{name}-{}-{}",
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
        connection.execute_batch(refresh::MIGRATION).unwrap();
        connection
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn save(lab: &Lab, settings: &RefreshSettings) -> Result<u64, RefreshError> {
    let mut connection = lab.connection();
    let revision = refresh::load_settings(&connection).unwrap().revision;
    refresh::save_settings(&mut connection, revision, settings, "operator", T0)
}

fn preview_on() -> RefreshSettings {
    RefreshSettings {
        enabled: true,
        ..Default::default()
    }
}

fn apply_on() -> RefreshSettings {
    RefreshSettings {
        enabled: true,
        mode: RefreshMode::Apply,
        ..Default::default()
    }
}

fn create(
    lab: &Lab,
    store: &mut BackupJobStore,
    request: Value,
    now: u64,
) -> Result<JobView, RefreshError> {
    let request: CreateRefreshJob = serde_json::from_value(request).unwrap();
    refresh::create_job(store, &lab.connection(), &request, "operator", None, now)
        .map(|(view, _)| view)
}

/// Claim and finish the node's next job with `result` (JobOps.Summarize shape).
fn finish(store: &mut BackupJobStore, job: &JobView, result: Value, now: u64) {
    let claimed = store.claim(&job.node, "session-1", now).unwrap().unwrap();
    assert_eq!(claimed.job_id, job.job_id);
    store
        .complete(
            &job.job_id,
            "session-1",
            true,
            "refresh-done",
            &result,
            now + 1000,
        )
        .unwrap();
}

fn block(id: &str, grid: &str, size: [u32; 3], mounts: &str) -> Value {
    json!({"id": id, "name": id, "gridSize": grid, "size": size, "mounts": mounts, "public": true, "inventoryM3": 1.0})
}

/// A finished catalog job for `node`.
fn catalog(lab: &Lab, store: &mut BackupJobStore, node: &str) {
    let job = create(lab, store, json!({"node": node, "mode": "catalog"}), T0).unwrap();
    let blocks = json!([
        block(
            "CargoContainer/LargeBlockSmallContainer",
            "Large",
            [1, 1, 1],
            "aaa"
        ),
        block(
            "MyObjectBuilder_CargoContainer/ModSmallContainer",
            "Large",
            [1, 1, 1],
            "aaa"
        ),
        block(
            "CargoContainer/LargeBlockLargeContainer",
            "Large",
            [3, 3, 3],
            "bbb"
        ),
        block(
            "CargoContainer/SmallBlockSmallContainer",
            "Small",
            [1, 1, 1],
            "aaa"
        ),
        block("Assembler/LargeAssembler", "Large", [1, 1, 1], "aaa"),
        block("CargoContainer/OddMounts", "Large", [1, 1, 1], "ccc"),
    ]);
    finish(
        store,
        &job,
        json!({"ops": [{"op": "refresh-catalog", "outcome": "ok", "catalog": {"schema": "heimdall.refresh.catalog/1", "blocks": blocks}}]}),
        T0,
    );
}

fn rule(from: &str, to: &str) -> SwapRule {
    SwapRule {
        from: from.into(),
        to: to.into(),
        sources: None,
    }
}

/// A finished sweep preview on node-a that found grids 101 and 102 (103: overfill only).
fn sweep_preview(lab: &Lab, store: &mut BackupJobStore, now: u64) -> String {
    let job = create(
        lab,
        store,
        json!({"node": "node-a", "mode": "sweep-preview"}),
        now,
    )
    .unwrap();
    let row = |grid: &str, fixed: u32, overfills: u32| json!({"grid": grid, "gridName": format!("g{grid}"), "inventoriesFixed": fixed, "overfills": overfills, "details": []});
    finish(
        store,
        &job,
        json!({"ops": [{"op": "refresh-sweep", "outcome": "previewed", "sweep": {
            "schema": "heimdall.refresh.sweep/1", "mode": "preview",
            "counts": {"grids": 9, "inventoriesFixed": 5, "overfills": 1},
            "grids": [row("101", 3, 0), row("102", 2, 0), row("103", 0, 1)],
        }}]}),
        now,
    );
    job.job_id
}

#[test]
fn settings_default_off_in_preview_and_refuse_bad_values() {
    let defaults = RefreshSettings::default();
    assert!(!defaults.enabled, "off by default");
    assert_eq!(
        defaults.mode,
        RefreshMode::Preview,
        "preview when first enabled"
    );
    assert!(defaults.refresh_inventories);
    assert!(defaults.validate().is_ok());
    let bad = |change: fn(&mut RefreshSettings), field: &str| {
        let mut s = RefreshSettings::default();
        change(&mut s);
        assert_eq!(s.validate(), Err(field), "{field}");
    };
    bad(
        |s| {
            s.sources.insert("teleporter".into(), true);
        },
        "sources",
    );
    bad(
        |s| s.swaps.push(rule("NoSlash", "CargoContainer/B")),
        "swaps.id",
    );
    bad(
        |s| s.swaps.push(rule("A/B/C", "CargoContainer/B")),
        "swaps.id",
    );
    bad(
        |s| {
            s.swaps.push(SwapRule {
                from: "CargoContainer/A".into(),
                to: "CargoContainer/B".into(),
                sources: Some(vec!["warp".into()]),
            })
        },
        "swaps.sources",
    );
    bad(
        |s| {
            s.nodes.insert("Not A Node".into(), NodeOverride::default());
        },
        "nodes.key",
    );
    bad(
        |s| s.schema = "heimdall.refresh.settings/2".into(),
        "schema",
    );
    assert!(
        serde_json::from_value::<RefreshSettings>(json!({"enabled": true, "speed": 3})).is_err()
    );
    assert!(serde_json::from_value::<RefreshSettings>(json!({"mode": "yolo"})).is_err());
}

#[test]
fn apply_is_refused_until_a_preview_revision_was_saved() {
    let lab = Lab::new("preview-first");
    assert!(matches!(
        save(&lab, &apply_on()),
        Err(RefreshError::PreviewFirst)
    ));
    // A node override that applies counts too.
    let mut sneaky = RefreshSettings::default();
    sneaky.nodes.insert(
        "beta".into(),
        NodeOverride {
            enabled: Some(true),
            mode: Some(RefreshMode::Apply),
        },
    );
    assert!(matches!(
        save(&lab, &sneaky),
        Err(RefreshError::PreviewFirst)
    ));
    assert_eq!(save(&lab, &preview_on()).unwrap(), 1);
    assert_eq!(
        save(&lab, &apply_on()).unwrap(),
        2,
        "apply after a preview revision"
    );
    let stored = refresh::load_settings(&lab.connection()).unwrap();
    assert!(stored.ever_previewed);
    assert_eq!(stored.settings.mode, RefreshMode::Apply);
    // Optimistic concurrency, as for terrain.
    let mut connection = lab.connection();
    match refresh::save_settings(&mut connection, 1, &preview_on(), "operator", T0) {
        Err(RefreshError::RevisionConflict { current }) => assert_eq!(current, 2),
        other => panic!("{other:?}"),
    }
}

#[test]
fn node_settings_carry_the_effective_mode_and_revision() {
    let mut settings = preview_on();
    settings.sources.insert("paste".into(), false);
    settings
        .swaps
        .push(rule("CargoContainer/A", "CargoContainer/B"));
    settings.nodes.insert(
        "beta".into(),
        NodeOverride {
            enabled: Some(false),
            mode: None,
        },
    );
    assert_eq!(settings.effective("alpha"), (true, RefreshMode::Preview));
    assert_eq!(settings.effective("beta"), (false, RefreshMode::Preview));
    let alpha = settings.for_node("alpha", 7);
    assert_eq!(alpha["schema"], "heimdall.refresh.settings/1");
    assert_eq!(alpha["enabled"], true);
    assert_eq!(alpha["mode"], "preview");
    assert_eq!(alpha["revision"], 7);
    assert_eq!(alpha["sources"]["paste"], false);
    assert_eq!(alpha["swaps"][0]["from"], "CargoContainer/A");
    assert!(
        alpha["swaps"][0].get("sources").is_none(),
        "absent: the plugin's default sources"
    );
    assert_eq!(settings.for_node("beta", 7)["enabled"], false);
}

#[test]
fn swaps_are_checked_against_every_node_catalog() {
    let lab = Lab::new("swaps");
    let mut store = lab.store();
    let rules = vec![rule(
        "CargoContainer/LargeBlockSmallContainer",
        "CargoContainer/ModSmallContainer",
    )];
    assert!(matches!(
        refresh::validate_swaps(&store, &rules),
        Err(RefreshError::CatalogMissing)
    ));
    assert!(
        refresh::validate_swaps(&store, &[]).is_ok(),
        "no rules, no catalog needed"
    );
    catalog(&lab, &mut store, "node-a");
    catalog(&lab, &mut store, "node-b");
    let report = refresh::validate_swaps(&store, &rules).unwrap();
    assert_eq!(report["nodes"]["node-a"]["rules"][0]["accepted"], true);
    assert_eq!(report["nodes"]["node-b"]["rules"][0]["accepted"], true);

    let incompatible = vec![
        rule(
            "CargoContainer/LargeBlockSmallContainer",
            "CargoContainer/LargeBlockLargeContainer",
        ),
        rule(
            "CargoContainer/SmallBlockSmallContainer",
            "Assembler/LargeAssembler",
        ),
        rule(
            "CargoContainer/LargeBlockLargeContainer",
            "CargoContainer/OddMounts",
        ),
        rule("CargoContainer/OddMounts", "CargoContainer/Nowhere"),
    ];
    let Err(RefreshError::SwapsRefused(report)) = refresh::validate_swaps(&store, &incompatible)
    else {
        panic!("incompatible swaps must be refused");
    };
    let reasons: Vec<&str> = report["nodes"]["node-a"]["rules"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["reason"].as_str().unwrap_or("ok"))
        .collect();
    assert_eq!(
        reasons,
        [
            "block-size-differs",
            "type-differs",
            // 3x3x3 to 1x1x1: refused for its size before the chain check.
            "block-size-differs",
            "to-unknown"
        ]
    );
    let chained = vec![
        rule(
            "CargoContainer/LargeBlockSmallContainer",
            "CargoContainer/ModSmallContainer",
        ),
        rule(
            "CargoContainer/ModSmallContainer",
            "CargoContainer/LargeBlockSmallContainer",
        ),
    ];
    assert!(matches!(
        refresh::validate_swaps(&store, &chained),
        Err(RefreshError::SwapsRefused(_))
    ));
    let grid_size = vec![rule(
        "CargoContainer/LargeBlockSmallContainer",
        "CargoContainer/SmallBlockSmallContainer",
    )];
    let Err(RefreshError::SwapsRefused(report)) = refresh::validate_swaps(&store, &grid_size)
    else {
        panic!("grid size");
    };
    assert_eq!(
        report["nodes"]["node-b"]["rules"][0]["reason"],
        "grid-size-differs"
    );
}

#[test]
fn saving_queues_one_configure_job_per_node_per_revision() {
    let lab = Lab::new("configure");
    let mut store = lab.store();
    let nodes = vec!["node-a".to_owned(), "node-b".to_owned()];
    save(&lab, &preview_on()).unwrap();
    let first =
        refresh::configure_all(&mut store, &lab.connection(), &nodes, "operator", T0).unwrap();
    assert_eq!(first.len(), 2);
    let again =
        refresh::configure_all(&mut store, &lab.connection(), &nodes, "operator", T0).unwrap();
    assert_eq!(first, again, "idempotent per revision");
    let job = store.get(&first[0]).unwrap();
    assert_eq!(job.kind, "refresh");
    assert_eq!(job.request["mode"], "configure");
    assert_eq!(job.request["settings"]["enabled"], true);
    assert_eq!(job.request["settings"]["revision"], 1);
    assert_eq!(job.request["settingsRevision"], 1);
    save(&lab, &apply_on()).unwrap();
    let next =
        refresh::configure_all(&mut store, &lab.connection(), &nodes, "operator", T0).unwrap();
    assert_ne!(first, next, "a new revision configures again");
    let audit = refresh::audit_page(&lab.connection(), 50).unwrap();
    let actions: Vec<&str> = audit
        .iter()
        .map(|a| a["action"].as_str().unwrap())
        .collect();
    assert_eq!(
        actions.iter().filter(|a| **a == "settings-saved").count(),
        2
    );
    assert_eq!(
        actions.iter().filter(|a| **a == "configure-queued").count(),
        4,
        "a replayed job is not audited twice"
    );
    assert_eq!(audit[0]["detail"]["settingsRevision"], 2, "newest first");
}

#[test]
fn sweep_apply_needs_a_fresh_preview_of_the_same_revision() {
    let lab = Lab::new("sweep");
    let mut store = lab.store();
    // A preview is allowed while refresh is off; an apply is not.
    let preview = sweep_preview(&lab, &mut store, T0);
    assert!(matches!(
        create(
            &lab,
            &mut store,
            json!({"node": "node-a", "mode": "sweep-apply", "previewJobId": preview}),
            T0 + 5000
        ),
        Err(RefreshError::Disabled)
    ));
    save(&lab, &preview_on()).unwrap();
    // The preview was made under revision 0: the settings changed since.
    assert!(matches!(
        create(
            &lab,
            &mut store,
            json!({"node": "node-a", "mode": "sweep-apply", "previewJobId": preview}),
            T0 + 5000
        ),
        Err(RefreshError::SettingsChanged)
    ));
    let preview = sweep_preview(&lab, &mut store, T0 + 10_000);
    assert!(matches!(
        create(
            &lab,
            &mut store,
            json!({"node": "node-a", "mode": "sweep-apply", "previewJobId": preview}),
            T0 + 11_000 + PREVIEW_MAX_AGE_MS + 1
        ),
        Err(RefreshError::PreviewStale)
    ));
    assert!(
        matches!(
            create(&lab, &mut store, json!({"node": "node-a", "mode": "sweep-apply", "previewJobId": preview, "grids": ["103"]}), T0 + 20_000),
            Err(RefreshError::GridNotInPreview(id)) if id == "103"
        ),
        "an overfill-only grid has nothing to apply"
    );
    assert!(matches!(
        create(
            &lab,
            &mut store,
            json!({"node": "node-b", "mode": "sweep-apply", "previewJobId": preview}),
            T0 + 20_000
        ),
        Err(RefreshError::PreviewUnusable("other-node"))
    ));
    assert!(matches!(
        create(
            &lab,
            &mut store,
            json!({"node": "node-a", "mode": "sweep-apply", "previewJobId": "job-00000000000000000000000000000009"}),
            T0 + 20_000
        ),
        Err(RefreshError::PreviewNotFound)
    ));
    let apply = create(
        &lab,
        &mut store,
        json!({"node": "node-a", "mode": "sweep-apply", "previewJobId": preview}),
        T0 + 20_000,
    )
    .unwrap();
    assert_eq!(apply.request["grids"], json!(["101", "102"]));
    assert!(matches!(
        create(&lab, &mut store, json!({"node": "node-a", "mode": "sweep-apply", "previewJobId": preview, "grids": ["101"]}), T0 + 21_000),
        Err(RefreshError::ApplyActive(id)) if id == apply.job_id
    ));
    // Only an apply names grids.
    assert!(matches!(
        create(
            &lab,
            &mut store,
            json!({"node": "node-a", "mode": "status", "grids": ["101"]}),
            T0
        ),
        Err(RefreshError::Invalid("grids"))
    ));
    assert!(matches!(
        create(
            &lab,
            &mut store,
            json!({"node": "node-a", "mode": "teleport"}),
            T0
        ),
        Err(RefreshError::Invalid("mode"))
    ));
    let view = refresh::job_view(&store.get(&preview).unwrap());
    assert_eq!(view["schema"], "heimdall.refresh.job/1");
    assert_eq!(view["sweep"]["counts"]["inventoriesFixed"], 5);
}

#[test]
fn job_validation_guards_what_reaches_a_node() {
    let lab = Lab::new("validate");
    let mut store = lab.store();
    let raw = |value: Value| serde_json::from_value::<JobRequest>(value).unwrap();
    let refused = |store: &mut BackupJobStore, request: JobRequest, field: &str| match store
        .create(&request, "operator", None, T0)
    {
        Err(JobError::Invalid(f)) => assert_eq!(f, field),
        other => panic!("{field}: {other:?}"),
    };
    refused(
        &mut store,
        raw(
            json!({"kind": "refresh", "node": "node-a", "mode": "configure", "settingsRevision": 1}),
        ),
        "settings",
    );
    refused(
        &mut store,
        raw(
            json!({"kind": "refresh", "node": "node-a", "mode": "configure", "settingsRevision": 1, "settings": {"schema": "other"}}),
        ),
        "settings",
    );
    refused(
        &mut store,
        raw(
            json!({"kind": "refresh", "node": "node-a", "mode": "status", "settingsRevision": 1, "settings": {"schema": "heimdall.refresh.settings/1"}}),
        ),
        "settings",
    );
    refused(
        &mut store,
        raw(
            json!({"kind": "refresh", "node": "node-a", "mode": "sweep-apply", "settingsRevision": 1, "previewJobId": "job-00000000000000000000000000000001"}),
        ),
        "grids",
    );
    refused(
        &mut store,
        raw(
            json!({"kind": "refresh", "node": "node-a", "mode": "sweep-apply", "settingsRevision": 1, "previewJobId": "job-00000000000000000000000000000001", "grids": ["12a"]}),
        ),
        "grids.id",
    );
    refused(
        &mut store,
        raw(
            json!({"kind": "refresh", "node": "node-a", "mode": "sweep-apply", "settingsRevision": 1, "previewJobId": "nope", "grids": ["12"]}),
        ),
        "previewJobId",
    );
    refused(
        &mut store,
        raw(
            json!({"kind": "refresh", "node": "node-a", "mode": "sweep-preview", "settingsRevision": 1, "grids": ["12"]}),
        ),
        "grids",
    );
    refused(
        &mut store,
        raw(json!({"kind": "refresh", "node": "node-a", "mode": "erase", "settingsRevision": 1})),
        "mode",
    );
    assert!(
        store
            .create(
                &raw(json!({"kind": "refresh", "node": "node-a", "mode": "catalog", "settingsRevision": 0})),
                "operator",
                None,
                T0
            )
            .is_ok()
    );
}

#[test]
fn an_l2_11_job_table_gains_the_refresh_kind_and_keeps_its_rows() {
    let lab = Lab::new("upgrade");
    {
        let connection = Connection::open(lab.db()).unwrap();
        // The table as L2-11 created it: 'terrain' but no 'refresh'.
        connection
            .execute_batch(
                "CREATE TABLE backup_jobs (
                    job_id TEXT PRIMARY KEY CHECK (length(job_id) = 36),
                    node TEXT NOT NULL CHECK (length(node) BETWEEN 1 AND 64),
                    kind TEXT NOT NULL CHECK (kind IN ('capture', 'restore', 'cleanup', 'schedules', 'terrain')),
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
        connection
            .execute(
                "INSERT INTO backup_jobs (job_id, node, kind, request, requested_by, idempotency_key, state, created_unix_ms)
                 VALUES ('job-00000000000000000000000000000001', 'node-a', 'terrain', ?1, 'operator', 'terrain-key', 'queued', 5)",
                [json!({"kind": "terrain", "node": "node-a", "mode": "preview", "settings": {}, "settingsRevision": 0}).to_string()],
            )
            .unwrap();
        assert!(
            connection
                .execute(
                    "INSERT INTO backup_jobs (job_id, node, kind, request, requested_by, state, created_unix_ms)
                     VALUES ('job-00000000000000000000000000000002', 'node-a', 'refresh', '{}', 'operator', 'queued', 6)",
                    [],
                )
                .is_err(),
            "the L2-11 table refuses the new kind"
        );
    }
    let mut store = lab.store();
    let old = store.get("job-00000000000000000000000000000001").unwrap();
    assert_eq!(
        (old.kind.as_str(), old.state.as_str()),
        ("terrain", "queued")
    );
    let request: JobRequest = serde_json::from_value(
        json!({"kind": "refresh", "node": "node-a", "mode": "status", "settingsRevision": 0}),
    )
    .unwrap();
    let (job, _) = store
        .create(&request, "operator", Some("refresh-key"), T0)
        .unwrap();
    assert_eq!(job.kind, "refresh");
    // The idempotency index survived the copy.
    let (same, replayed) = store
        .create(&request, "operator", Some("refresh-key"), T0)
        .unwrap();
    assert!(replayed);
    assert_eq!(same.job_id, job.job_id);
}

/// L3-13: one save in the app stored 3 identical revisions. Saving settings
/// equal to the stored ones is a no-op: same revision, no audit row, even when
/// the repeat carries the older revision (a retry after a lost reply).
#[test]
fn saving_identical_settings_is_a_no_op() {
    let lab = Lab::new("unchanged");
    let audit_rows = |lab: &Lab| -> i64 {
        lab.connection()
            .query_row("SELECT COUNT(*) FROM refresh_audit", [], |row| row.get(0))
            .unwrap()
    };
    let mut connection = lab.connection();
    assert_eq!(
        refresh::save_settings_if_changed(&mut connection, 0, &preview_on(), "operator", T0)
            .unwrap(),
        (1, false)
    );
    let rows = audit_rows(&lab);
    assert_eq!(
        refresh::save_settings_if_changed(&mut connection, 1, &preview_on(), "operator", T0 + 1)
            .unwrap(),
        (1, true),
        "same body, current revision"
    );
    assert_eq!(
        refresh::save_settings_if_changed(&mut connection, 0, &preview_on(), "operator", T0 + 2)
            .unwrap(),
        (1, true),
        "same body, the older revision: unchanged, not a conflict"
    );
    assert_eq!(audit_rows(&lab), rows, "no audit row for a no-op");
    let stored = refresh::load_settings(&lab.connection()).unwrap();
    assert_eq!(stored.revision, 1);
    assert_eq!(
        stored.updated_unix_ms,
        Some(T0),
        "the stored time is the real save's"
    );

    // A real change still saves, and a stale revision with a real change still conflicts.
    assert_eq!(
        refresh::save_settings_if_changed(&mut connection, 1, &apply_on(), "operator", T0 + 3)
            .unwrap(),
        (2, false)
    );
    assert_eq!(audit_rows(&lab), rows + 1);
    match refresh::save_settings_if_changed(&mut connection, 1, &preview_on(), "operator", T0 + 4) {
        Err(RefreshError::RevisionConflict { current }) => assert_eq!(current, 2),
        other => panic!("{other:?}"),
    }
    // The first save of the defaults (revision 0, nothing stored) is a real save.
    let fresh = Lab::new("unchanged-defaults");
    let mut connection = fresh.connection();
    assert_eq!(
        refresh::save_settings_if_changed(
            &mut connection,
            0,
            &RefreshSettings::default(),
            "operator",
            T0
        )
        .unwrap(),
        (1, false)
    );
}
