use heimdall_authority::ClusterId;
use heimdall_controller::AuthorityStore;
use heimdall_controller::backup_index::{BackupIndex, IndexError, MIGRATION_V6, ScheduleFile};
use heimdall_controller::cleanup_jobs::CleanupJobSet;
use heimdall_controller::cleanup_observation::CleanupObservation;
use rusqlite::Connection;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::num::NonZeroU128;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

const T0: u64 = 1_760_200_000_000;
const V6_TABLES: [&str; 4] = [
    "backup_archives",
    "backup_restores",
    "backup_schedules",
    "cleanup_actions",
];
static NEXT: AtomicU32 = AtomicU32::new(0);

struct Lab(PathBuf);

impl Lab {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "heimdall-backup-index-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn database(&self) -> PathBuf {
        self.0.join("authority.db")
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn cluster() -> ClusterId {
    ClusterId(NonZeroU128::new(1).unwrap())
}

fn fixture(path: &str) -> String {
    std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../verification/fixtures")
            .join(path),
    )
    .unwrap()
}

/// Every row of every table, in a stable order, as text: what "kept every
/// existing row" is checked against.
fn dump(path: &Path, skip: &[&str]) -> Vec<(String, usize, String)> {
    let connection = Connection::open(path).unwrap();
    let mut tables: Vec<String> = connection
        .prepare("SELECT name FROM sqlite_schema WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    tables.retain(|table| !skip.contains(&table.as_str()));
    tables
        .into_iter()
        .map(|table| {
            let mut statement = connection
                .prepare(&format!("SELECT * FROM \"{table}\" ORDER BY rowid"))
                .unwrap();
            let columns = statement.column_count();
            let mut hasher = Sha256::new();
            let mut rows = 0;
            let mut query = statement.query([]).unwrap();
            while let Some(row) = query.next().unwrap() {
                rows += 1;
                for column in 0..columns {
                    let value: rusqlite::types::Value = row.get(column).unwrap();
                    hasher.update(format!("{value:?}\u{1f}").as_bytes());
                }
                hasher.update(b"\x1e");
            }
            let digest: String = hasher
                .finalize()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            (table, rows, digest)
        })
        .collect()
}

#[test]
fn v5_to_v6_keeps_every_existing_row_and_adds_empty_index_tables() {
    let lab = Lab::new("migrate");
    {
        let mut store = AuthorityStore::open(&lab.database(), cluster()).unwrap();
        let set: CleanupJobSet =
            serde_json::from_str(&fixture("cleanup-jobs.f20.v1.json")).unwrap();
        store.cleanup_apply_job_set(&set, T0).unwrap();
        let observation: CleanupObservation =
            serde_json::from_str(&fixture("cleanup-observation.f20.v1.json")).unwrap();
        store
            .cleanup_run_tick(&observation, T0 + 1_000, 20)
            .unwrap();
    }
    // Rewind to a v5 layout: drop the v6 tables, set the version back.
    {
        let connection = Connection::open(lab.database()).unwrap();
        for table in V6_TABLES {
            connection
                .execute_batch(&format!("DROP TABLE {table};"))
                .unwrap();
        }
        connection.pragma_update(None, "user_version", 5).unwrap();
    }
    let before = dump(&lab.database(), &[]);
    assert!(
        before.iter().any(|(_, rows, _)| *rows > 0),
        "fixture wrote rows"
    );
    assert!(matches!(
        BackupIndex::open(&lab.database()),
        Err(IndexError::NotMigrated { version: 5, .. })
    ));

    drop(AuthorityStore::open(&lab.database(), cluster()).unwrap());
    let after = dump(&lab.database(), &V6_TABLES);
    assert_eq!(before, after, "every pre-v6 table and row is unchanged");
    let connection = Connection::open(lab.database()).unwrap();
    let version: i32 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    // The store opens at its current version (v9 since L5-09 kits).
    assert_eq!(version, 9);
    let index = BackupIndex::open(&lab.database()).unwrap();
    for table in V6_TABLES {
        assert_eq!(index.count(table).unwrap(), 0, "{table}");
    }

    // Reopening a v6 store is a no-op.
    drop(AuthorityStore::open(&lab.database(), cluster()).unwrap());
    assert_eq!(dump(&lab.database(), &V6_TABLES), after);
}

#[test]
fn fresh_store_is_created_at_v6() {
    let lab = Lab::new("fresh");
    drop(AuthorityStore::open(&lab.database(), cluster()).unwrap());
    let index = BackupIndex::open(&lab.database()).unwrap();
    assert_eq!(index.count("backup_archives").unwrap(), 0);
    assert!(
        index.count("authority").is_err(),
        "count is limited to index tables"
    );
    assert!(MIGRATION_V6.contains("CREATE TABLE cleanup_actions"));
}

fn sha(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn write_archive(vault: &Path, id: &str, extra: serde_json::Value) {
    let dir = vault.join(id);
    std::fs::create_dir_all(dir.join("restores")).unwrap();
    std::fs::write(dir.join("payload.sbcPB"), id.as_bytes()).unwrap();
    let mut manifest = json!({
        "schema": "heimdall.backup.archive/1", "archiveId": id, "createdUnixMs": T0,
        "logicalGroupId": "g", "rootSourceEntityId": "1",
        "members": [{"logicalGridId": "l1", "sourceEntityId": "1", "name": "Red Miner", "blocks": 163}],
        "gridCount": 1, "blockCount": 163, "owner": "id:144115188075855881",
        "fingerprintVersion": 1, "identityDigest": "1".repeat(64), "structureDigest": "2".repeat(64),
        "payloadFile": "payload.sbcPB", "payloadSha256": sha(id.as_bytes()), "payloadBytes": id.len(),
        "requiredDefinitions": [], "verified": true, "verifiedUnixMs": T0 + 5, "linkType": "Physical",
        "subjectId": "group-a331d706606585c4"
    });
    for (key, value) in extra.as_object().unwrap() {
        manifest[key] = value.clone();
    }
    std::fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
}

#[test]
fn sync_indexes_the_vault_idempotently_and_marks_retired_archives() {
    let lab = Lab::new("sync");
    drop(AuthorityStore::open(&lab.database(), cluster()).unwrap());
    let root = lab.0.join("HeimdallBackup");
    let vault = root.join("vault");
    write_archive(&vault, "f19-red-miner", json!({}));
    write_archive(
        &vault,
        "s-red-1-100-1",
        json!({"scheduleId": "red", "slotUnixMs": T0 + 100}),
    );
    write_archive(
        &vault,
        "cl-live-2",
        json!({"cleanupRunId": "live", "owner": "nobody"}),
    );
    std::fs::write(
        vault.join("cl-live-2").join("removal.json"),
        json!({"archiveId": "cl-live-2", "removedUnixMs": T0 + 50}).to_string(),
    )
    .unwrap();
    std::fs::write(
        vault.join("cl-live-2").join("restores").join("cleanup-restore-1.json"),
        json!({"schema": "heimdall.backup.restore/1", "archiveId": "cl-live-2", "requestId": "cleanup-restore-1",
               "attempt": 1, "mode": "near-position", "state": "verified", "spawnedEntityIds": ["9"], "startedUnixMs": T0 + 60})
        .to_string(),
    )
    .unwrap();
    std::fs::create_dir_all(root.join("cleanup")).unwrap();
    std::fs::write(
        root.join("cleanup").join("live-remove.json"),
        json!({"schema": "heimdall.backup.cleanup-report/1", "runId": "live", "mode": "remove", "policyId": "policy-l2-live-small",
               "writtenUnixMs": T0 + 51, "candidates": [
                   {"subjectId": "group-a331d706606585c4", "decision": "removed", "archiveId": "cl-live-2", "removedEntityIds": ["84844223111426725"]},
                   {"subjectId": "group-x", "decision": "skipped", "reason": "owner-online"}]})
        .to_string(),
    )
    .unwrap();
    std::fs::create_dir_all(vault.join("Not.Safe")).unwrap();

    let mut index = BackupIndex::open(&lab.database()).unwrap();
    let first = index
        .sync_from_vault(&vault, "node-l2", T0 + 1_000)
        .unwrap();
    assert_eq!(first.archives_upserted, 3);
    assert_eq!(first.restores, 1);
    assert_eq!(first.cleanup_actions, 2);
    let second = index
        .sync_from_vault(&vault, "node-l2", T0 + 2_000)
        .unwrap();
    assert_eq!(second.archives_upserted, 3);
    assert_eq!(index.count("backup_archives").unwrap(), 3, "idempotent");

    let owner = index.archives_for_owner("id:144115188075855881").unwrap();
    assert_eq!(owner.len(), 2);
    assert_eq!(
        owner[0].archive_id, "s-red-1-100-1",
        "slot time orders scheduled archives"
    );
    assert_eq!(owner[0].reason, "scheduled");
    assert_eq!(owner[1].reason, "manual");
    let subject = index
        .archives_for_subject("group-a331d706606585c4")
        .unwrap();
    let cleaned = subject
        .iter()
        .find(|a| a.archive_id == "cl-live-2")
        .unwrap();
    assert!(cleaned.removed && cleaned.verified && !cleaned.retired);
    assert_eq!(cleaned.reason, "pre-cleanup");
    assert_eq!(
        index.cleanup_removals("live").unwrap(),
        vec![(
            "group-a331d706606585c4".to_string(),
            Some("cl-live-2".to_string())
        )]
    );

    // Retention removed a scheduled archive's folder: its row stays, retired.
    std::fs::remove_dir_all(vault.join("s-red-1-100-1")).unwrap();
    let third = index
        .sync_from_vault(&vault, "node-l2", T0 + 3_000)
        .unwrap();
    assert_eq!(third.archives_retired, 1);
    let schedule = index.archives_for_schedule("red").unwrap();
    assert_eq!(schedule.len(), 1);
    assert!(schedule[0].retired);
    assert_eq!(
        index.count("backup_archives").unwrap(),
        3,
        "rows are never deleted"
    );
}

#[test]
fn schedule_import_versions_changes_and_rejects_bad_definitions() {
    let lab = Lab::new("schedules");
    drop(AuthorityStore::open(&lab.database(), cluster()).unwrap());
    let mut index = BackupIndex::open(&lab.database()).unwrap();
    let mut file: ScheduleFile = serde_json::from_value(json!({
        "schema": "heimdall.backup.schedules/1",
        "schedules": [
            {"id": "red-faction", "scope": "faction", "subject": "faction:RED", "intervalMs": 3_600_000, "keepCount": 2, "keepAgeMs": 86_400_000, "enabled": true},
            {"id": "owner-881", "scope": "player", "subject": "id:144115188075855881", "intervalMs": 600_000, "keepCount": 3}
        ]
    }))
    .unwrap();
    assert!(
        !file.enabled && !file.unattended,
        "global switches default off"
    );
    assert_eq!(index.import_schedules(&file, T0).unwrap(), 2);
    assert_eq!(index.import_schedules(&file, T0 + 1).unwrap(), 2);
    file.schedules[0].keep_count = Some(4);
    index.import_schedules(&file, T0 + 2).unwrap();
    let connection = Connection::open(lab.database()).unwrap();
    let revisions: Vec<(String, i64)> = connection
        .prepare("SELECT schedule_id, revision FROM backup_schedules ORDER BY schedule_id")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        revisions,
        vec![("owner-881".into(), 1), ("red-faction".into(), 2)]
    );

    for bad in [
        json!({"id": "x", "scope": "galaxy", "subject": "s", "intervalMs": 1}),
        json!({"id": "x", "scope": "player", "subject": "s", "intervalMs": 0}),
        json!({"id": "x", "scope": "player", "subject": "s", "intervalMs": 1, "keepCount": 0}),
        json!({"id": "../x", "scope": "player", "subject": "s", "intervalMs": 1}),
    ] {
        let file: ScheduleFile = serde_json::from_value(
            json!({"schema": "heimdall.backup.schedules/1", "schedules": [bad]}),
        )
        .unwrap();
        assert!(matches!(
            index.import_schedules(&file, T0),
            Err(IndexError::InvalidSchedules(_))
        ));
    }
}
