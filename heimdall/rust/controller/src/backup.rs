//! Read-only grid backup vault: list and inspect.
//!
//! The native backup plugin (`heimdall/src/Heimdall.Native.Backup`) owns the vault
//! and writes every file atomically:
//!
//! ```text
//! <vault>/<archiveId>/manifest.json            heimdall.backup.archive/1
//! <vault>/<archiveId>/payload.sbcPB            blueprint payload (protobuf)
//! <vault>/<archiveId>/removal.json             present after the original was removed
//! <vault>/<archiveId>/restores/<request>.json  heimdall.backup.restore/1 journal
//! ```
//!
//! The Controller only reads it. Nothing here deletes, restores, or schedules
//! anything, and unattended cleanup stays disabled. The Controller cannot see the
//! world, so `inspect` reports which checks still have to run on the game thread
//! (original absent, placement clear, definitions loaded) instead of claiming a
//! grid is restorable. File work runs on the blocking pool, not the async runtime.

use crate::backup_index::{BackupIndex, IndexError, SyncReport};
use crate::backup_jobs::{BackupJobStore, JobError, JobRequest};
use crate::bridge::{Gate, Principal, Refusal};
use crate::cleanup_archive::DefinitionRef;
use crate::cleanup_observation::CleanupObservation;
use axum::body::Bytes;
use axum::extract::DefaultBodyLimit;
use axum::extract::{Path as UrlPath, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router, routing::get};
use heimdall_authority::NodeId;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const ARCHIVE_SCHEMA: &str = "heimdall.backup.archive/1";
pub const JOURNAL_SCHEMA: &str = "heimdall.backup.restore/1";
/// The fingerprint version this Controller understands (Heimdall.Native.Shared).
pub const FINGERPRINT_VERSION: u32 = 1;
/// Archives listed per request. Listing stops early and says so.
pub const LIST_LIMIT: usize = 500;

/// Checks only the game thread can make; reported, never assumed.
pub const ENGINE_CHECKS: [&str; 4] = [
    "original-absent",
    "no-copy-with-archived-structure",
    "placement-clear",
    "definitions-loaded",
];

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveMember {
    pub logical_grid_id: String,
    pub source_entity_id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub grid_size: Option<String>,
    #[serde(default, rename = "static")]
    pub is_static: bool,
    #[serde(default)]
    pub blocks: u64,
    #[serde(default)]
    pub position: Option<[f64; 3]>,
    #[serde(default)]
    pub radius_m: Option<f64>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveManifest {
    pub schema: String,
    pub archive_id: String,
    pub created_unix_ms: u64,
    #[serde(default)]
    pub world: Value,
    pub logical_group_id: String,
    pub root_source_entity_id: String,
    pub members: Vec<ArchiveMember>,
    pub grid_count: u32,
    pub block_count: u64,
    #[serde(default)]
    pub owner: Option<String>,
    pub fingerprint_version: u32,
    #[serde(default)]
    pub identity_digest: Option<String>,
    pub structure_digest: String,
    pub payload_file: String,
    pub payload_sha256: String,
    /// Stored bytes on disk (what `payload_sha256` covers).
    pub payload_bytes: u64,
    /// `heimdall.payload.codec/1` codec: `none` or `deflate`. Absent on archives made
    /// before slice G, whose payload is raw protobuf.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload_codec: Option<String>,
    /// Protobuf bytes after decoding. Absent before slice G (equal to `payload_bytes`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload_decoded_bytes: Option<u64>,
    #[serde(default)]
    pub required_definitions: Vec<DefinitionRef>,
    pub verified: bool,
    #[serde(default)]
    pub verified_unix_ms: Option<u64>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RestoreJournal {
    pub schema: String,
    pub archive_id: String,
    pub request_id: String,
    #[serde(default)]
    pub attempt: u32,
    #[serde(default)]
    pub mode: Option<String>,
    pub state: String,
    #[serde(default)]
    pub started_unix_ms: Option<u64>,
    #[serde(default)]
    pub spawned_entity_ids: Vec<String>,
    #[serde(default)]
    pub verified_unix_ms: Option<u64>,
    #[serde(default)]
    pub restored_structure: Option<String>,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveSummary {
    pub archive_id: String,
    pub created_unix_ms: u64,
    pub owner: Option<String>,
    pub grid_count: u32,
    pub block_count: u64,
    pub names: Vec<String>,
    pub verified: bool,
    pub structure_digest: String,
    pub payload_bytes: u64,
    /// `legacy` for archives made before slice G.
    pub payload_codec: String,
    pub payload_decoded_bytes: u64,
    pub removed: bool,
    pub restores: usize,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct InvalidEntry {
    pub entry: String,
    pub reason: String,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveList {
    pub archives: Vec<ArchiveSummary>,
    pub invalid: Vec<InvalidEntry>,
    pub truncated: bool,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PayloadCheck {
    pub present: bool,
    pub bytes: Option<u64>,
    pub sha256: Option<String>,
    pub intact: bool,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveInspection {
    pub manifest: ArchiveManifest,
    pub payload: PayloadCheck,
    pub removed: Option<Value>,
    pub restores: Vec<RestoreJournal>,
    pub invalid_restores: Vec<InvalidEntry>,
    /// `refused` with a reason when the archive itself cannot authorize a restore;
    /// otherwise `needs-engine-checks`. Never `ready`: only the game thread can say that.
    pub readiness: &'static str,
    pub reason: Option<&'static str>,
    pub engine_checks_required: Vec<&'static str>,
}

#[derive(Debug, PartialEq)]
pub enum BackupError {
    InvalidId,
    NotFound,
    Invalid(String),
    Io(String),
}

/// Archive and request ids: `^[a-z0-9][a-z0-9-]{0,63}$`, the same rule the plugin
/// applies, so no id can name a path outside the vault.
pub fn is_safe_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 64
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

fn read_manifest(dir: &Path, expected_id: &str) -> Result<ArchiveManifest, String> {
    let text = std::fs::read_to_string(dir.join("manifest.json"))
        .map_err(|error| format!("manifest unreadable: {error}"))?;
    let manifest: ArchiveManifest = serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .map_err(|error| format!("manifest invalid: {error}"))?;
    if manifest.schema != ARCHIVE_SCHEMA {
        return Err(format!("unsupported schema {}", manifest.schema));
    }
    if manifest.archive_id != expected_id {
        return Err(format!(
            "manifest names {} but lives in {expected_id}",
            manifest.archive_id
        ));
    }
    if manifest.payload_file != "payload.sbcPB" {
        return Err("unexpected payload file name".into());
    }
    if manifest.fingerprint_version != FINGERPRINT_VERSION {
        return Err(format!(
            "fingerprint version {} is not {FINGERPRINT_VERSION}",
            manifest.fingerprint_version
        ));
    }
    Ok(manifest)
}

fn restore_count(dir: &Path) -> usize {
    std::fs::read_dir(dir.join("restores"))
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
                .count()
        })
        .unwrap_or(0)
}

/// Every archive folder in the vault, sorted by id. Unreadable entries are listed
/// as invalid instead of failing the whole listing.
pub fn list_archives(vault: &Path) -> Result<ArchiveList, BackupError> {
    let entries = match std::fs::read_dir(vault) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Ok(ArchiveList {
                archives: Vec::new(),
                invalid: Vec::new(),
                truncated: false,
            });
        }
        Err(error) => return Err(BackupError::Io(error.to_string())),
    };
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    let truncated = names.len() > LIST_LIMIT;
    names.truncate(LIST_LIMIT);

    let mut archives = Vec::new();
    let mut invalid = Vec::new();
    for name in names {
        if !is_safe_id(&name) {
            invalid.push(InvalidEntry {
                entry: name,
                reason: "folder name is not a valid archive id".into(),
            });
            continue;
        }
        let dir = vault.join(&name);
        match read_manifest(&dir, &name) {
            Ok(manifest) => archives.push(ArchiveSummary {
                names: manifest
                    .members
                    .iter()
                    .filter_map(|member| member.name.clone())
                    .collect(),
                archive_id: manifest.archive_id,
                created_unix_ms: manifest.created_unix_ms,
                owner: manifest.owner,
                grid_count: manifest.grid_count,
                block_count: manifest.block_count,
                verified: manifest.verified,
                structure_digest: manifest.structure_digest,
                payload_bytes: manifest.payload_bytes,
                payload_codec: manifest
                    .payload_codec
                    .clone()
                    .unwrap_or_else(|| "legacy".into()),
                payload_decoded_bytes: manifest
                    .payload_decoded_bytes
                    .unwrap_or(manifest.payload_bytes),
                removed: dir.join("removal.json").is_file(),
                restores: restore_count(&dir),
            }),
            Err(reason) => invalid.push(InvalidEntry {
                entry: name,
                reason,
            }),
        }
    }
    Ok(ArchiveList {
        archives,
        invalid,
        truncated,
    })
}

fn hash_file(path: &Path) -> std::io::Result<(u64, String)> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        total += read as u64;
        hasher.update(&buffer[..read]);
    }
    let digest = hasher.finalize();
    let mut text = String::with_capacity(64);
    for byte in digest {
        text.push_str(&format!("{byte:02x}"));
    }
    Ok((total, text))
}

/// One archive: manifest, payload re-hashed from disk, removal record and restore
/// journals, and what still has to be checked on the game thread.
pub fn inspect_archive(vault: &Path, archive_id: &str) -> Result<ArchiveInspection, BackupError> {
    if !is_safe_id(archive_id) {
        return Err(BackupError::InvalidId);
    }
    let dir = vault.join(archive_id);
    if !dir.join("manifest.json").is_file() {
        return Err(BackupError::NotFound);
    }
    let manifest = read_manifest(&dir, archive_id).map_err(BackupError::Invalid)?;

    let payload = match hash_file(&dir.join(&manifest.payload_file)) {
        Ok((bytes, sha256)) => PayloadCheck {
            present: true,
            intact: bytes == manifest.payload_bytes
                && sha256.eq_ignore_ascii_case(&manifest.payload_sha256),
            bytes: Some(bytes),
            sha256: Some(sha256),
        },
        Err(error) if error.kind() == ErrorKind::NotFound => PayloadCheck {
            present: false,
            bytes: None,
            sha256: None,
            intact: false,
        },
        Err(error) => return Err(BackupError::Io(error.to_string())),
    };

    let removed = std::fs::read_to_string(dir.join("removal.json"))
        .ok()
        .and_then(|text| serde_json::from_str(text.trim_start_matches('\u{feff}')).ok());

    let mut restores = Vec::new();
    let mut invalid_restores = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir.join("restores")) {
        let mut paths: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
            .collect();
        paths.sort();
        for path in paths {
            let entry = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            let parsed = std::fs::read_to_string(&path)
                .map_err(|error| error.to_string())
                .and_then(|text| {
                    serde_json::from_str::<RestoreJournal>(text.trim_start_matches('\u{feff}'))
                        .map_err(|error| error.to_string())
                });
            match parsed {
                Ok(journal)
                    if journal.schema == JOURNAL_SCHEMA && journal.archive_id == archive_id =>
                {
                    restores.push(journal)
                }
                Ok(_) => invalid_restores.push(InvalidEntry {
                    entry,
                    reason: "journal schema or archive id mismatch".into(),
                }),
                Err(reason) => invalid_restores.push(InvalidEntry { entry, reason }),
            }
        }
    }

    let reason = if !manifest.verified {
        Some(crate::cleanup_archive::REASON_ARCHIVE_UNVERIFIED)
    } else if !payload.present {
        Some(crate::cleanup_archive::REASON_ARCHIVE_MISSING)
    } else if !payload.intact {
        Some(crate::cleanup_archive::REASON_ARCHIVE_CORRUPT)
    } else {
        None
    };
    Ok(ArchiveInspection {
        readiness: if reason.is_some() {
            "refused"
        } else {
            "needs-engine-checks"
        },
        reason,
        engine_checks_required: if reason.is_some() {
            Vec::new()
        } else {
            ENGINE_CHECKS.to_vec()
        },
        manifest,
        payload,
        removed,
        restores,
        invalid_restores,
    })
}

// ----------------------------------------------------------------------------
// HTTP
// ----------------------------------------------------------------------------

/// Where the backup routes read from. `index` is the authority store file (its
/// v6 tables); the background sync rebuilds them from `vault`.
#[derive(Clone, Debug)]
pub struct BackupConfig {
    pub vault: Option<PathBuf>,
    pub index: Option<PathBuf>,
    pub node: String,
    pub sync_interval: Duration,
    /// More nodes' vaults, each synced under its own node name (a cluster of
    /// several servers on one Controller). `vault`/`node` stay the first one.
    pub extra_vaults: Vec<(String, PathBuf)>,
    /// The job store (the authority database). Jobs need no vault: a release
    /// started without `HEIMDALL_BACKUP_VAULT` still runs capture, restore and
    /// cleanup jobs (release acceptance run shake01 found them refused).
    pub jobs: Option<PathBuf>,
}

impl BackupConfig {
    /// `HEIMDALL_BACKUP_VAULT` (the plugin's `HeimdallBackup/vault`),
    /// `HEIMDALL_BACKUP_NODE` (default `node-1`) and
    /// `HEIMDALL_BACKUP_SYNC_SECONDS` (default 30, at least 5). The index lives
    /// in `database`, the Controller's own authority store.
    ///
    /// `HEIMDALL_BACKUP_VAULTS` (`node=path;node=path`) adds one vault per node,
    /// for a Controller serving several servers. Entries with an unsafe node
    /// name, an empty path or a repeated node are ignored.
    pub fn from_env(database: PathBuf) -> Self {
        let seconds = std::env::var("HEIMDALL_BACKUP_SYNC_SECONDS")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(30)
            .max(5);
        let mut vaults: Vec<(String, PathBuf)> = Vec::new();
        if let Some(vault) = std::env::var_os("HEIMDALL_BACKUP_VAULT").map(PathBuf::from) {
            let node = std::env::var("HEIMDALL_BACKUP_NODE").unwrap_or_else(|_| "node-1".into());
            vaults.push((node, vault));
        }
        if let Ok(list) = std::env::var("HEIMDALL_BACKUP_VAULTS") {
            for (node, vault) in parse_vaults(&list) {
                if !vaults.iter().any(|(n, _)| *n == node) {
                    vaults.push((node, vault));
                }
            }
        }
        Self::with_vaults(database, vaults, Duration::from_secs(seconds))
    }

    /// The configuration for these `(node, vault)` pairs. Jobs are always on.
    pub fn with_vaults(
        database: PathBuf,
        vaults: Vec<(String, PathBuf)>,
        sync_interval: Duration,
    ) -> Self {
        let mut vaults = vaults.into_iter();
        let first = vaults.next();
        Self {
            index: first.as_ref().map(|_| database.clone()),
            node: first
                .as_ref()
                .map(|(node, _)| node.clone())
                .unwrap_or_else(|| "node-1".into()),
            vault: first.map(|(_, vault)| vault),
            sync_interval,
            extra_vaults: vaults.collect(),
            jobs: Some(database),
        }
    }

    /// Every configured `(node, vault)` pair, the first one first.
    pub fn vaults(&self) -> Vec<(String, PathBuf)> {
        let mut all = Vec::new();
        if let Some(vault) = &self.vault {
            all.push((self.node.clone(), vault.clone()));
        }
        all.extend(self.extra_vaults.iter().cloned());
        all
    }
}

/// Parses `node=path;node=path`, skipping blank, repeated or unsafe entries.
pub fn parse_vaults(list: &str) -> Vec<(String, PathBuf)> {
    let mut out: Vec<(String, PathBuf)> = Vec::new();
    for entry in list.split(';') {
        let Some((node, path)) = entry.split_once('=') else {
            continue;
        };
        let (node, path) = (node.trim(), path.trim());
        if path.is_empty() || !is_safe_id(node) || out.iter().any(|(n, _)| n == node) {
            continue;
        }
        out.push((node.to_string(), PathBuf::from(path)));
    }
    out
}

/// The background sync's last outcome, served by `/v1/backup/index/status`.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncStatus {
    pub runs: u64,
    pub last_started_unix_ms: Option<u64>,
    pub last_finished_unix_ms: Option<u64>,
    pub last_report: Option<SyncReport>,
    pub last_error: Option<String>,
    /// The last report for each node's vault.
    pub nodes: std::collections::BTreeMap<String, SyncReport>,
}

#[derive(Clone)]
struct BackupState {
    config: BackupConfig,
    gate: Arc<Gate>,
    status: Arc<Mutex<SyncStatus>>,
    claims: ClaimKeys,
}

/// L2-15: the last claim key of each node session and the job it leased
/// (`None`: no job was queued). A node claims one job at a time and keeps the
/// key until it gets an answer, so a retry whose first attempt committed (the
/// reply lost to a 504 or the node's timeout) replays that job instead of
/// leasing a second one that would sit stranded for its lease. Held across the
/// whole claim, so a retry that arrives while the first attempt still waits on
/// the database queues behind it and then sees its record. In memory only: a
/// Controller restart ends every node session, and a new session never sends
/// an old key.
type ClaimKeys = Arc<Mutex<std::collections::HashMap<String, (String, Option<String>)>>>;

/// The key a node sends with a claim: 1 to 64 ASCII letters, digits or `-`.
fn valid_claim_key(key: &str) -> bool {
    (1..=64).contains(&key.len()) && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn no_store(status: StatusCode, body: Value) -> Response {
    (status, [(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

fn error_response(error: BackupError) -> Response {
    match error {
        BackupError::InvalidId => no_store(
            StatusCode::BAD_REQUEST,
            json!({"error": "archive-id-invalid"}),
        ),
        BackupError::NotFound => {
            no_store(StatusCode::NOT_FOUND, json!({"error": "archive-not-found"}))
        }
        BackupError::Invalid(detail) => no_store(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({"error": "archive-invalid", "detail": detail}),
        ),
        BackupError::Io(detail) => no_store(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"error": "backup-vault-io", "detail": detail}),
        ),
    }
}

fn unconfigured() -> Response {
    no_store(
        StatusCode::SERVICE_UNAVAILABLE,
        json!({"error": "backup-vault-unconfigured"}),
    )
}

/// Backups expose owner data: every route needs the operator credential. The
/// Host/Origin layer is applied around these routes by the Controller.
fn operator(state: &BackupState, headers: &HeaderMap) -> Result<(), Box<Response>> {
    let authorization = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok());
    let refusal = match state.gate.authenticate(authorization) {
        Ok(Principal::Operator) => return Ok(()),
        Ok(Principal::Node(_)) => Refusal::OPERATOR_REQUIRED,
        Err(refusal) => refusal,
    };
    let status = StatusCode::from_u16(refusal.status).unwrap_or(StatusCode::UNAUTHORIZED);
    let mut response = no_store(status, json!({"error": refusal.code}));
    if status == StatusCode::UNAUTHORIZED {
        response.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            header::HeaderValue::from_static("Bearer"),
        );
    }
    Err(Box::new(response))
}

async fn list_route(State(state): State<BackupState>, headers: HeaderMap) -> Response {
    if let Err(response) = operator(&state, &headers) {
        return *response;
    }
    let Some(vault) = state.config.vault.clone() else {
        return unconfigured();
    };
    match tokio::task::spawn_blocking(move || list_archives(&vault)).await {
        Ok(Ok(list)) => no_store(StatusCode::OK, json!(list)),
        Ok(Err(error)) => error_response(error),
        Err(_) => error_response(BackupError::Io("list task failed".into())),
    }
}

async fn inspect_route(
    State(state): State<BackupState>,
    headers: HeaderMap,
    UrlPath(id): UrlPath<String>,
) -> Response {
    if let Err(response) = operator(&state, &headers) {
        return *response;
    }
    let Some(vault) = state.config.vault.clone() else {
        return unconfigured();
    };
    if !is_safe_id(&id) {
        return error_response(BackupError::InvalidId);
    }
    match tokio::task::spawn_blocking(move || inspect_archive(&vault, &id)).await {
        Ok(Ok(inspection)) => no_store(StatusCode::OK, json!(inspection)),
        Ok(Err(error)) => error_response(error),
        Err(_) => error_response(BackupError::Io("inspect task failed".into())),
    }
}

/// `owner`, `subject`, `schedule` or `cleanupRun`: exactly one. `limit` 1–500.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FindQuery {
    pub owner: Option<String>,
    pub subject: Option<String>,
    pub schedule: Option<String>,
    pub cleanup_run: Option<String>,
    pub limit: Option<usize>,
}

/// Owner keys (`steam:…`, `id:…`, `nobody`), subject ids (`group-…`), schedule
/// and run ids: short and from a small alphabet.
fn safe_key(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b':' || b == b'-' || b == b'_' || b == b'.')
}

async fn find_route(
    State(state): State<BackupState>,
    headers: HeaderMap,
    Query(query): Query<FindQuery>,
) -> Response {
    if let Err(response) = operator(&state, &headers) {
        return *response;
    }
    let Some(index) = state.config.index.clone() else {
        return unconfigured();
    };
    let given: Vec<(&str, &String)> = [
        ("owner", query.owner.as_ref()),
        ("subject", query.subject.as_ref()),
        ("schedule", query.schedule.as_ref()),
        ("cleanupRun", query.cleanup_run.as_ref()),
    ]
    .into_iter()
    .filter_map(|(name, value)| value.map(|value| (name, value)))
    .collect();
    let [(by, value)] = given.as_slice() else {
        return no_store(
            StatusCode::BAD_REQUEST,
            json!({"error": "find-needs-exactly-one-of", "fields": ["owner", "subject", "schedule", "cleanupRun"]}),
        );
    };
    if !safe_key(value) {
        return no_store(
            StatusCode::BAD_REQUEST,
            json!({"error": "find-key-invalid"}),
        );
    }
    let limit = query.limit.unwrap_or(100).clamp(1, 500);
    let (by, value) = (by.to_string(), value.to_string());
    let status = state
        .status
        .lock()
        .map(|status| status.clone())
        .unwrap_or_default();
    let found = tokio::task::spawn_blocking(move || -> Result<Value, IndexError> {
        let index = BackupIndex::open(&index)?;
        if by == "cleanupRun" {
            let removals: Vec<Value> = index
                .cleanup_removals(&value)?
                .into_iter()
                .map(|(subject, archive)| json!({"subjectId": subject, "archiveId": archive}))
                .collect();
            return Ok(json!({"by": by, "key": value, "removals": removals}));
        }
        let mut archives = match by.as_str() {
            "owner" => index.archives_for_owner(&value)?,
            "subject" => index.archives_for_subject(&value)?,
            _ => index.archives_for_schedule(&value)?,
        };
        let total = archives.len();
        archives.truncate(limit);
        Ok(json!({"by": by, "key": value, "total": total, "truncated": total > archives.len(), "archives": archives}))
    })
    .await;
    match found {
        Ok(Ok(mut body)) => {
            body["sync"] = json!(status);
            no_store(StatusCode::OK, body)
        }
        Ok(Err(IndexError::NotMigrated { .. })) => no_store(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"error": "backup-index-not-migrated"}),
        ),
        Ok(Err(error)) => no_store(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"error": "backup-index", "detail": format!("{error:?}")}),
        ),
        Err(_) => no_store(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"error": "backup-index", "detail": "find task failed"}),
        ),
    }
}

async fn status_route(State(state): State<BackupState>, headers: HeaderMap) -> Response {
    if let Err(response) = operator(&state, &headers) {
        return *response;
    }
    if state.config.index.is_none() {
        return unconfigured();
    }
    let status = state
        .status
        .lock()
        .map(|status| status.clone())
        .unwrap_or_default();
    no_store(
        StatusCode::OK,
        json!({"node": state.config.node, "nodes": state.config.vaults().into_iter().map(|(node, _)| node).collect::<Vec<_>>(), "intervalSeconds": state.config.sync_interval.as_secs(), "status": status}),
    )
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

/// Rebuild the index from the vault every `sync_interval`, on the blocking pool.
async fn sync_loop(config: BackupConfig, status: Arc<Mutex<SyncStatus>>) {
    if config.index.is_none() || config.vault.is_none() {
        return;
    }
    loop {
        if let Ok(mut status) = status.lock() {
            status.last_started_unix_ms = Some(now_ms());
        }
        sync_all(&config, &status).await;
        tokio::time::sleep(config.sync_interval).await;
    }
}

/// One pass over every node's vault, each scoped to that node's own rows.
async fn sync_all(config: &BackupConfig, status: &Arc<Mutex<SyncStatus>>) {
    let Some(index) = config.index.clone() else {
        return;
    };
    let mut errors = Vec::new();
    let mut reports = Vec::new();
    for (node, vault) in config.vaults() {
        let (index, name) = (index.clone(), node.clone());
        let outcome = tokio::task::spawn_blocking(move || {
            BackupIndex::open(&index)
                .and_then(|mut index| index.sync_from_vault(&vault, &name, now_ms()))
        })
        .await;
        match outcome {
            Ok(Ok(report)) => reports.push((node, report)),
            Ok(Err(error)) => errors.push(format!("{node}: {error:?}")),
            Err(_) => errors.push(format!("{node}: sync task failed")),
        }
    }
    if let Ok(mut status) = status.lock() {
        status.runs += 1;
        status.last_finished_unix_ms = Some(now_ms());
        status.last_error = if errors.is_empty() {
            None
        } else {
            Some(errors.join("; "))
        };
        if let Some((_, first)) = reports.first() {
            status.last_report = Some(first.clone());
        }
        for (node, report) in reports {
            status.nodes.insert(node, report);
        }
    }
}

/// The backup routes, all operator-authenticated:
///
/// - `GET /v1/backup/archives` and `/v1/backup/archives/{id}`: read the vault directly.
/// - `GET /v1/backup/index?owner=|subject=|schedule=|cleanupRun=[&limit=]`: find in the v6 index.
/// - `GET /v1/backup/index/status`: the background sync's last outcome.
///
/// With both a vault and an index configured, a background task keeps the index
/// in sync. Call from inside a Tokio runtime.
pub fn routes(config: BackupConfig, gate: Arc<Gate>) -> Router {
    let status = Arc::new(Mutex::new(SyncStatus::default()));
    if config.vault.is_some() && config.index.is_some() {
        tokio::spawn(sync_loop(config.clone(), status.clone()));
    }
    if let (Some(index), Some(unattended)) = (config.jobs.clone(), UnattendedConfig::from_env()) {
        tokio::spawn(unattended_loop(index, unattended));
    }
    Router::new()
        .route("/v1/backup/archives", get(list_route))
        .route("/v1/backup/archives/{id}", get(inspect_route))
        .route("/v1/backup/index", get(find_route))
        .route("/v1/backup/index/status", get(status_route))
        // Operator: jobs for a node's Backup plugin.
        .route(
            "/v1/backup/jobs",
            post(create_job_route).get(list_jobs_route),
        )
        .route("/v1/backup/jobs/{id}", get(get_job_route))
        .route("/v1/backup/jobs/{id}/cancel", post(cancel_job_route))
        // Node (bridge credential): claim, plan, report.
        .route("/v1/backup/node/claim", post(claim_route))
        .route(
            "/v1/backup/node/jobs/{id}/plan",
            post(plan_route).layer(DefaultBodyLimit::max(16 * 1024 * 1024)),
        )
        .route("/v1/backup/node/jobs/{id}/result", post(result_route))
        // Node, on behalf of a rank-checked player command (L5).
        .route(
            "/v1/backup/node/players/{steam}/archives",
            get(player_archives_route),
        )
        .route("/v1/backup/node/player-restore", post(player_restore_route))
        .with_state(BackupState {
            config,
            gate,
            status,
            claims: ClaimKeys::default(),
        })
}

// ----------------------------------------------------------------------------
// Jobs (operator, node and player-command routes)
// ----------------------------------------------------------------------------

/// The node principal behind a request, or the refusal to send back.
fn node_session(
    state: &BackupState,
    headers: &HeaderMap,
) -> Result<(String, String), Box<Response>> {
    let authorization = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok());
    let refusal = match state.gate.authenticate(authorization) {
        Ok(Principal::Node(session)) => {
            return Ok((
                session.node.as_str().to_owned(),
                format!("{:032x}", session.id.0),
            ));
        }
        Ok(Principal::Operator) => Refusal::NODE_REQUIRED,
        Err(refusal) => refusal,
    };
    let status = StatusCode::from_u16(refusal.status).unwrap_or(StatusCode::UNAUTHORIZED);
    let mut response = no_store(status, json!({"error": refusal.code}));
    if status == StatusCode::UNAUTHORIZED {
        response.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            header::HeaderValue::from_static("Bearer"),
        );
    }
    Err(Box::new(response))
}

fn job_error(error: JobError) -> Response {
    let (status, code) = error.status_code();
    let mut body = json!({"error": code});
    if let JobError::Invalid(field) | JobError::CleanupPolicyInvalid(field) = &error {
        body["field"] = json!(field);
    }
    if let JobError::CommandNotAuthorized(why) = &error {
        body["detail"] = json!(why);
    }
    if let JobError::CaptureAllRunning(job) = &error {
        body["jobId"] = json!(job);
    }
    no_store(
        StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        body,
    )
}

/// `HEIMDALL_BACKUP_STORE_LIMIT_MS` (100 to 120000): a deadline for job store
/// work, after which the route answers 504 `store-timeout` while the work
/// goes on. Unset (production) means no deadline. Tests use it to force the
/// "committed, but the reply was lost" case, like L5's
/// `HEIMDALL_COMMANDS_STORE_LIMIT_MS`.
pub const STORE_LIMIT_ENV: &str = "HEIMDALL_BACKUP_STORE_LIMIT_MS";

fn store_limit() -> Option<Duration> {
    static LIMIT: std::sync::OnceLock<Option<Duration>> = std::sync::OnceLock::new();
    *LIMIT.get_or_init(|| {
        std::env::var(STORE_LIMIT_ENV)
            .ok()
            .and_then(|text| text.trim().parse::<u64>().ok())
            .filter(|ms| (100..=120_000).contains(ms))
            .map(Duration::from_millis)
    })
}

/// Run one store operation on the blocking pool.
async fn with_jobs<T: Send + 'static>(
    state: &BackupState,
    work: impl FnOnce(&mut BackupJobStore) -> Result<T, JobError> + Send + 'static,
) -> Result<T, Box<Response>> {
    with_store_path(state, move |path| {
        let mut store = BackupJobStore::open(path)?;
        work(&mut store)
    })
    .await
}

/// Run work that opens the job store itself on the blocking pool, with the
/// optional deadline.
async fn with_store_path<T: Send + 'static>(
    state: &BackupState,
    work: impl FnOnce(&Path) -> Result<T, JobError> + Send + 'static,
) -> Result<T, Box<Response>> {
    let Some(path) = state.config.jobs.clone() else {
        return Err(Box::new(no_store(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"error": "backup-jobs-unconfigured"}),
        )));
    };
    let task = tokio::task::spawn_blocking(move || work(&path));
    let joined = match store_limit() {
        Some(limit) => match tokio::time::timeout(limit, task).await {
            Ok(joined) => joined,
            // The work goes on and may still commit; a claim retried with the
            // same claim key replays its job (L2-15).
            Err(_) => {
                return Err(Box::new(no_store(
                    StatusCode::GATEWAY_TIMEOUT,
                    json!({"error": "store-timeout"}),
                )));
            }
        },
        None => task.await,
    };
    match joined {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(error)) => Err(Box::new(job_error(error))),
        Err(_) => Err(Box::new(no_store(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"error": "backup-jobs-store"}),
        ))),
    }
}

fn idempotency_key(headers: &HeaderMap) -> Option<String> {
    headers
        .get("idempotency-key")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

async fn create_job_route(
    State(state): State<BackupState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(response) = operator(&state, &headers) {
        return *response;
    }
    let request: JobRequest = match serde_json::from_slice(&body) {
        Ok(request) => request,
        Err(_) => {
            return no_store(
                StatusCode::BAD_REQUEST,
                json!({"error": "job-invalid", "field": "body"}),
            );
        }
    };
    let key = idempotency_key(&headers);
    match with_jobs(&state, move |store| match &request {
        // L2-28 (L9-13 #11): the server's own retention and a Controller-made runId.
        JobRequest::CaptureAll {
            node,
            trigger,
            scope,
            ..
        } => store.queue_capture_all_effective(
            node,
            trigger,
            scope,
            "operator",
            key.as_deref(),
            now_ms(),
        ),
        _ => store.create(&request, "operator", key.as_deref(), now_ms()),
    })
    .await
    {
        Ok((job, replayed)) => no_store(
            if replayed {
                StatusCode::OK
            } else {
                StatusCode::CREATED
            },
            json!({"job": job, "replayed": replayed}),
        ),
        Err(response) => *response,
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct JobListQuery {
    pub node: Option<String>,
    pub state: Option<String>,
    pub limit: Option<usize>,
}

async fn list_jobs_route(
    State(state): State<BackupState>,
    headers: HeaderMap,
    Query(query): Query<JobListQuery>,
) -> Response {
    if let Err(response) = operator(&state, &headers) {
        return *response;
    }
    if query.node.as_deref().is_some_and(|node| !safe_key(node))
        || query.state.as_deref().is_some_and(|s| {
            !["queued", "claimed", "succeeded", "failed", "cancelled"].contains(&s)
        })
    {
        return no_store(
            StatusCode::BAD_REQUEST,
            json!({"error": "job-query-invalid"}),
        );
    }
    let limit = query.limit.unwrap_or(100).clamp(1, 500);
    match with_jobs(&state, move |store| {
        store.list(query.node.as_deref(), query.state.as_deref(), limit)
    })
    .await
    {
        Ok(jobs) => no_store(
            StatusCode::OK,
            json!({"jobs": jobs, "summary": crate::backup_jobs::summary(&jobs)}),
        ),
        Err(response) => *response,
    }
}

async fn get_job_route(
    State(state): State<BackupState>,
    headers: HeaderMap,
    UrlPath(id): UrlPath<String>,
) -> Response {
    if let Err(response) = operator(&state, &headers) {
        return *response;
    }
    if !is_job_id(&id) {
        return job_error(JobError::NotFound);
    }
    match with_jobs(&state, move |store| store.get(&id)).await {
        Ok(job) => no_store(StatusCode::OK, json!({"job": job})),
        Err(response) => *response,
    }
}

async fn cancel_job_route(
    State(state): State<BackupState>,
    headers: HeaderMap,
    UrlPath(id): UrlPath<String>,
) -> Response {
    if let Err(response) = operator(&state, &headers) {
        return *response;
    }
    if !is_job_id(&id) {
        return job_error(JobError::NotFound);
    }
    match with_jobs(&state, move |store| store.cancel(&id, now_ms())).await {
        Ok(job) => no_store(StatusCode::OK, json!({"job": job})),
        Err(response) => *response,
    }
}

fn is_job_id(id: &str) -> bool {
    id.len() == 36
        && id.starts_with("job-")
        && id[4..]
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct ClaimBody {
    #[serde(default)]
    claim_key: Option<String>,
}

async fn claim_route(
    State(state): State<BackupState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (node, session) = match node_session(&state, &headers) {
        Ok(principal) => principal,
        Err(response) => return *response,
    };
    // An empty body or `{}` is a claim without a key (older plugins).
    let body: ClaimBody = if body.iter().all(u8::is_ascii_whitespace) {
        ClaimBody::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(body) => body,
            Err(_) => return job_error(JobError::Invalid("claimKey")),
        }
    };
    if body
        .claim_key
        .as_deref()
        .is_some_and(|key| !valid_claim_key(key))
    {
        return job_error(JobError::Invalid("claimKey"));
    }
    let claims = state.claims.clone();
    match with_store_path(&state, move |path| {
        let Some(key) = body.claim_key else {
            return BackupJobStore::open(path)?.claim(&node, &session, now_ms());
        };
        // Taken before the store is opened: opening may wait on the database too.
        let mut claims = claims.lock().unwrap_or_else(|poison| poison.into_inner());
        let mut store = BackupJobStore::open(path)?;
        let now = now_ms();
        let slot = format!("{node}/{session}");
        if let Some((last, Some(job_id))) = claims.get(&slot)
            && *last == key
            && let Some(job) = store.replay_claim(job_id, &node, &session, now)?
        {
            return Ok(Some(job));
        }
        let job = store.claim(&node, &session, now)?;
        claims.insert(slot, (key, job.as_ref().map(|job| job.job_id.clone())));
        Ok(job)
    })
    .await
    {
        Ok(Some(job)) => no_store(StatusCode::OK, json!({"job": job})),
        Ok(None) => no_store(StatusCode::OK, json!({"job": null})),
        Err(response) => *response,
    }
}

#[derive(Deserialize)]
struct PlanBody {
    pass: u8,
    observation: CleanupObservation,
}

async fn plan_route(
    State(state): State<BackupState>,
    headers: HeaderMap,
    UrlPath(id): UrlPath<String>,
    body: Bytes,
) -> Response {
    let (_, session) = match node_session(&state, &headers) {
        Ok(principal) => principal,
        Err(response) => return *response,
    };
    if !is_job_id(&id) {
        return job_error(JobError::NotFound);
    }
    let body: PlanBody = match serde_json::from_slice(&body) {
        Ok(body) => body,
        Err(error) => return job_error(JobError::ObservationInvalid(error.to_string())),
    };
    match with_jobs(&state, move |store| {
        store.plan(&id, &session, body.pass, &body.observation, now_ms())
    })
    .await
    {
        Ok(plan) => no_store(StatusCode::OK, json!({"plan": plan})),
        Err(response) => *response,
    }
}

#[derive(Deserialize)]
struct ResultBody {
    succeeded: bool,
    outcome: String,
    #[serde(default)]
    result: Value,
}

async fn result_route(
    State(state): State<BackupState>,
    headers: HeaderMap,
    UrlPath(id): UrlPath<String>,
    body: Bytes,
) -> Response {
    let (_, session) = match node_session(&state, &headers) {
        Ok(principal) => principal,
        Err(response) => return *response,
    };
    if !is_job_id(&id) {
        return job_error(JobError::NotFound);
    }
    let body: ResultBody = match serde_json::from_slice(&body) {
        Ok(body) => body,
        Err(_) => {
            return no_store(
                StatusCode::BAD_REQUEST,
                json!({"error": "job-invalid", "field": "body"}),
            );
        }
    };
    let sync = state.config.clone();
    let status = state.status.clone();
    match with_jobs(&state, move |store| {
        store.complete(
            &id,
            &session,
            body.succeeded,
            &body.outcome,
            &body.result,
            now_ms(),
        )
    })
    .await
    {
        Ok((job, replayed)) => {
            // Bring the index up to date with whatever the job archived or restored.
            if !replayed {
                tokio::spawn(sync_once(sync, status));
            }
            no_store(StatusCode::OK, json!({"job": job, "replayed": replayed}))
        }
        Err(response) => *response,
    }
}

/// `!backup list`: the archives a player owns (owner key `steam:<id>`), newest first.
async fn player_archives_route(
    State(state): State<BackupState>,
    headers: HeaderMap,
    UrlPath(steam): UrlPath<String>,
) -> Response {
    if let Err(response) = node_session(&state, &headers) {
        return *response;
    }
    if steam.is_empty() || steam.len() > 20 || !steam.bytes().all(|b| b.is_ascii_digit()) {
        return no_store(
            StatusCode::BAD_REQUEST,
            json!({"error": "steam-id-invalid"}),
        );
    }
    let Some(index) = state.config.index.clone() else {
        return unconfigured();
    };
    let owner = format!("steam:{steam}");
    let found = tokio::task::spawn_blocking(move || {
        BackupIndex::open(&index).and_then(|index| index.archives_for_owner(&owner))
    })
    .await;
    match found {
        Ok(Ok(archives)) => {
            let live: Vec<_> = archives
                .into_iter()
                .filter(|a| a.verified && !a.retired)
                .take(20)
                .collect();
            no_store(StatusCode::OK, json!({"steamId": steam, "archives": live}))
        }
        _ => no_store(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"error": "backup-index"}),
        ),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlayerRestoreBody {
    command_request_id: String,
    archive_id: String,
    #[serde(default)]
    for_steam_id: Option<String>,
}

/// `!backup restore <id>` and the admin form: queues a near-player restore on
/// the calling node after checking the Commands audit row.
async fn player_restore_route(
    State(state): State<BackupState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (node, _) = match node_session(&state, &headers) {
        Ok(principal) => principal,
        Err(response) => return *response,
    };
    let body: PlayerRestoreBody = match serde_json::from_slice(&body) {
        Ok(body) => body,
        Err(_) => {
            return no_store(
                StatusCode::BAD_REQUEST,
                json!({"error": "job-invalid", "field": "body"}),
            );
        }
    };
    if body.command_request_id.len() != 32
        || !body
            .command_request_id
            .bytes()
            .all(|b| b.is_ascii_hexdigit())
    {
        return job_error(JobError::Invalid("commandRequestId"));
    }
    if !is_safe_id(&body.archive_id) {
        return job_error(JobError::Invalid("archiveId"));
    }
    if body
        .for_steam_id
        .as_deref()
        .is_some_and(|s| s.is_empty() || s.len() > 20 || !s.bytes().all(|b| b.is_ascii_digit()))
    {
        return job_error(JobError::Invalid("forSteamId"));
    }
    let Some(index_path) = state.config.index.clone() else {
        return unconfigured();
    };
    let archive = body.archive_id.clone();
    let owner = tokio::task::spawn_blocking(move || {
        let index = BackupIndex::open(&index_path)?;
        index.archive_owner(&archive)
    })
    .await;
    let owner = match owner {
        Ok(Ok(Some(owner))) => owner,
        Ok(Ok(None)) => return job_error(JobError::Invalid("archiveId")),
        _ => {
            return no_store(
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({"error": "backup-index"}),
            );
        }
    };
    match with_jobs(&state, move |store| {
        store.player_restore(
            &node,
            &body.command_request_id,
            &body.archive_id,
            owner.as_deref(),
            body.for_steam_id.as_deref(),
            now_ms(),
        )
    })
    .await
    {
        Ok((job, replayed)) => no_store(
            if replayed {
                StatusCode::OK
            } else {
                StatusCode::CREATED
            },
            json!({"job": job, "replayed": replayed}),
        ),
        Err(response) => *response,
    }
}

async fn sync_once(config: BackupConfig, status: Arc<Mutex<SyncStatus>>) {
    sync_all(&config, &status).await;
}

/// Unattended cleanup: off unless `HEIMDALL_BACKUP_UNATTENDED_CLEANUP=1` and a
/// target node is named. Each due F20 slot becomes one archive-first apply job,
/// capped at `HEIMDALL_BACKUP_UNATTENDED_MAX_REMOVALS` (default 5, at most 50).
#[derive(Clone, Debug)]
pub struct UnattendedConfig {
    pub node: String,
    pub max_removals: u32,
    pub interval: Duration,
}

impl UnattendedConfig {
    pub fn from_env() -> Option<Self> {
        if std::env::var("HEIMDALL_BACKUP_UNATTENDED_CLEANUP")
            .ok()
            .as_deref()
            != Some("1")
        {
            return None;
        }
        let node = std::env::var("HEIMDALL_BACKUP_UNATTENDED_NODE").ok()?;
        NodeId::new(&node).filter(|n| n.as_str() == node)?;
        let max_removals = std::env::var("HEIMDALL_BACKUP_UNATTENDED_MAX_REMOVALS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(5)
            .clamp(1, crate::backup_jobs::MAX_REMOVALS_CAP);
        let seconds = std::env::var("HEIMDALL_BACKUP_UNATTENDED_SECONDS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(30)
            .max(5);
        Some(Self {
            node,
            max_removals,
            interval: Duration::from_secs(seconds),
        })
    }
}

async fn unattended_loop(index: PathBuf, config: UnattendedConfig) {
    loop {
        let (path, node, cap) = (index.clone(), config.node.clone(), config.max_removals);
        let _ = tokio::task::spawn_blocking(move || {
            BackupJobStore::open(&path)
                .and_then(|mut store| store.unattended_tick(&node, cap, now_ms()))
        })
        .await;
        tokio::time::sleep(config.interval).await;
    }
}
