use heimdall_authority::ClusterId;
use heimdall_controller::AuthorityStore;
use heimdall_controller::backup::{
    BackupConfig, BackupError, ENGINE_CHECKS, inspect_archive, is_safe_id, list_archives, routes,
};
use heimdall_controller::bridge::Gate;
use std::num::NonZeroU128;
use std::sync::Arc;
use std::time::Duration;

const TOKEN: &str = "operator-token-for-backup-route-tests-0123456789";

fn gate() -> Arc<Gate> {
    Arc::new(Gate::new(
        ClusterId(NonZeroU128::new(1).unwrap()),
        Some(TOKEN),
        vec!["127.0.0.1".into()],
        Vec::new(),
        Vec::new(),
    ))
}

fn config(vault: Option<PathBuf>, index: Option<PathBuf>) -> BackupConfig {
    BackupConfig {
        vault,
        jobs: index.clone(),
        index,
        node: "node-l2".into(),
        sync_interval: Duration::from_millis(200),
        extra_vaults: Vec::new(),
    }
}
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

static NEXT: AtomicU32 = AtomicU32::new(0);

struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "heimdall-backup-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&path).expect("scratch");
        Scratch(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn sha(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Shape written by Heimdall.Native.Backup (JavaScriptSerializer output).
fn manifest(id: &str, payload: &[u8], verified: bool) -> Value {
    json!({
        "schema": "heimdall.backup.archive/1",
        "archiveId": id,
        "createdUnixMs": 1_764_331_200_000u64,
        "world": {"name": "F19Backup", "worldId": null, "path": "C:\\lab\\Saves\\F19Backup"},
        "logicalGroupId": "0f1e2d3c4b5a69788796a5b4c3d2e1f0",
        "rootSourceEntityId": "95783646977542611",
        "members": [
            {"logicalGridId": "a1", "sourceEntityId": "95783646977542611", "name": "Red Platform",
             "gridSize": "Large", "static": true, "blocks": 2187, "position": [1.5, -2.0, 3.25], "radiusM": 61.2},
            {"logicalGridId": "a2", "sourceEntityId": "96558405095676546", "name": "Solar Array Hinge",
             "gridSize": "Large", "static": false, "blocks": 2, "position": [4.0, 5.0, 6.0], "radiusM": 3.1}
        ],
        "gridCount": 2,
        "blockCount": 2189,
        "owner": "id:144115188075855873",
        "fingerprintVersion": 1,
        "identityScheme": "heimdall.grid.identity/1",
        "identityDigest": "1".repeat(64),
        "structureScheme": "heimdall.grid.structure/1",
        "structureDigest": "2".repeat(64),
        "payloadScheme": "heimdall.grid.payload/1",
        "payloadFile": "payload.sbcPB",
        "payloadFormat": "MyObjectBuilder_Definitions/ShipBlueprints, protobuf, uncompressed",
        "payloadSha256": sha(payload),
        "payloadBytes": payload.len(),
        "requiredDefinitions": [{"id": "MyObjectBuilder_CubeBlock/LargeBlockArmorBlock", "modId": null, "version": null}],
        "linkType": "Mechanical",
        "verified": verified,
        "verifiedUnixMs": 1_764_331_200_500u64
    })
}

fn write_archive(vault: &Path, id: &str, payload: &[u8], verified: bool) -> PathBuf {
    let dir = vault.join(id);
    std::fs::create_dir_all(dir.join("restores")).unwrap();
    std::fs::write(dir.join("payload.sbcPB"), payload).unwrap();
    std::fs::write(
        dir.join("manifest.json"),
        serde_json::to_string(&manifest(id, payload, verified)).unwrap(),
    )
    .unwrap();
    dir
}

#[test]
fn ids_that_could_escape_the_vault_are_rejected() {
    for good in ["f19-red-platform", "a", "0abc-1"] {
        assert!(is_safe_id(good), "{good}");
    }
    for bad in [
        "",
        "..",
        "../x",
        "a/b",
        "a\\b",
        "-lead",
        "Upper",
        "a.b",
        &"x".repeat(65),
    ] {
        assert!(!is_safe_id(bad), "{bad}");
    }
    let scratch = Scratch::new("ids");
    assert_eq!(
        inspect_archive(&scratch.0, "../etc"),
        Err(BackupError::InvalidId)
    );
}

#[test]
fn missing_vault_lists_nothing() {
    let scratch = Scratch::new("missing");
    let list = list_archives(&scratch.0.join("absent")).unwrap();
    assert!(list.archives.is_empty() && list.invalid.is_empty() && !list.truncated);
}

#[test]
fn lists_valid_archives_and_reports_invalid_entries() {
    let scratch = Scratch::new("list");
    let dir = write_archive(&scratch.0, "f19-red-platform", b"payload-bytes", true);
    std::fs::write(
        dir.join("removal.json"),
        "{\"archiveId\":\"f19-red-platform\"}",
    )
    .unwrap();
    std::fs::write(dir.join("restores").join("restore-1.json"), "{}").unwrap();
    std::fs::create_dir_all(scratch.0.join("Bad.Name")).unwrap();
    let broken = scratch.0.join("broken");
    std::fs::create_dir_all(&broken).unwrap();
    std::fs::write(broken.join("manifest.json"), "{ not json").unwrap();
    let misplaced = write_archive(&scratch.0, "other", b"x", true);
    std::fs::write(
        misplaced.join("manifest.json"),
        serde_json::to_string(&manifest("not-other", b"x", true)).unwrap(),
    )
    .unwrap();

    let list = list_archives(&scratch.0).unwrap();
    assert_eq!(list.archives.len(), 1);
    let summary = &list.archives[0];
    assert_eq!(summary.archive_id, "f19-red-platform");
    assert!(summary.verified && summary.removed);
    assert_eq!(summary.restores, 1);
    assert_eq!(summary.grid_count, 2);
    assert_eq!(summary.names, vec!["Red Platform", "Solar Array Hinge"]);
    let invalid: Vec<_> = list.invalid.iter().map(|e| e.entry.as_str()).collect();
    assert_eq!(invalid, vec!["Bad.Name", "broken", "other"]);
    // A pre-slice-G manifest has no codec: raw protobuf, decoded size = stored size.
    assert_eq!(summary.payload_codec, "legacy");
    assert_eq!(summary.payload_decoded_bytes, summary.payload_bytes);
}

#[test]
fn codec_v1_archives_list_their_codec_and_still_verify_the_stored_bytes() {
    let scratch = Scratch::new("codec");
    // The stored bytes are what payloadSha256 and payloadBytes cover, codec or not.
    let stored = b"\x89HPC\r\n\x1a\nheader-and-deflate-body";
    let dir = write_archive(&scratch.0, "g-red-platform", stored, true);
    let mut with_codec = manifest("g-red-platform", stored, true);
    with_codec["payloadCodec"] = serde_json::json!("deflate");
    with_codec["payloadDecodedBytes"] = serde_json::json!(244_456);
    std::fs::write(
        dir.join("manifest.json"),
        serde_json::to_string(&with_codec).unwrap(),
    )
    .unwrap();

    let list = list_archives(&scratch.0).unwrap();
    assert_eq!(list.archives[0].payload_codec, "deflate");
    assert_eq!(list.archives[0].payload_decoded_bytes, 244_456);
    assert_eq!(list.archives[0].payload_bytes, stored.len() as u64);
    let inspection = inspect_archive(&scratch.0, "g-red-platform").unwrap();
    assert!(inspection.payload.intact);
    assert_eq!(
        inspection.manifest.payload_codec.as_deref(),
        Some("deflate")
    );
}

#[test]
fn inspect_rehashes_the_payload_and_never_claims_ready() {
    let scratch = Scratch::new("inspect");
    let dir = write_archive(&scratch.0, "f19-red-platform", b"payload-bytes", true);
    std::fs::write(
        dir.join("restores").join("restore-1.json"),
        json!({
            "schema": "heimdall.backup.restore/1", "archiveId": "f19-red-platform", "requestId": "restore-1",
            "attempt": 1, "mode": "original-position", "state": "verified", "startedUnixMs": 1,
            "spawnedEntityIds": ["111", "222"], "verifiedUnixMs": 2, "restoredStructure": "2".repeat(64)
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(dir.join("restores").join("restore-x.json"), json!({"schema": "heimdall.backup.restore/1", "archiveId": "elsewhere", "requestId": "x", "state": "started"}).to_string()).unwrap();

    let inspection = inspect_archive(&scratch.0, "f19-red-platform").unwrap();
    assert!(inspection.payload.present && inspection.payload.intact);
    assert_eq!(inspection.readiness, "needs-engine-checks");
    assert_eq!(inspection.reason, None);
    assert_eq!(inspection.engine_checks_required, ENGINE_CHECKS.to_vec());
    assert_eq!(inspection.restores.len(), 1);
    assert_eq!(
        inspection.restores[0].spawned_entity_ids,
        vec!["111", "222"]
    );
    assert_eq!(inspection.invalid_restores.len(), 1);
    assert!(inspection.manifest.members[0].is_static);
    assert_eq!(inspection.manifest.required_definitions.len(), 1);

    // One changed byte: refused as corrupt, archive left as it was.
    std::fs::write(dir.join("payload.sbcPB"), b"payload-bytez").unwrap();
    let corrupt = inspect_archive(&scratch.0, "f19-red-platform").unwrap();
    assert!(!corrupt.payload.intact);
    assert_eq!(corrupt.readiness, "refused");
    assert_eq!(corrupt.reason, Some("archive-corrupt"));

    std::fs::remove_file(dir.join("payload.sbcPB")).unwrap();
    let missing = inspect_archive(&scratch.0, "f19-red-platform").unwrap();
    assert_eq!(missing.reason, Some("archive-missing"));

    assert_eq!(
        inspect_archive(&scratch.0, "absent"),
        Err(BackupError::NotFound)
    );
}

#[test]
fn unverified_archive_is_refused() {
    let scratch = Scratch::new("unverified");
    write_archive(&scratch.0, "pending", b"abc", false);
    let inspection = inspect_archive(&scratch.0, "pending").unwrap();
    assert_eq!(inspection.reason, Some("archive-unverified"));
    assert!(inspection.engine_checks_required.is_empty());
}

#[test]
fn live_manifest_fixture_parses() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../verification/fixtures/backup-archive.live.v1.json");
    let text = std::fs::read_to_string(&path).expect("live manifest fixture");
    let manifest: heimdall_controller::backup::ArchiveManifest =
        serde_json::from_str(text.trim_start_matches('\u{feff}')).expect("parses");
    assert_eq!(manifest.schema, "heimdall.backup.archive/1");
    assert!(manifest.verified);
    assert_eq!(manifest.members.len() as u32, manifest.grid_count);
}

fn request(address: std::net::SocketAddr, path: &str, token: Option<&str>) -> (u16, Value, String) {
    let mut stream = TcpStream::connect(address).unwrap();
    let auth = token
        .map(|token| format!("Authorization: Bearer {token}\r\n"))
        .unwrap_or_default();
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}Connection: close\r\n\r\n"
    )
    .unwrap();
    let mut text = String::new();
    stream.read_to_string(&mut text).unwrap();
    let status: u16 = text[9..12].parse().unwrap();
    assert!(
        text.to_ascii_lowercase()
            .contains("cache-control: no-store")
    );
    let body = text.split("\r\n\r\n").nth(1).unwrap_or("").to_owned();
    let head = text
        .split("\r\n\r\n")
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    (
        status,
        serde_json::from_str(&body).unwrap_or(Value::Null),
        head,
    )
}

fn get(address: std::net::SocketAddr, path: &str) -> (u16, Value) {
    let (status, body, _) = request(address, path, Some(TOKEN));
    (status, body)
}

fn serve(runtime: &tokio::runtime::Runtime, app: axum::Router) -> std::net::SocketAddr {
    runtime.block_on(async {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        address
    })
}

fn drive<T: Send + 'static>(
    runtime: &tokio::runtime::Runtime,
    work: impl FnOnce() -> T + Send + 'static,
) -> T {
    let thread = std::thread::spawn(work);
    loop {
        runtime.block_on(async { tokio::time::sleep(Duration::from_millis(20)).await });
        if thread.is_finished() {
            return thread.join().unwrap();
        }
    }
}

#[test]
fn http_routes_list_inspect_and_refuse() {
    let scratch = Scratch::new("http");
    write_archive(&scratch.0, "f19-red-platform", b"payload-bytes", true);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let configured =
        runtime.block_on(async { routes(config(Some(scratch.0.clone()), None), gate()) });
    let configured = serve(&runtime, configured);
    let off = runtime.block_on(async { routes(config(None, None), gate()) });
    let unconfigured = serve(&runtime, off);
    let (list, inspect, missing, bad, off, anonymous, wrong) = drive(&runtime, move || {
        (
            get(configured, "/v1/backup/archives"),
            get(configured, "/v1/backup/archives/f19-red-platform"),
            get(configured, "/v1/backup/archives/absent"),
            get(configured, "/v1/backup/archives/Bad.Id"),
            get(unconfigured, "/v1/backup/archives"),
            request(configured, "/v1/backup/archives", None),
            request(
                configured,
                "/v1/backup/archives/f19-red-platform",
                Some("not-the-operator-token-0000000000000000"),
            ),
        )
    });
    assert_eq!(list.0, 200);
    assert_eq!(list.1["archives"][0]["archiveId"], "f19-red-platform");
    assert_eq!(inspect.0, 200);
    assert_eq!(inspect.1["readiness"], "needs-engine-checks");
    assert_eq!(inspect.1["payload"]["intact"], true);
    assert_eq!(missing.0, 404);
    assert_eq!(bad.0, 400);
    assert_eq!(off.0, 503);
    assert_eq!(off.1["error"], "backup-vault-unconfigured");
    // Owner data never leaves without the operator credential.
    assert_eq!(anonymous.0, 401);
    assert_eq!(anonymous.1["error"], "unauthenticated");
    assert!(anonymous.2.contains("www-authenticate: bearer"));
    assert!(anonymous.1.get("archives").is_none());
    assert_eq!(wrong.0, 401);
}

#[test]
fn index_routes_find_after_background_sync() {
    let scratch = Scratch::new("index-http");
    let database = scratch.0.join("authority.db");
    drop(AuthorityStore::open(&database, ClusterId(NonZeroU128::new(1).unwrap())).unwrap());
    let vault = scratch.0.join("vault");
    write_archive(&vault, "f19-red-platform", b"payload-bytes", true);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let app = runtime
        .block_on(async { routes(config(Some(vault.clone()), Some(database.clone())), gate()) });
    let address = serve(&runtime, app);
    let results = drive(&runtime, move || {
        // The first sync runs at start; wait for it.
        let mut status = get(address, "/v1/backup/index/status");
        for _ in 0..100 {
            if status.1["status"]["runs"].as_u64().unwrap_or(0) >= 1 {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
            status = get(address, "/v1/backup/index/status");
        }
        (
            status,
            get(address, "/v1/backup/index?owner=id:144115188075855873"),
            get(address, "/v1/backup/index?owner=id:1&subject=x"),
            get(address, "/v1/backup/index?owner=id%3B%20drop"),
            request(
                address,
                "/v1/backup/index?owner=id:144115188075855873",
                None,
            ),
            get(address, "/v1/backup/index?cleanupRun=live"),
        )
    });
    let (status, found, both, unsafe_key, anonymous, run) = results;
    assert_eq!(status.0, 200);
    assert!(status.1["status"]["lastError"].is_null(), "{}", status.1);
    assert_eq!(status.1["status"]["lastReport"]["archivesUpserted"], 1);
    assert_eq!(found.0, 200);
    assert_eq!(found.1["total"], 1);
    assert_eq!(found.1["archives"][0]["archiveId"], "f19-red-platform");
    assert_eq!(found.1["archives"][0]["reason"], "manual");
    assert_eq!(both.0, 400);
    assert_eq!(unsafe_key.0, 400);
    assert_eq!(anonymous.0, 401);
    assert_eq!(run.0, 200);
    assert_eq!(run.1["removals"], json!([]));
}

#[test]
fn several_vaults_parse_per_node_and_jobs_need_no_vault() {
    use heimdall_controller::backup::parse_vaults;
    let parsed =
        parse_vaults(r" alpha = C:\h\a\vault ;beta=C:\h\b\vault;;alpha=dup;Bad.Node=x;gamma=");
    assert_eq!(
        parsed,
        vec![
            ("alpha".to_string(), PathBuf::from(r"C:\h\a\vault")),
            ("beta".to_string(), PathBuf::from(r"C:\h\b\vault")),
        ]
    );
    let database = PathBuf::from("authority.db");
    let config =
        BackupConfig::with_vaults(database.clone(), parsed.clone(), Duration::from_secs(30));
    assert_eq!(config.node, "alpha");
    assert_eq!(config.vaults(), parsed);
    assert_eq!(config.index.as_ref(), Some(&database));
    // No vault at all: the index (vault-fed) is off, the job store is on.
    let bare = BackupConfig::with_vaults(database.clone(), Vec::new(), Duration::from_secs(30));
    assert!(bare.vault.is_none() && bare.index.is_none());
    assert_eq!(bare.jobs.as_ref(), Some(&database));

    // Live route check: a Controller with no vault still serves the job list.
    let scratch = Scratch::new("jobs-no-vault");
    let database = scratch.0.join("authority.db");
    drop(AuthorityStore::open(&database, ClusterId(NonZeroU128::new(1).unwrap())).unwrap());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let app = runtime.block_on(async {
        routes(
            BackupConfig::with_vaults(database.clone(), Vec::new(), Duration::from_secs(30)),
            gate(),
        )
    });
    let address = serve(&runtime, app);
    let (jobs, archives) = drive(&runtime, move || {
        (
            get(address, "/v1/backup/jobs"),
            get(address, "/v1/backup/archives"),
        )
    });
    assert_eq!(jobs.0, 200, "{}", jobs.1);
    assert!(
        jobs.1["jobs"]
            .as_array()
            .is_some_and(|list| list.is_empty())
    );
    assert_eq!(archives.0, 503);
    assert_eq!(archives.1["error"], "backup-vault-unconfigured");
}
