//! Host side of L1's bridge channel (`heimdall/BRIDGE-CHANNEL.md`,
//! §Host integration).
//!
//! Before every Keen launch the supervisor mints a fresh 128-bit boot session,
//! enrolls `{node, world, session}` with the Controller using the operator
//! credential, and writes `heimdall.bridge-credential.v1` to
//! `<instance root>\heimdall\bridge-credential.json`. Keen receives the
//! absolute path in [`ENV_VAR`]; the plugin reads it once at `Init`.
//!
//! - A session is never reused. A lost reply, a timeout or a
//!   `409 session-already-enrolled` is answered by enrolling a **new** session
//!   (the lost credential is superseded either way).
//! - The file is UTF-8 without BOM, at most 4 KiB, written atomically (temp
//!   file, flush, rename). Its DACL is set on the file itself and protected
//!   (no inheritance): full control for the account running the supervisor
//!   and Keen, and `SYSTEM`; nothing else.
//! - It is deleted when the boot ends. Enrollment fails closed: on any error
//!   Keen still starts without the file and `status.json` says why.

use crate::fsutil;
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use std::io::{self, Read};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const ENV_VAR: &str = "HEIMDALL_BRIDGE_FILE";
pub const DIRECTORY: &str = "heimdall";
pub const FILE: &str = "bridge-credential.json";
pub const FILE_SCHEMA: &str = "heimdall.bridge-credential.v1";
const ENROLLMENT_SCHEMA: &str = "heimdall.enrollment.v1";
const MIN_OPERATOR_TOKEN: usize = 32;
const MAX_RESPONSE: u64 = 64 * 1024;
const MAX_FILE: usize = 4096;
/// A first attempt plus one retry with a new session.
/// Sessions tried per boot. A lost reply, a 409, or a busy Controller (503,
/// or 504 when its store write outlasts the request) moves to a new session.
const ATTEMPTS: usize = 4;

/// Pause before the next attempt after a busy Controller: 1 s, 2 s, 4 s.
fn backoff(attempt: usize) -> Duration {
    Duration::from_secs(1 << attempt.min(2))
}

/// 503 and 504 mean the Controller is busy, not that it refused.
fn transient(status: u16) -> bool {
    status == 503 || status == 504
}

pub struct BridgeConfig {
    pub controller: SocketAddr,
    operator_token: String,
}

impl BridgeConfig {
    pub fn load(controller: &str, token_file: &Path) -> Result<Self, String> {
        let controller: SocketAddr = controller
            .parse()
            .map_err(|_| "bridge.controller must be a loopback address:port")?;
        if !controller.ip().is_loopback() {
            return Err("bridge.controller must be a loopback address".into());
        }
        let mut token = String::new();
        std::fs::File::open(token_file)
            .and_then(|file| file.take(4097).read_to_string(&mut token))
            .map_err(|error| format!("cannot read the operator token file: {error}"))?;
        let token = token.trim().to_string();
        if token.len() < MIN_OPERATOR_TOKEN
            || token.len() > 4096
            || token.contains(char::is_whitespace)
        {
            return Err("the operator token file must hold one token of 32–4096 characters".into());
        }
        Ok(Self {
            controller,
            operator_token: token,
        })
    }

    /// `http://127.0.0.1:<port>` / `http://[::1]:<port>`, as the file wants.
    fn base(&self) -> String {
        format!("http://{}", self.controller)
    }
}

/// `heimdall.bridge-credential.v1`.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct BridgeFile {
    pub schema: String,
    pub controller: String,
    pub cluster: String,
    pub node: String,
    pub world: String,
    pub session: String,
    pub sequence: String,
    pub credential: String,
}

/// Never prints the credential (L9-01 #14).
impl std::fmt::Debug for BridgeFile {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("BridgeFile")
            .field("schema", &self.schema)
            .field("controller", &self.controller)
            .field("cluster", &self.cluster)
            .field("node", &self.node)
            .field("world", &self.world)
            .field("session", &self.session)
            .field("sequence", &self.sequence)
            .field("credential", &"<redacted>")
            .finish()
    }
}

/// Print a warning (once per call) when accounts other than this one,
/// SYSTEM and Administrators can read a token file, as the Controller does
/// for its own (L9-01 #14).
pub fn warn_if_readable(path: &Path, what: &str) {
    match readers_beyond_owner(path) {
        Ok(readers) if !readers.is_empty() => println!(
            "warning={what}-readable-by-others readers={} path={:?}",
            readers.join(","),
            path.display().to_string()
        ),
        Ok(_) => {}
        Err(error) => println!(
            "warning={what}-acl-unreadable error={:?} path={:?}",
            error.kind(),
            path.display().to_string()
        ),
    }
}

/// SIDs beyond this account, SYSTEM and Administrators that the file's DACL
/// lets read it. A null DACL lets everyone in (`S-1-1-0`). The same check as
/// the Controller's `token_file::readers_beyond_owner`.
#[cfg(windows)]
pub fn readers_beyond_owner(path: &Path) -> io::Result<Vec<String>> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{ERROR_SUCCESS, GENERIC_ALL, GENERIC_READ, LocalFree};
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, GetNamedSecurityInfoW, SE_FILE_OBJECT,
    };
    use windows_sys::Win32::Security::{
        ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, GetAce, INHERIT_ONLY_ACE,
        PSECURITY_DESCRIPTOR,
    };
    use windows_sys::Win32::Storage::FileSystem::FILE_READ_DATA;
    // ACCESS_ALLOWED_ACE_TYPE and MAXIMUM_ALLOWED (winnt.h).
    const ALLOWED: u8 = 0;
    const MAXIMUM_ALLOWED: u32 = 0x0200_0000;
    const TRUSTED: [&str; 2] = ["S-1-5-18", "S-1-5-32-544"];

    let owner = current_user_sid()?;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: wide is NUL-terminated; descriptor is LocalFree'd below and
    // dacl points into it.
    let status = unsafe {
        GetNamedSecurityInfoW(
            wide.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut dacl,
            std::ptr::null_mut(),
            &mut descriptor,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    let mut readers = Vec::new();
    if dacl.is_null() {
        readers.push("S-1-1-0".to_string());
    } else {
        // SAFETY: dacl is a valid ACL inside descriptor.
        let count = u32::from(unsafe { (*dacl).AceCount });
        for index in 0..count {
            let mut ace: *mut core::ffi::c_void = std::ptr::null_mut();
            // SAFETY: index is below AceCount.
            if unsafe { GetAce(dacl, index, &mut ace) } == 0 || ace.is_null() {
                continue;
            }
            // SAFETY: every ACE starts with an ACE_HEADER.
            let header = unsafe { &*(ace as *const ACE_HEADER) };
            if header.AceType != ALLOWED || u32::from(header.AceFlags) & INHERIT_ONLY_ACE != 0 {
                continue;
            }
            // SAFETY: an access-allowed ACE has this layout; its SID starts
            // at SidStart and lies within the ACE.
            let allowed = unsafe { &*(ace as *const ACCESS_ALLOWED_ACE) };
            if allowed.Mask & (FILE_READ_DATA | GENERIC_READ | GENERIC_ALL | MAXIMUM_ALLOWED) == 0 {
                continue;
            }
            let sid_ptr = (&allowed.SidStart as *const u32).cast_mut().cast();
            let mut text = std::ptr::null_mut();
            // SAFETY: sid_ptr is a valid SID; the string is LocalFree'd below.
            if unsafe { ConvertSidToStringSidW(sid_ptr, &mut text) } == 0 {
                continue;
            }
            // SAFETY: text is a NUL-terminated wide string from the API.
            let sid = unsafe {
                let mut end = 0;
                while *text.add(end) != 0 {
                    end += 1;
                }
                let value = String::from_utf16_lossy(std::slice::from_raw_parts(text, end));
                LocalFree(text.cast());
                value
            };
            if sid != owner && !TRUSTED.contains(&sid.as_str()) && !readers.contains(&sid) {
                readers.push(sid);
            }
        }
    }
    // SAFETY: descriptor came from GetNamedSecurityInfoW.
    unsafe { LocalFree(descriptor) };
    Ok(readers)
}

#[cfg(not(windows))]
pub fn readers_beyond_owner(path: &Path) -> io::Result<Vec<String>> {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(path)?.permissions().mode();
    Ok(if mode & 0o044 != 0 {
        vec![format!("mode {:o}", mode & 0o777)]
    } else {
        Vec::new()
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EnrollResponse {
    schema: String,
    cluster: String,
    node: String,
    world: String,
    session: String,
    sequence: String,
    credential: String,
}

/// A random, nonzero 128-bit boot session as 32 lowercase hex digits.
pub fn new_session() -> Result<String, String> {
    loop {
        let bytes = crate::multi::random_bytes::<16>()?;
        if bytes.iter().any(|byte| *byte != 0) {
            return Ok(hex(&bytes));
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn is_hex(text: &str, length: usize) -> bool {
    text.len() == length
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// The world ID sent at enrollment. An explicit `world_id` (32 hex) wins;
/// otherwise a stable ID is derived from the node and the configured world
/// name: the first 128 bits of SHA-1("heimdall-world\n{node}\n{world name}").
/// Give a restored or different save a new explicit `world_id`.
pub fn world_id(explicit: Option<&str>, node: &str, world_name: &str) -> Result<String, String> {
    if let Some(explicit) = explicit {
        let lower = explicit.to_ascii_lowercase();
        if !is_hex(&lower, 32) || lower.bytes().all(|byte| byte == b'0') {
            return Err("world_id must be 32 hex digits and nonzero".into());
        }
        return Ok(lower);
    }
    let digest = Sha1::digest(format!("heimdall-world\n{node}\n{world_name}").as_bytes());
    let mut id = hex(&digest[..16]);
    if id.bytes().all(|byte| byte == b'0') {
        id.replace_range(31.., "1");
    }
    Ok(id)
}

/// The node name the Controller accepts: lowercase `[a-z0-9_-]{1,64}`.
pub fn canonical_node(node: &str) -> Result<&str, String> {
    let valid = !node.is_empty()
        && node.len() <= 64
        && node.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_' || byte == b'-'
        });
    if valid {
        Ok(node)
    } else {
        Err(format!(
            "node_id {node:?} is not canonical for the bridge (lowercase [a-z0-9_-], 1–64)"
        ))
    }
}

enum Attempt {
    Enrolled(BridgeFile),
    /// The reply was lost or the session was taken: enroll a new session.
    Retry(String),
    /// The Controller was busy or silent: wait, then a new session.
    Busy(String),
    Refused(String),
}

/// Enroll a fresh boot session for `node` and `world`. Never reuses a session.
/// `join` (L1-17) is the address players type to join this server
/// (`public_host:game port`) and its source; the Controller uses it to send
/// players home unless the operator's lobby settings name one.
pub fn enroll(
    config: &BridgeConfig,
    node: &str,
    world: &str,
    join: Option<(&str, &str)>,
) -> Result<BridgeFile, String> {
    let node = canonical_node(node)?;
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .pool_max_idle_per_host(0)
        .build()
        .map_err(|_| "cannot initialize the Controller client")?;
    let mut last = String::new();
    for index in 0..ATTEMPTS {
        let session = new_session()?;
        match attempt(&client, config, node, world, &session, join) {
            Attempt::Enrolled(file) => return Ok(file),
            Attempt::Retry(reason) => last = reason,
            Attempt::Busy(reason) => {
                last = reason;
                if index + 1 < ATTEMPTS {
                    std::thread::sleep(backoff(index));
                }
            }
            Attempt::Refused(reason) => return Err(reason),
        }
    }
    Err(format!("{last} (after {ATTEMPTS} sessions)"))
}

fn attempt(
    client: &reqwest::blocking::Client,
    config: &BridgeConfig,
    node: &str,
    world: &str,
    session: &str,
    join: Option<(&str, &str)>,
) -> Attempt {
    let mut body = serde_json::json!({ "node": node, "world": world, "session": session });
    if let Some((address, source)) = join {
        body["joinAddress"] = serde_json::json!(address);
        body["joinAddressSource"] = serde_json::json!(source);
    }
    let response = match client
        .post(format!("{}/v1/nodes/enroll", config.base()))
        .bearer_auth(&config.operator_token)
        .header("Content-Type", "application/json")
        .body(body.to_string())
        .send()
    {
        Ok(response) => response,
        Err(_) => return Attempt::Busy("the Controller did not answer the enrollment".into()),
    };
    let status = response.status().as_u16();
    let mut text = Vec::new();
    if response.take(MAX_RESPONSE).read_to_end(&mut text).is_err() {
        // The enrollment may have happened; its credential is unknown, so a
        // new session supersedes it.
        return Attempt::Retry("the enrollment reply was cut off".into());
    }
    if status != 200 {
        let code = serde_json::from_slice::<serde_json::Value>(&text)
            .ok()
            .and_then(|value| {
                value
                    .get("error")
                    .and_then(|e| e.as_str())
                    .map(String::from)
            })
            .unwrap_or_else(|| "unknown".into());
        let reason = format!("enrollment refused: {status} {code}");
        return if status == 409 {
            Attempt::Retry(reason)
        } else if transient(status) {
            Attempt::Busy(reason)
        } else {
            Attempt::Refused(reason)
        };
    }
    let Ok(reply) = serde_json::from_slice::<EnrollResponse>(&text) else {
        return Attempt::Refused("invalid enrollment response".into());
    };
    let valid = reply.schema == ENROLLMENT_SCHEMA
        && reply.node == node
        && reply.world == world
        && reply.session == session
        && is_hex(&reply.cluster, 32)
        && is_hex(&reply.credential, 64)
        && !reply.sequence.is_empty()
        && reply.sequence.bytes().all(|byte| byte.is_ascii_digit());
    if !valid {
        return Attempt::Refused(
            "the enrollment response does not match this node, world and session".into(),
        );
    }
    Attempt::Enrolled(BridgeFile {
        schema: FILE_SCHEMA.into(),
        controller: config.base(),
        cluster: reply.cluster,
        node: reply.node,
        world: reply.world,
        session: reply.session,
        sequence: reply.sequence,
        credential: reply.credential,
    })
}

/// The current boot's bridge file, if present and well formed.
pub fn read(instance: &Path) -> Option<BridgeFile> {
    let bytes = std::fs::read(path_in(instance)).ok()?;
    if bytes.len() > MAX_FILE {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

/// `POST /v1/nodes/{node}/revoke {"session"}` with the operator credential:
/// the boot's credential gets 401 at once, durably. `Ok(true)` when it had
/// already been revoked.
pub fn revoke(config: &BridgeConfig, node: &str, session: &str) -> Result<bool, String> {
    let node = canonical_node(node)?;
    if !is_hex(session, 32) {
        return Err("the session to revoke is not 32 lowercase hex digits".into());
    }
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .pool_max_idle_per_host(0)
        .build()
        .map_err(|_| "cannot initialize the Controller client")?;
    // Revocation is idempotent (`already`), so a busy or silent Controller is
    // simply asked again.
    let mut index = 0;
    let (status, value) = loop {
        let reply = client
            .post(format!("{}/v1/nodes/{node}/revoke", config.base()))
            .bearer_auth(&config.operator_token)
            .header("Content-Type", "application/json")
            .body(serde_json::json!({ "session": session }).to_string())
            .send();
        let busy = match reply {
            Ok(response) => {
                let status = response.status().as_u16();
                let mut text = Vec::new();
                let _ = response.take(MAX_RESPONSE).read_to_end(&mut text);
                let value = serde_json::from_slice::<serde_json::Value>(&text).unwrap_or_default();
                if !transient(status) {
                    break (status, value);
                }
                format!("revocation refused: {status} (Controller busy)")
            }
            Err(_) => "the Controller did not answer the revocation".to_string(),
        };
        index += 1;
        if index >= ATTEMPTS {
            return Err(busy);
        }
        std::thread::sleep(backoff(index - 1));
    };
    if status != 200 {
        let code = value["error"].as_str().unwrap_or("unknown");
        return Err(format!("revocation refused: {status} {code}"));
    }
    if value["schema"] != "heimdall.revocation.v1"
        || value["node"] != node
        || value["session"] != session
    {
        return Err("the revocation reply names a different node or session".into());
    }
    Ok(value["already"].as_bool().unwrap_or(false))
}

/// A restart a passed `!vote restart` asked for (L5's
/// `GET /v1/commands/restart-request`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestartRequest {
    pub request_id: String,
    pub node: String,
    pub at_unix_ms: u64,
}

fn operator_client() -> Result<reqwest::blocking::Client, String> {
    reqwest::blocking::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .pool_max_idle_per_host(0)
        .build()
        .map_err(|_| "cannot initialize the Controller client".to_string())
}

/// L1's restart lobby: how long to wait for players to leave a node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Drain {
    pub players: u64,
    pub wait_seconds: u64,
}

/// The longest the lobby may hold a restart (L1-11's contract).
pub const MAX_DRAIN_SECONDS: u64 = 20;

fn lobby_client() -> Result<reqwest::blocking::Client, String> {
    reqwest::blocking::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(3))
        .pool_max_idle_per_host(0)
        .build()
        .map_err(|_| "cannot initialize the Controller client".to_string())
}

/// `POST /v1/lobby/nodes/{node}/lifecycle` with `{"event", "boot"}`:
/// `draining`, `ready`, `crashed` or `down`. A 404 (lobby or player transfer
/// off) and a missing field both mean "nothing to wait for".
pub fn lifecycle(
    config: &BridgeConfig,
    node: &str,
    event: &str,
    boot: &str,
) -> Result<Drain, String> {
    let node = canonical_node(node)?;
    let response = lobby_client()?
        .post(format!("{}/v1/lobby/nodes/{node}/lifecycle", config.base()))
        .bearer_auth(&config.operator_token)
        .header("Content-Type", "application/json")
        .body(serde_json::json!({ "event": event, "boot": boot }).to_string())
        .send()
        .map_err(|_| "the Controller did not answer".to_string())?;
    let status = response.status().as_u16();
    let mut text = Vec::new();
    let _ = response.take(MAX_RESPONSE).read_to_end(&mut text);
    match status {
        200 => {
            let value: serde_json::Value =
                serde_json::from_slice(&text).map_err(|_| "lifecycle reply is not JSON")?;
            Ok(Drain {
                players: value["players"].as_u64().unwrap_or(0),
                // L1's Controller answers `waitSeconds` (camelCase, as its
                // other replies); the draft contract said `wait_seconds`.
                wait_seconds: value["waitSeconds"]
                    .as_u64()
                    .or_else(|| value["wait_seconds"].as_u64())
                    .unwrap_or(0)
                    .min(MAX_DRAIN_SECONDS),
            })
        }
        404 => Ok(Drain::default()),
        status => Err(format!("lifecycle refused: {status}")),
    }
}

/// `GET /v1/lobby/nodes/{node}/drain`: whether every player has left.
pub fn drain_done(config: &BridgeConfig, node: &str) -> Result<bool, String> {
    let node = canonical_node(node)?;
    let response = lobby_client()?
        .get(format!("{}/v1/lobby/nodes/{node}/drain", config.base()))
        .bearer_auth(&config.operator_token)
        .send()
        .map_err(|_| "the Controller did not answer".to_string())?;
    let status = response.status().as_u16();
    let mut text = Vec::new();
    let _ = response.take(MAX_RESPONSE).read_to_end(&mut text);
    match status {
        200 => Ok(serde_json::from_slice::<serde_json::Value>(&text)
            .ok()
            .and_then(|value| value["done"].as_bool())
            .unwrap_or(false)),
        404 => Ok(true),
        status => Err(format!("drain refused: {status}")),
    }
}

/// The pending vote restart, if any.
pub fn restart_request(config: &BridgeConfig) -> Result<Option<RestartRequest>, String> {
    let response = operator_client()?
        .get(format!("{}/v1/commands/restart-request", config.base()))
        .bearer_auth(&config.operator_token)
        .send()
        .map_err(|_| "the Controller did not answer".to_string())?;
    let status = response.status().as_u16();
    let mut text = Vec::new();
    let _ = response.take(MAX_RESPONSE).read_to_end(&mut text);
    if status != 200 {
        return Err(format!("restart-request refused: {status}"));
    }
    let value: serde_json::Value =
        serde_json::from_slice(&text).map_err(|_| "restart-request reply is not JSON")?;
    if value["schema"] != "heimdall.restart-request.v1" {
        return Err("restart-request reply has an unknown schema".into());
    }
    let request = &value["request"];
    if request.is_null() {
        return Ok(None);
    }
    // `atUnixMs` is a decimal string in L5's store; accept a number too.
    let at_unix_ms = match &request["atUnixMs"] {
        serde_json::Value::String(text) => text.parse().ok(),
        serde_json::Value::Number(number) => number.as_u64(),
        _ => None,
    }
    .ok_or("restart-request has no atUnixMs")?;
    Ok(Some(RestartRequest {
        request_id: request["requestId"]
            .as_str()
            .unwrap_or_default()
            .to_string(),
        node: request["node"]
            .as_str()
            .ok_or("restart-request has no node")?
            .to_string(),
        at_unix_ms,
    }))
}

/// Clears the pending vote restart (audited by the Controller).
pub fn clear_restart_request(config: &BridgeConfig) -> Result<(), String> {
    let response = operator_client()?
        .delete(format!("{}/v1/commands/restart-request", config.base()))
        .bearer_auth(&config.operator_token)
        .send()
        .map_err(|_| "the Controller did not answer".to_string())?;
    match response.status().as_u16() {
        200 => Ok(()),
        status => Err(format!("clearing the restart request refused: {status}")),
    }
}

/// The longest a pre-restart backup may wait (BACKUP-SCHEDULES.md §4).
pub const MAX_RESTART_BACKUP_WAIT: u64 = 300;

/// What became of a backup before a scheduled restart (§4). It never blocks
/// or delays the restart; this is only logged and shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestartBackup {
    /// `succeeded`, `failed`, `timeout`, `skipped` or `error`.
    pub outcome: &'static str,
    pub job: Option<String>,
    /// Why, in a word or two: `before-restart-off`, `capture-all-running`,
    /// `backup-plugin-absent`, `no-controller`, `status=500`, ...
    pub detail: String,
}

impl RestartBackup {
    fn new(outcome: &'static str, job: Option<String>, detail: impl Into<String>) -> Self {
        Self {
            outcome,
            job,
            detail: detail.into(),
        }
    }
}

/// `GET /v1/backup/settings?node=<node>`: the server's effective
/// `beforeRestart` (its own row, then the cluster row, then off).
pub fn before_restart_enabled(config: &BridgeConfig, node: &str) -> Result<bool, String> {
    let node = canonical_node(node)?;
    let response = operator_client()?
        .get(format!("{}/v1/backup/settings?node={node}", config.base()))
        .bearer_auth(&config.operator_token)
        .send()
        .map_err(|_| "the Controller did not answer".to_string())?;
    let status = response.status().as_u16();
    let mut text = Vec::new();
    let _ = response.take(MAX_RESPONSE).read_to_end(&mut text);
    match status {
        200 => {
            let value: serde_json::Value =
                serde_json::from_slice(&text).map_err(|_| "backup settings reply is not JSON")?;
            Ok(value["settings"]["beforeRestart"]
                .as_bool()
                .or_else(|| value["beforeRestart"].as_bool())
                .unwrap_or(false))
        }
        // A Controller without the 0.2 backup routes: the setting can't be on.
        404 => Ok(false),
        status => Err(format!("status={status}")),
    }
}

/// L4-27: `GET /v1/world/distance?node=<node>`: the server's effective view
/// and sync distance and where it came from (`node` or `cluster`), or `None`
/// when nothing is saved (`server-cfg`) or the Controller predates the route.
pub fn distance_settings(
    config: &BridgeConfig,
    node: &str,
) -> Result<Option<(crate::distance::Distances, String)>, String> {
    let node = canonical_node(node)?;
    let response = operator_client()?
        .get(format!("{}/v1/world/distance?node={node}", config.base()))
        .bearer_auth(&config.operator_token)
        .send()
        .map_err(|_| "the Controller did not answer".to_string())?;
    let status = response.status().as_u16();
    let mut text = Vec::new();
    let _ = response.take(MAX_RESPONSE).read_to_end(&mut text);
    match status {
        200 => {
            let value: serde_json::Value =
                serde_json::from_slice(&text).map_err(|_| "distance reply is not JSON")?;
            let settings = &value["settings"];
            if settings.is_null() {
                return Ok(None);
            }
            let metres = |name: &str| {
                settings[name]
                    .as_u64()
                    .and_then(|value| u32::try_from(value).ok())
                    .ok_or_else(|| format!("distance reply has no {name}"))
            };
            let source = value["source"].as_str().unwrap_or("unknown").to_string();
            Ok(Some((
                crate::distance::Distances {
                    view: metres("viewDistance")?,
                    sync: metres("syncDistance")?,
                },
                source,
            )))
        }
        404 => Ok(None),
        status => Err(format!("status={status}")),
    }
}

/// L4-27: `POST /v1/world/distance/applied?node=<node>`: what this start
/// wrote. Best effort: the caller logs a failure and carries on.
pub fn report_distance(
    config: &BridgeConfig,
    node: &str,
    report: &serde_json::Value,
) -> Result<(), String> {
    let node = canonical_node(node)?;
    let response = operator_client()?
        .post(format!(
            "{}/v1/world/distance/applied?node={node}",
            config.base()
        ))
        .bearer_auth(&config.operator_token)
        .header("Content-Type", "application/json")
        .body(serde_json::to_vec(report).map_err(|_| "cannot encode the report".to_string())?)
        .send()
        .map_err(|_| "the Controller did not answer".to_string())?;
    match response.status().as_u16() {
        200 | 404 => Ok(()),
        status => Err(format!("status={status}")),
    }
}

/// `POST /v1/backup/capture-all?node=<node>&trigger=before-restart&wait=<s>`
/// with a client timeout of `wait + 10` s. Every answer maps to an outcome;
/// nothing here is retried or waited on beyond that timeout.
pub fn capture_before_restart(config: &BridgeConfig, node: &str, wait: u64) -> RestartBackup {
    let node = match canonical_node(node) {
        Ok(node) => node,
        Err(error) => return RestartBackup::new("error", None, error),
    };
    let wait = wait.min(MAX_RESTART_BACKUP_WAIT);
    let client = match reqwest::blocking::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(wait + 10))
        .pool_max_idle_per_host(0)
        .build()
    {
        Ok(client) => client,
        Err(_) => return RestartBackup::new("error", None, "client"),
    };
    let response = match client
        .post(format!(
            "{}/v1/backup/capture-all?node={node}&trigger=before-restart&wait={wait}",
            config.base()
        ))
        .bearer_auth(&config.operator_token)
        .send()
    {
        Ok(response) => response,
        Err(error) if error.is_timeout() => {
            return RestartBackup::new("timeout", None, format!("no answer within {}s", wait + 10));
        }
        Err(_) => return RestartBackup::new("error", None, "controller-down"),
    };
    let status = response.status().as_u16();
    let mut text = Vec::new();
    if let Err(error) = response.take(MAX_RESPONSE).read_to_end(&mut text) {
        // The headers came, but the body didn't in time.
        let outcome = if error.kind() == io::ErrorKind::TimedOut {
            "timeout"
        } else {
            "error"
        };
        return RestartBackup::new(outcome, None, "reply cut short");
    }
    let value: serde_json::Value = serde_json::from_slice(&text).unwrap_or_default();
    let job = value["job"]["jobId"]
        .as_str()
        .or_else(|| value["job"]["id"].as_str())
        .or_else(|| value["jobId"].as_str())
        .or_else(|| value["job"].as_str())
        .map(str::to_string);
    match status {
        200 | 201 => match value["state"]
            .as_str()
            .or_else(|| value["job"]["state"].as_str())
        {
            Some("succeeded") => RestartBackup::new("succeeded", job, "done"),
            Some("failed") => RestartBackup::new("failed", job, "job failed"),
            // The wait ran out with the job still going: it may finish, or be
            // cut short by the restart's own stop.
            Some("running") | Some("queued") => RestartBackup::new("timeout", job, "still running"),
            other => RestartBackup::new("error", job, format!("state={}", other.unwrap_or("none"))),
        },
        409 => match value["error"].as_str().or_else(|| value["code"].as_str()) {
            Some(code @ ("capture-all-running" | "backup-plugin-absent")) => {
                RestartBackup::new("skipped", job, code)
            }
            other => RestartBackup::new("error", job, format!("409 {}", other.unwrap_or(""))),
        },
        // A Controller without the route: nothing to do, the restart goes on.
        404 => RestartBackup::new("skipped", None, "capture-all-unavailable"),
        status => RestartBackup::new("error", job, format!("status={status}")),
    }
}

/// The whole pre-restart step, for a background thread: read the server's
/// effective `beforeRestart`, then capture if it is on.
pub fn restart_backup(config: Option<&BridgeConfig>, node: &str, wait: u64) -> RestartBackup {
    let Some(config) = config else {
        return RestartBackup::new("skipped", None, "no-controller");
    };
    match before_restart_enabled(config, node) {
        Ok(false) => RestartBackup::new("skipped", None, "before-restart-off"),
        Ok(true) => capture_before_restart(config, node, wait),
        Err(error) => RestartBackup::new("error", None, format!("settings: {error}")),
    }
}

pub fn path_in(instance: &Path) -> PathBuf {
    instance.join(DIRECTORY).join(FILE)
}

/// Write the file atomically with its own protected DACL. Returns its path.
pub fn write(instance: &Path, file: &BridgeFile) -> Result<PathBuf, String> {
    let directory = instance.join(DIRECTORY);
    std::fs::create_dir_all(&directory)
        .map_err(|error| format!("cannot create the bridge directory: {error}"))?;
    let path = directory.join(FILE);
    let bytes = serde_json::to_vec(file).map_err(|error| error.to_string())?;
    if bytes.len() > MAX_FILE {
        return Err("the bridge file would exceed 4 KiB".into());
    }
    // L9-01 #14: a temp file left by a crash (this or an earlier process;
    // only one supervisor owns an instance) would make the create-new
    // write fail and block enrollment, so stale ones are cleared first.
    let prefix = format!(".{FILE}.");
    for entry in std::fs::read_dir(&directory)
        .into_iter()
        .flatten()
        .flatten()
    {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with(&prefix) && name.ends_with(".tmp") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    let temp = directory.join(format!(".{FILE}.{}.tmp", std::process::id()));
    let result = write_private(&temp, &bytes)
        .and_then(|()| std::fs::rename(&temp, &path))
        .and_then(|()| fsutil::sync_dir(&directory).map(drop));
    if let Err(error) = result {
        let _ = std::fs::remove_file(&temp);
        return Err(format!("cannot write the bridge file: {error}"));
    }
    Ok(path)
}

/// Atomically replace `path` with `bytes`, readable only by this account
/// and SYSTEM (a protected DACL of its own, whatever the folder allows).
pub fn write_private_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let directory = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no parent folder"))?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("private");
    let temp = directory.join(format!(".{name}.{}.tmp", std::process::id()));
    let _ = std::fs::remove_file(&temp);
    let result = write_private(&temp, bytes)
        .and_then(|()| std::fs::rename(&temp, path))
        .and_then(|()| fsutil::sync_dir(directory).map(drop));
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

/// Delete the boot's bridge file. `Ok(false)` when there was none.
pub fn remove(instance: &Path) -> io::Result<bool> {
    match fsutil::remove_durable(&path_in(instance)) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// Create `path` new with `D:P(A;;FA;;;<current user>)(A;;FA;;;SY)` and write
/// `bytes` to it, flushed. A rename keeps the file's own DACL.
#[cfg(windows)]
fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::Foundation::{GENERIC_WRITE, INVALID_HANDLE_VALUE, LocalFree};
    use windows_sys::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
    use windows_sys::Win32::Storage::FileSystem::{CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_NORMAL};

    let sid = current_user_sid()?;
    let sddl: Vec<u16> = format!("D:P(A;;FA;;;{sid})(A;;FA;;;SY)")
        .encode_utf16()
        .chain([0])
        .collect();
    let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: sddl is NUL-terminated; descriptor is LocalFree'd below.
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor,
        bInheritHandle: 0,
    };
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: wide is NUL-terminated and attributes holds a valid descriptor.
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            GENERIC_WRITE,
            0,
            &attributes,
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            std::ptr::null_mut(),
        )
    };
    let error = io::Error::last_os_error();
    // SAFETY: descriptor came from the conversion above.
    unsafe { LocalFree(descriptor) };
    if handle == INVALID_HANDLE_VALUE {
        return Err(error);
    }
    // SAFETY: a fresh, owned file handle.
    let mut file = unsafe { std::fs::File::from_raw_handle(handle) };
    file.write_all(bytes)?;
    file.sync_all()
}

#[cfg(windows)]
fn current_user_sid() -> io::Result<String> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::{HANDLE, LocalFree};
    use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: the pseudo-handle is always valid; token receives an owned handle.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: token is a fresh owned handle.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    let mut length = 0u32;
    // SAFETY: a size query with a null buffer.
    unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            std::ptr::null_mut(),
            0,
            &mut length,
        )
    };
    let mut buffer = vec![0u64; (length as usize).div_ceil(8).max(1)];
    // SAFETY: buffer has at least `length` bytes and 8-byte alignment.
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buffer.as_mut_ptr().cast(),
            length,
            &mut length,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the buffer now holds a TOKEN_USER.
    let user = unsafe { &*(buffer.as_ptr() as *const TOKEN_USER) };
    let mut text = std::ptr::null_mut();
    // SAFETY: the SID belongs to the buffer; the string is LocalFree'd below.
    if unsafe { ConvertSidToStringSidW(user.User.Sid, &mut text) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: text is a NUL-terminated wide string from the API.
    let sid = unsafe {
        let mut end = 0;
        while *text.add(end) != 0 {
            end += 1;
        }
        let value = String::from_utf16_lossy(std::slice::from_raw_parts(text, end));
        LocalFree(text.cast());
        value
    };
    Ok(sid)
}

#[cfg(not(windows))]
fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bridge_file_never_prints_its_credential_and_stale_temps_do_not_block() {
        let file = BridgeFile {
            schema: FILE_SCHEMA.into(),
            controller: "http://127.0.0.1:27380".into(),
            cluster: "c".into(),
            node: "alpha".into(),
            world: "w".into(),
            session: "s".into(),
            sequence: "1".into(),
            credential: "secret-credential-value".into(),
        };
        let printed = format!("{file:?}");
        assert!(!printed.contains("secret-credential-value") && printed.contains("<redacted>"));

        let instance = std::env::temp_dir().join(format!(
            "heimdall-bridge-stale-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let directory = instance.join(DIRECTORY);
        std::fs::create_dir_all(&directory).unwrap();
        // A crash left temps, one with this process's own ID.
        let mine = directory.join(format!(".{FILE}.{}.tmp", std::process::id()));
        std::fs::write(&mine, b"half").unwrap();
        std::fs::write(directory.join(format!(".{FILE}.1.tmp")), b"old").unwrap();
        let path = write(&instance, &file).unwrap();
        let back: BridgeFile = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(back, file);
        let left = std::fs::read_dir(&directory)
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
            .count();
        assert_eq!(left, 0);
        // The file written for Keen is private, which the warning check sees.
        assert!(readers_beyond_owner(&path).unwrap().is_empty());
        std::fs::remove_dir_all(instance).unwrap();
    }

    #[test]
    fn derives_a_stable_world_id_and_validates_ids_and_nodes() {
        let first = world_id(None, "alpha", "Green Station").unwrap();
        assert_eq!(first.len(), 32);
        assert_eq!(first, world_id(None, "alpha", "Green Station").unwrap());
        assert_ne!(first, world_id(None, "beta", "Green Station").unwrap());
        assert_eq!(
            world_id(Some("000000000000000000000000000000AB"), "x", "y").unwrap(),
            "000000000000000000000000000000ab"
        );
        assert!(world_id(Some("00000000000000000000000000000000"), "x", "y").is_err());
        assert!(world_id(Some("abc"), "x", "y").is_err());
        let session = new_session().unwrap();
        assert!(is_hex(&session, 32));
        assert_ne!(session, new_session().unwrap());
        assert!(canonical_node("alpha-1_b").is_ok());
        assert!(canonical_node("Alpha").is_err());
        assert!(canonical_node("").is_err());
    }

    #[test]
    fn writes_the_file_with_its_own_dacl_for_this_account_and_system() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let instance =
            std::env::temp_dir().join(format!("heimdall-bridge-{}-{stamp}", std::process::id()));
        std::fs::create_dir(&instance).unwrap();
        let file = BridgeFile {
            schema: FILE_SCHEMA.into(),
            controller: "http://127.0.0.1:1".into(),
            cluster: "0".repeat(31) + "1",
            node: "alpha".into(),
            world: "a".repeat(32),
            session: "b".repeat(32),
            sequence: "7".into(),
            credential: "c".repeat(64),
        };
        let path = write(&instance, &file).unwrap();
        assert_eq!(path, path_in(&instance));
        let bytes = std::fs::read(&path).unwrap();
        assert!(!bytes.starts_with(&[0xEF, 0xBB, 0xBF]) && bytes.len() <= MAX_FILE);
        let read: BridgeFile = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(read, file);
        // Overwrite (next boot) keeps working and keeps the private DACL.
        write(&instance, &file).unwrap();
        let acl = std::process::Command::new("icacls")
            .arg(&path)
            .output()
            .unwrap();
        let acl = String::from_utf8_lossy(&acl.stdout);
        let entries: Vec<_> = acl.lines().filter(|line| line.contains(":(")).collect();
        assert_eq!(entries.len(), 2, "{acl}");
        assert!(
            entries
                .iter()
                .all(|entry| entry.contains("(F)") && !entry.contains("(I)")),
            "{acl}"
        );
        assert!(acl.contains("SYSTEM"), "{acl}");
        assert!(
            !acl.contains("Everyone") && !acl.contains("Users") && !acl.contains("Authenticated"),
            "{acl}"
        );
        assert!(remove(&instance).unwrap());
        assert!(!path.exists());
        assert!(!remove(&instance).unwrap());
        std::fs::remove_dir_all(instance).unwrap();
    }

    /// A stub Controller for the pre-restart backup (§4): answers settings
    /// and capture-all from a fixed script, records each request line, and
    /// can hold a reply back to make the client time out.
    struct Stub {
        address: SocketAddr,
        requests: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    }

    fn stub(settings: (u16, &'static str), capture: (u16, &'static str), delay: Duration) -> Stub {
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let requests = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = requests.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let seen = seen.clone();
                std::thread::spawn(move || {
                    let mut buffer = vec![0u8; 8192];
                    let read = stream.read(&mut buffer).unwrap_or(0);
                    let head = String::from_utf8_lossy(&buffer[..read]).to_string();
                    let line = head.lines().next().unwrap_or("").to_string();
                    let authorized = head.lines().any(|l| {
                        l.eq_ignore_ascii_case(
                            "authorization: Bearer 0123456789abcdef0123456789abcdef",
                        )
                    });
                    seen.lock()
                        .unwrap()
                        .push(format!("{line} auth={authorized}"));
                    let (status, body) = if line.starts_with("GET /v1/backup/settings") {
                        settings
                    } else {
                        std::thread::sleep(delay);
                        capture
                    };
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                });
            }
        });
        Stub { address, requests }
    }

    fn config(address: SocketAddr) -> BridgeConfig {
        BridgeConfig {
            controller: address,
            operator_token: "0123456789abcdef0123456789abcdef".into(),
        }
    }

    const ON: (u16, &str) = (
        200,
        r#"{"schema":"heimdall.backup-settings.v1","revision":3,"source":"node","settings":{"beforeRestart":true}}"#,
    );
    const OFF: (u16, &str) = (
        200,
        r#"{"schema":"heimdall.backup-settings.v1","revision":1,"source":"default","settings":{"beforeRestart":false}}"#,
    );

    /// A canned reply: status and body.
    type Reply = (u16, &'static str);
    /// Settings reply, capture reply, expected outcome, job and detail.
    type Case = (
        Reply,
        Reply,
        &'static str,
        Option<&'static str>,
        &'static str,
    );

    #[test]
    fn a_pre_restart_backup_maps_every_controller_answer_to_an_outcome() {
        let fast = Duration::ZERO;
        let cases: [Case; 9] = [
            (
                ON,
                (200, r#"{"job":{"jobId":"job-1"},"state":"succeeded"}"#),
                "succeeded",
                Some("job-1"),
                "done",
            ),
            (
                ON,
                (200, r#"{"job":{"jobId":"job-2"},"state":"failed"}"#),
                "failed",
                Some("job-2"),
                "job failed",
            ),
            (
                ON,
                (200, r#"{"job":{"jobId":"job-3"},"state":"running"}"#),
                "timeout",
                Some("job-3"),
                "still running",
            ),
            (
                ON,
                (409, r#"{"error":"backup-plugin-absent"}"#),
                "skipped",
                None,
                "backup-plugin-absent",
            ),
            (
                ON,
                (409, r#"{"error":"capture-all-running","jobId":"job-4"}"#),
                "skipped",
                Some("job-4"),
                "capture-all-running",
            ),
            (
                ON,
                (500, r#"{"error":"boom"}"#),
                "error",
                None,
                "status=500",
            ),
            (ON, (404, ""), "skipped", None, "capture-all-unavailable"),
            (OFF, (500, "{}"), "skipped", None, "before-restart-off"),
            (
                (404, ""),
                (500, "{}"),
                "skipped",
                None,
                "before-restart-off",
            ),
        ];
        for (settings, capture, outcome, job, detail) in cases {
            let controller = stub(settings, capture, fast);
            let result = restart_backup(Some(&config(controller.address)), "alpha", 30);
            assert_eq!(
                result.outcome, outcome,
                "{settings:?} {capture:?}: {result:?}"
            );
            assert_eq!(result.job.as_deref(), job, "{capture:?}");
            assert_eq!(result.detail, detail, "{capture:?}");
            let requests = controller.requests.lock().unwrap().clone();
            assert!(
                requests[0].starts_with("GET /v1/backup/settings?node=alpha "),
                "{requests:?}"
            );
            assert!(
                requests.iter().all(|line| line.ends_with("auth=true")),
                "{requests:?}"
            );
            if settings == ON {
                assert_eq!(requests.len(), 2, "{requests:?}");
                assert!(
                    requests[1].starts_with(
                        "POST /v1/backup/capture-all?node=alpha&trigger=before-restart&wait=30 "
                    ),
                    "{requests:?}"
                );
            } else {
                // Off (or no settings route): no capture is asked for.
                assert_eq!(requests.len(), 1, "{requests:?}");
            }
        }
    }

    #[test]
    fn a_pre_restart_backup_waits_at_most_300_s_and_times_out_at_wait_plus_10() {
        // The wait is capped at 300 s.
        let capped = stub(
            ON,
            (200, r#"{"job":{"jobId":"job-1"},"state":"succeeded"}"#),
            Duration::ZERO,
        );
        let result = restart_backup(Some(&config(capped.address)), "alpha", 900);
        assert_eq!(result.outcome, "succeeded");
        assert!(capped.requests.lock().unwrap()[1].contains("&wait=300 "));
        // A Controller that holds the reply past wait + 10 s: timeout, at once.
        let slow = stub(
            ON,
            (200, r#"{"state":"succeeded"}"#),
            Duration::from_secs(14),
        );
        let started = std::time::Instant::now();
        let result = restart_backup(Some(&config(slow.address)), "alpha", 0);
        let took = started.elapsed();
        assert_eq!(result.outcome, "timeout", "{result:?}");
        assert!(
            took >= Duration::from_secs(9) && took < Duration::from_secs(13),
            "{took:?}"
        );
    }

    #[test]
    fn a_pre_restart_backup_without_a_controller_is_skipped_or_an_error() {
        assert_eq!(
            restart_backup(None, "alpha", 30),
            RestartBackup::new("skipped", None, "no-controller")
        );
        // Nothing listens there: the settings read fails, the outcome is an error.
        let free = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let result = restart_backup(Some(&config(free)), "alpha", 30);
        assert_eq!(result.outcome, "error", "{result:?}");
        assert!(result.detail.starts_with("settings:"), "{result:?}");
    }
}
