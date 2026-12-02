//! L1 slice A: the authenticated joined-transfer write routes.
//!
//! - The happy path drives Register → Retire through HTTP with operator and
//!   per-node-session credentials, including the "reply lost after the
//!   destination saved" retry, which must replay and never re-authorize.
//! - Every refusal (missing credential, another node's credential, a stale
//!   session, a disallowed Origin, a foreign Host) leaves every row of every
//!   table in the store byte-for-byte unchanged.

use heimdall_authority::{
    AttemptId, AttemptKey, CleanupExpectation, CleanupReceipt, ClusterId, GridKey, LogicalGridId,
    NodeId, Owner, OwnerEpoch, Proposal, Replica, SaveReceipt, Session, SessionId, StagedGrid,
    TransferId, WorldId,
};
mod common;

use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::num::{NonZeroU64, NonZeroU128};
use std::path::{Path, PathBuf};
use std::process::{Child, Command as Process, Stdio};
use std::time::{Duration, SystemTime};

const OPERATOR: &str = "l1-operator-token-0123456789abcdef0123";
const PAYLOAD: &[u8] = b"opaque l1 transfer payload";
const CLUSTER: &str = "00000000000000000000000000000001";

fn id(value: u128) -> NonZeroU128 {
    NonZeroU128::new(value).unwrap()
}

fn session(node: &str, world: u128, generation: u128) -> Session {
    Session {
        cluster: ClusterId(id(1)),
        node: NodeId::new(node).unwrap(),
        world: WorldId(id(world)),
        id: SessionId(id(generation)),
    }
}

fn grid() -> GridKey {
    GridKey {
        cluster: ClusterId(id(1)),
        logical_id: LogicalGridId(id(0x21)),
    }
}

fn proposal() -> Proposal {
    Proposal {
        key: AttemptKey {
            transfer: TransferId {
                cluster: ClusterId(id(1)),
                origin: NodeId::new("alpha").unwrap(),
                sequence: NonZeroU64::new(1).unwrap(),
            },
            attempt: AttemptId(id(1000)),
        },
        grid: grid(),
        source: session("alpha", 6, 0x10),
        source_local_entity: 41,
        destination: session("beta", 8, 0x12),
        expected_epoch: OwnerEpoch(3),
    }
}

fn staged() -> StagedGrid {
    StagedGrid {
        payload_digest: Sha256::digest(PAYLOAD).into(),
        structural_digest: [4; 32],
    }
}

fn save_receipt() -> SaveReceipt {
    let proposal = proposal();
    SaveReceipt {
        attempt: proposal.key.clone(),
        logical_grid: proposal.grid,
        replica: Replica {
            session: proposal.destination.clone(),
            local_entity: 900,
        },
        save_generation: NonZeroU64::new(1).unwrap(),
        grid: staged(),
    }
}

fn cleanup_receipt() -> CleanupReceipt {
    let proposal = proposal();
    let expected = CleanupExpectation::derive(&proposal, &staged(), &save_receipt());
    CleanupReceipt {
        attempt: proposal.key.clone(),
        logical_grid: proposal.grid,
        removed: expected.removed.clone(),
        save_generation: NonZeroU64::new(2).unwrap(),
        checkpoint_digest: expected.checkpoint_digest,
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Lab {
    child: Running,
    address: SocketAddr,
    database: PathBuf,
    scratch: Scratch,
    flags: &'static [&'static str],
}

fn launch(scratch: &Path, flags: &[&str]) -> (Running, SocketAddr) {
    let mut child = Running(
        Process::new(env!("CARGO_BIN_EXE_heimdall-controller"))
            .args(["serve", "127.0.0.1:0"])
            .arg(scratch.join("authority.db"))
            .arg(CLUSTER)
            .arg("--operator-token-file")
            .arg(scratch.join("operator.token"))
            .args(flags)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut line = String::new();
    BufReader::new(child.0.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let address = line
        .trim()
        .strip_prefix("listening=")
        .unwrap()
        .parse()
        .unwrap();
    (child, address)
}

fn start(label: &str) -> Lab {
    start_with(label, &[])
}

fn start_with(label: &str, flags: &'static [&'static str]) -> Lab {
    let stamp = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "heimdall-l1-{label}-{}-{stamp}",
        std::process::id()
    ));
    std::fs::create_dir(&path).unwrap();
    let scratch = Scratch(path);
    std::fs::write(scratch.0.join("operator.token"), OPERATOR).unwrap();
    let (child, address) = launch(&scratch.0, flags);
    Lab {
        child,
        address,
        database: scratch.0.join("authority.db"),
        scratch,
        flags,
    }
}

impl Lab {
    /// Stop the Controller and start a new one on the same database.
    fn restart(&mut self) {
        let _ = self.child.0.kill();
        let _ = self.child.0.wait();
        let (child, address) = launch(&self.scratch.0, self.flags);
        self.child = child;
        self.address = address;
    }
}

/// Send one HTTP/1.1 request. `Host` defaults to the listener address unless
/// `headers` supplies one.
/// A busy Controller answers 503 (queue full) or 504 (store deadline). The
/// plugins' contract is to resend the same bytes, which replays: request IDs
/// make writes idempotent, a lost enroll reply re-issues, and reads have no
/// effect. Tests do the same, so a loaded machine slows them, never fails them.
fn send(
    address: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (u16, Value) {
    let mut reply = send_once(address, method, path, headers, body);
    for backoff in [500, 1000, 2000, 4000] {
        if reply.0 != 503 && reply.0 != 504 {
            break;
        }
        std::thread::sleep(Duration::from_millis(backoff));
        reply = send_once(address, method, path, headers, body);
    }
    reply
}

fn send_once(
    address: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (u16, Value) {
    // Longer than the Controller's 30 s write deadline.
    let deadline = Duration::from_secs(40);
    let mut socket = TcpStream::connect_timeout(&address, deadline).unwrap();
    socket.set_read_timeout(Some(deadline)).unwrap();
    socket.set_write_timeout(Some(deadline)).unwrap();
    let mut head = format!("{method} {path} HTTP/1.1\r\n");
    if !headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("host"))
    {
        head.push_str(&format!("Host: {address}\r\n"));
    }
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str(&format!(
        "Content-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
        body.len()
    ));
    socket.write_all(head.as_bytes()).unwrap();
    socket.write_all(body.as_bytes()).unwrap();
    let mut response = String::new();
    socket.read_to_string(&mut response).unwrap();
    let (header, body) = response.split_once("\r\n\r\n").unwrap();
    let status = header
        .split_ascii_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    (status, serde_json::from_str(body).unwrap_or(Value::Null))
}

fn bearer(token: &str) -> String {
    format!("Bearer {token}")
}

fn enroll(lab: &Lab, node: &str, world: u128, generation: u128) -> String {
    let auth = bearer(OPERATOR);
    let (status, body) = send(
        lab.address,
        "POST",
        "/v1/nodes/enroll",
        &[("Authorization", &auth)],
        &json!({
            "node": node,
            "world": format!("{world:032x}"),
            "session": format!("{generation:032x}"),
        })
        .to_string(),
    );
    assert_eq!(status, 200, "{body}");
    body["credential"].as_str().unwrap().to_string()
}

fn commands_path() -> String {
    format!("/v1/authority/{:032x}/commands", grid().logical_id.0)
}

fn write_body(request: u128, expected_revision: i64, command: Value) -> String {
    common::request(request, expected_revision, command).to_string()
}

fn command(
    lab: &Lab,
    token: Option<&str>,
    extra: &[(&str, &str)],
    request: u128,
    expected_revision: i64,
    command: Value,
) -> (u16, Value) {
    let auth = token.map(bearer);
    let mut headers: Vec<(&str, &str)> = extra.to_vec();
    if let Some(auth) = &auth {
        headers.push(("Authorization", auth));
    }
    send(
        lab.address,
        "POST",
        &commands_path(),
        &headers,
        &write_body(request, expected_revision, command),
    )
}

fn proposal_json() -> Value {
    common::proposal(&proposal())
}

fn register() -> Value {
    let owner = Owner {
        node: NodeId::new("alpha").unwrap(),
        epoch: OwnerEpoch(3),
    };
    json!({"register": {"owner": common::owner(&owner)}})
}

fn propose() -> Value {
    json!({"propose": {"proposal": proposal_json()}})
}

fn fence() -> Value {
    json!({"fence": {"proposal": proposal_json()}})
}

fn stage() -> Value {
    json!({"stage": {
        "proposal": proposal_json(),
        "staged": common::staged(&staged()),
        "payloadHex": hex(PAYLOAD),
    }})
}

fn grant() -> Value {
    json!({"grant": {"proposal": proposal_json()}})
}

fn activate() -> Value {
    json!({"activate": {"proposal": proposal_json()}})
}

fn acknowledge() -> Value {
    json!({"acknowledge": {
        "proposal": proposal_json(),
        "receipt": common::save_receipt(&save_receipt()),
    }})
}

fn retire() -> Value {
    json!({"retire": {
        "proposal": proposal_json(),
        "receipt": common::cleanup_receipt(&cleanup_receipt()),
    }})
}

/// Every row of every table, as exact SQLite values, in rowid order.
fn store_rows(database: &Path) -> Vec<(String, Vec<String>)> {
    let connection = Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .expect("open store read-only");
    let mut tables: Vec<String> = connection
        .prepare("SELECT name FROM sqlite_schema WHERE type = 'table' ORDER BY name")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    tables.retain(|name| !name.starts_with("sqlite_"));
    tables
        .into_iter()
        .map(|table| {
            let mut statement = connection
                .prepare(&format!("SELECT * FROM \"{table}\" ORDER BY rowid"))
                .unwrap();
            let columns = statement.column_count();
            let rows = statement
                .query_map([], |row| {
                    let values: Vec<rusqlite::types::Value> = (0..columns)
                        .map(|index| row.get(index))
                        .collect::<Result<_, _>>()?;
                    Ok(format!("{values:?}"))
                })
                .unwrap()
                .map(Result::unwrap)
                .collect();
            (table, rows)
        })
        .collect()
}

fn ok(status: u16, body: &Value, revision: &str) {
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["revision"], revision, "{body}");
}

#[test]
fn joined_transfer_routes_drive_register_to_retire_and_replay_a_lost_reply() {
    let lab = start("happy");
    let alpha = enroll(&lab, "alpha", 6, 0x10);
    let beta = enroll(&lab, "beta", 8, 0x12);

    let (status, body) = command(&lab, Some(OPERATOR), &[], 1, 0, register());
    ok(status, &body, "1");
    let (status, body) = command(&lab, Some(&alpha), &[], 2, 1, propose());
    ok(status, &body, "2");
    let (status, body) = command(&lab, Some(&alpha), &[], 3, 2, fence());
    ok(status, &body, "3");
    let (status, body) = command(&lab, Some(&beta), &[], 4, 3, stage());
    ok(status, &body, "4");
    let (status, body) = command(&lab, Some(OPERATOR), &[], 5, 4, grant());
    ok(status, &body, "5");

    let (status, body) = command(&lab, Some(&beta), &[], 6, 5, activate());
    ok(status, &body, "6");
    assert_eq!(body["newActivation"], true);
    assert_eq!(body["replayedRequest"], false);
    // A lost activation reply is retried with the same request ID: it replays
    // and carries no second permission to spawn.
    let (status, body) = command(&lab, Some(&beta), &[], 6, 5, activate());
    ok(status, &body, "6");
    assert_eq!(body["newActivation"], false);
    assert_eq!(body["replayedRequest"], true);

    // The destination reads its grant; another node cannot.
    let activation = format!("/v1/authority/{:032x}/activation", grid().logical_id.0);
    let beta_auth = bearer(&beta);
    let (status, body) = send(
        lab.address,
        "GET",
        &activation,
        &[("Authorization", &beta_auth)],
        "",
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["state"], "granted");
    let alpha_auth = bearer(&alpha);
    let (status, _) = send(
        lab.address,
        "GET",
        &activation,
        &[("Authorization", &alpha_auth)],
        "",
    );
    assert_eq!(status, 403);

    // The acceptance case: the destination saved, the reply was lost, and the
    // retry reuses the same request. It replays; the store stays at 7.
    let (status, body) = command(&lab, Some(&beta), &[], 7, 6, acknowledge());
    ok(status, &body, "7");

    // After the save, the source reads the committed cleanup checkpoint it
    // must retire with; the destination does not see it.
    let authority = format!("/v1/authority/{:032x}", grid().logical_id.0);
    let (status, body) = send(
        lab.address,
        "GET",
        &authority,
        &[("Authorization", &alpha_auth)],
        "",
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["phase"], "DestinationSaved");
    assert_eq!(
        body["cleanupCheckpointSha256"],
        common::hex(&cleanup_receipt().checkpoint_digest),
        "{body}"
    );
    let (status, body) = send(
        lab.address,
        "GET",
        &authority,
        &[("Authorization", &beta_auth)],
        "",
    );
    assert_eq!(status, 200, "{body}");
    assert!(body.get("cleanupCheckpointSha256").is_none(), "{body}");
    let before = store_rows(&lab.database);
    let (status, body) = command(&lab, Some(&beta), &[], 7, 6, acknowledge());
    ok(status, &body, "7");
    assert_eq!(body["replayedRequest"], true);
    assert_eq!(body["newActivation"], false);
    assert_eq!(store_rows(&lab.database), before);
    // Activation after the save is refused, never re-dispatched.
    let (status, body) = command(&lab, Some(&beta), &[], 8, 7, activate());
    assert_eq!(status, 409, "{body}");

    let (status, body) = command(&lab, Some(&alpha), &[], 9, 7, retire());
    ok(status, &body, "8");

    let operator = bearer(OPERATOR);
    let (status, body) = send(
        lab.address,
        "GET",
        &format!("/v1/authority/{:032x}", grid().logical_id.0),
        &[("Authorization", &operator)],
        "",
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["phase"], "SourceRetired");
    assert_eq!(body["owner_node"], "beta");
    assert_eq!(body["owner_epoch"], "4");
}

#[test]
fn refusals_leave_the_store_byte_for_byte_unchanged() {
    let lab = start("refusals");
    let alpha = enroll(&lab, "alpha", 6, 0x10);
    let beta = enroll(&lab, "beta", 8, 0x12);
    let gamma = enroll(&lab, "gamma", 9, 0x14);
    let (status, body) = command(&lab, Some(OPERATOR), &[], 1, 0, register());
    ok(status, &body, "1");
    let (status, body) = command(&lab, Some(&alpha), &[], 2, 1, propose());
    ok(status, &body, "2");

    // The next valid step is alpha's fence at revision 2. Each refusal below
    // sends exactly that command (or one an honest caller could send) with a
    // single property wrong.
    let before = store_rows(&lab.database);
    let expect = |status: u16, body: Value, want: u16, code: &str| {
        assert_eq!(status, want, "{body}");
        assert_eq!(body["error"], code, "{body}");
    };

    // 1. Missing credential.
    let (status, body) = command(&lab, None, &[], 3, 2, fence());
    expect(status, body, 401, "unauthenticated");
    let (status, body) = command(&lab, Some("not-a-real-credential"), &[], 3, 2, fence());
    expect(status, body, 401, "unauthenticated");

    // 2. Another node's credential: beta (the destination) and gamma (a
    // bystander) cannot report alpha's fence.
    let (status, body) = command(&lab, Some(&beta), &[], 3, 2, fence());
    expect(status, body, 403, "wrong-node");
    let (status, body) = command(&lab, Some(&gamma), &[], 3, 2, fence());
    expect(status, body, 403, "wrong-node");
    // A node cannot issue an operator command, and the operator cannot report
    // a node's evidence.
    let (status, body) = command(&lab, Some(&alpha), &[], 3, 2, grant());
    expect(status, body, 403, "operator-required");
    let (status, body) = command(&lab, Some(OPERATOR), &[], 3, 2, fence());
    expect(status, body, 403, "node-credential-required");
    // The receipt must name the caller's own session.
    let mut forged = acknowledge();
    forged["acknowledge"]["receipt"]["replica"]["session"] = json!(format!("{:032x}", 0x99));
    let (status, body) = command(&lab, Some(&beta), &[], 3, 2, forged);
    expect(status, body, 403, "receipt-session-mismatch");

    // 3. Disallowed Origin with a valid credential (DNS-rebinding shape).
    let (status, body) = command(
        &lab,
        Some(&alpha),
        &[("Origin", "http://attacker.example")],
        3,
        2,
        fence(),
    );
    expect(status, body, 403, "origin-not-allowed");
    // A foreign Host header is refused before authentication.
    let (status, body) = command(
        &lab,
        Some(&alpha),
        &[("Host", "attacker.example")],
        3,
        2,
        fence(),
    );
    expect(status, body, 421, "host-not-allowed");

    // Sensitive reads are refused the same way.
    let authority = format!("/v1/authority/{:032x}", grid().logical_id.0);
    let (status, _) = send(lab.address, "GET", &authority, &[], "");
    assert_eq!(status, 401);
    let gamma_auth = bearer(&gamma);
    let (status, _) = send(
        lab.address,
        "GET",
        &authority,
        &[("Authorization", &gamma_auth)],
        "",
    );
    assert_eq!(status, 403);
    let (status, _) = send(
        lab.address,
        "GET",
        &format!("{authority}/activation"),
        &[("Authorization", &gamma_auth)],
        "",
    );
    assert_eq!(status, 403);

    assert_eq!(
        store_rows(&lab.database),
        before,
        "a refusal changed the store"
    );

    // Positive control: the same fence with alpha's own credential, no Origin
    // and the right Host is accepted, so each refusal above was refused for
    // the property under test.
    let (status, body) = command(&lab, Some(&alpha), &[], 3, 2, fence());
    ok(status, &body, "3");
    let fenced = store_rows(&lab.database);
    assert_ne!(fenced, before);

    // 4. Stale session: beta reboots before staging. The new enrollment
    // invalidates beta's old credential, and the new boot's session cannot
    // stage for the session the proposal names.
    let rebooted = enroll(&lab, "beta", 8, 0x13);
    // The enrollment itself is a legitimate operator write; compare from here.
    let fenced = store_rows(&lab.database);
    let (status, body) = command(&lab, Some(&beta), &[], 4, 3, stage());
    expect(status, body, 401, "unauthenticated");
    let (status, body) = command(&lab, Some(&rebooted), &[], 4, 3, stage());
    expect(status, body, 409, "stale-session");
    let (status, body) = command(&lab, Some(&rebooted), &[], 4, 3, activate());
    expect(status, body, 409, "stale-session");
    assert_eq!(
        store_rows(&lab.database),
        fenced,
        "a stale session changed the store"
    );
}

fn revoke(lab: &Lab, node: &str, generation: u128) -> Value {
    let auth = bearer(OPERATOR);
    let (status, body) = send(
        lab.address,
        "POST",
        &format!("/v1/nodes/{node}/revoke"),
        &[("Authorization", &auth)],
        &json!({"session": format!("{generation:032x}")}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    body
}

fn enroll_body(lab: &Lab, node: &str, world: u128, generation: u128) -> Value {
    let auth = bearer(OPERATOR);
    let (status, body) = send(
        lab.address,
        "POST",
        "/v1/nodes/enroll",
        &[("Authorization", &auth)],
        &json!({
            "node": node,
            "world": format!("{world:032x}"),
            "session": format!("{generation:032x}"),
        })
        .to_string(),
    );
    assert_eq!(status, 200, "{body}");
    body
}

fn operator_get(lab: &Lab, path: &str) -> Value {
    let auth = bearer(OPERATOR);
    let (status, body) = send(lab.address, "GET", path, &[("Authorization", &auth)], "");
    assert_eq!(status, 200, "{body}");
    body
}

fn resolve(lab: &Lab, hold: i64, action: &str, revision: &str) -> (u16, Value) {
    let auth = bearer(OPERATOR);
    send(
        lab.address,
        "POST",
        &format!("/v1/holds/{hold}/resolve"),
        &[("Authorization", &auth)],
        &json!({"action": action, "expectedRevision": revision, "note": "test"}).to_string(),
    )
}

/// Drive the attempt to ActivationStarted (revision 6) with beta's session 0x12.
fn to_activation_started(lab: &Lab) -> (String, String) {
    let alpha = enroll(lab, "alpha", 6, 0x10);
    let beta = enroll(lab, "beta", 8, 0x12);
    for (request, revision, token, body) in [
        (1, 0, OPERATOR.to_string(), register()),
        (2, 1, alpha.clone(), propose()),
        (3, 2, alpha.clone(), fence()),
        (4, 3, beta.clone(), stage()),
        (5, 4, OPERATOR.to_string(), grant()),
        (6, 5, beta.clone(), activate()),
    ] {
        let (status, body) = command(lab, Some(&token), &[], request, revision, body);
        ok(status, &body, &(revision + 1).to_string());
    }
    (alpha, beta)
}

/// L1-14 run 1, kill 2: the destination spawned and was killed before its
/// save; the operator revoked that boot and the node re-enrolled. The
/// Controller opens a hold the owner can see, the retry waits for the new
/// session, the re-enrollment re-grants by itself, and the new session then
/// lands the grid exactly once while the source stays fenced throughout.
#[test]
fn a_revoked_destination_is_held_and_its_restart_takes_over_before_the_save() {
    let lab = start("regrant");
    let (alpha, _beta) = to_activation_started(&lab);
    let authority = format!("/v1/authority/{:032x}", grid().logical_id.0);

    // Beta's boot dies before its save; the operator revokes it.
    let revoked = revoke(&lab, "beta", 0x12);
    assert_eq!(revoked["held"].as_array().unwrap().len(), 1, "{revoked}");
    assert_eq!(revoked["regranted"], json!([]), "{revoked}");
    let hold = revoked["held"][0].as_i64().unwrap();

    // What the owner sees: one open hold on the destination side.
    let open = operator_get(&lab, "/v1/holds?status=open");
    let holds = open["holds"].as_array().unwrap();
    assert_eq!(holds.len(), 1, "{open}");
    assert_eq!(holds[0]["reason"], "destination-session-revoked");
    assert_eq!(holds[0]["side"], "destination");
    assert_eq!(holds[0]["reportedNode"], "beta");
    assert_eq!(holds[0]["phase"], "ActivationStarted");
    assert_eq!(holds[0]["revision"], "6");

    // Retry before beta has restarted: there is no session to hand it to,
    // and nothing changes.
    let before = store_rows(&lab.database);
    let (status, body) = resolve(&lab, hold, "retry", "6");
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["error"], "no-successor-session", "{body}");
    // Abandon is refused after the grant: the source keeps its fence.
    let (status, body) = resolve(&lab, hold, "abandon", "6");
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["error"], "abandon-after-grant", "{body}");
    assert_eq!(
        store_rows(&lab.database),
        before,
        "a refused resolution changed the store"
    );

    // Beta restarts and re-enrolls: the Controller re-grants by itself.
    let enrolled = enroll_body(&lab, "beta", 8, 0x13);
    assert_eq!(enrolled["regranted"], json!([hold]), "{enrolled}");
    let rebooted = enrolled["credential"].as_str().unwrap().to_string();
    let detail = operator_get(&lab, &format!("/v1/holds/{hold}"));
    assert_eq!(detail["hold"]["status"], "resolved", "{detail}");
    assert_eq!(detail["hold"]["action"], "retry", "{detail}");
    let audit = detail["audit"].as_array().unwrap();
    assert_eq!(audit.len(), 2, "{detail}");
    assert_eq!(audit[0]["actor"], "controller");
    assert_eq!(audit[1]["actor"], "controller");
    assert_eq!(audit[1]["event"], "resolved");
    // The source's original is still fenced: nothing moved yet.
    assert_eq!(operator_get(&lab, &authority)["phase"], "ActivationStarted");

    // The new session reads the grant, told it acts for the proposal's session.
    let rebooted_auth = bearer(&rebooted);
    let (status, body) = send(
        lab.address,
        "GET",
        &format!("{authority}/activation"),
        &[("Authorization", &rebooted_auth)],
        "",
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["state"], "granted", "{body}");
    assert_eq!(
        body["destinationSession"],
        format!("{:032x}", 0x12),
        "{body}"
    );
    assert_eq!(body["successorSession"], format!("{:032x}", 0x13), "{body}");
    let (status, body) = send(
        lab.address,
        "GET",
        &format!("{authority}/offer"),
        &[("Authorization", &rebooted_auth)],
        "",
    );
    assert_ne!(status, 403, "{body}");
    // A bystander still cannot.
    let gamma = enroll(&lab, "gamma", 9, 0x14);
    let gamma_auth = bearer(&gamma);
    let (status, _) = send(
        lab.address,
        "GET",
        &format!("{authority}/activation"),
        &[("Authorization", &gamma_auth)],
        "",
    );
    assert_eq!(status, 403);

    // It re-activates (a no-op at ActivationStarted) and saves once.
    let (status, body) = command(&lab, Some(&rebooted), &[], 10, 6, activate());
    ok(status, &body, "6");
    assert_eq!(body["newActivation"], false, "{body}");
    let (status, body) = command(&lab, Some(&rebooted), &[], 11, 6, acknowledge());
    ok(status, &body, "7");
    assert_eq!(operator_get(&lab, &authority)["phase"], "DestinationSaved");
    // After the save no session of beta may activate again.
    let (status, body) = command(&lab, Some(&rebooted), &[], 12, 7, activate());
    assert_eq!(status, 409, "{body}");
    let (status, body) = command(&lab, Some(&alpha), &[], 13, 7, retire());
    ok(status, &body, "8");
    let row = operator_get(&lab, &authority);
    assert_eq!(row["phase"], "SourceRetired");
    assert_eq!(row["owner_node"], "beta");
    assert_eq!(row["owner_epoch"], "4");
    // Revoking the session that finished opens nothing.
    let revoked = revoke(&lab, "beta", 0x13);
    assert_eq!(revoked["held"], json!([]), "{revoked}");
}

/// L1-20 (L9-12 low 5): a destination node that comes back on another world
/// is no successor. The hold stays open (no auto re-grant, and the operator's
/// retry answers no-successor-session) until the node is back on the
/// proposal's world.
#[test]
fn a_destination_back_on_another_world_keeps_the_hold_open() {
    let lab = start("regrant-world");
    let (_alpha, _beta) = to_activation_started(&lab);
    let revoked = revoke(&lab, "beta", 0x12);
    let hold = revoked["held"][0].as_i64().unwrap();

    // Beta comes back on world 9 instead of 8.
    let other = enroll_body(&lab, "beta", 9, 0x13);
    assert_eq!(other["regranted"], json!([]), "{other}");
    let open = operator_get(&lab, "/v1/holds?status=open");
    assert_eq!(open["holds"].as_array().unwrap().len(), 1, "{open}");
    let (status, body) = resolve(&lab, hold, "retry", "6");
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["error"], "no-successor-session", "{body}");

    // Back on world 8: a real successor, re-granted at once.
    let back = enroll_body(&lab, "beta", 8, 0x14);
    assert_eq!(back["regranted"], json!([hold]), "{back}");
    let detail = operator_get(&lab, &format!("/v1/holds/{hold}"));
    assert_eq!(detail["hold"]["status"], "resolved", "{detail}");
    assert_eq!(detail["hold"]["action"], "retry", "{detail}");
}

/// L1-20: the node's newest session decides. A same-world session that the
/// node has since left for another world (without a revoke) is no successor.
#[test]
fn only_the_nodes_newest_session_can_take_over() {
    let lab = start("regrant-newest");
    let (_alpha, _beta) = to_activation_started(&lab);
    let _same = enroll(&lab, "beta", 8, 0x13);
    let _moved = enroll(&lab, "beta", 9, 0x14);
    let revoked = revoke(&lab, "beta", 0x12);
    assert_eq!(revoked["held"].as_array().unwrap().len(), 1, "{revoked}");
    assert_eq!(revoked["regranted"], json!([]), "{revoked}");
    let hold = revoked["held"][0].as_i64().unwrap();
    let (status, body) = resolve(&lab, hold, "retry", "6");
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["error"], "no-successor-session", "{body}");
}

/// L1-14 run 2, kill 2: the destination died after the offer, before the
/// grant. Nothing can have spawned, so the revocation abandons the attempt by
/// itself: the source owns the grid again at the same epoch, the staged bytes
/// are gone, and the owner sees one hold, resolved `abandon` by the Controller.
#[test]
fn a_destination_revoked_before_the_grant_is_abandoned_back_to_the_source() {
    let lab = start("revoked-ungranted");
    let alpha = enroll(&lab, "alpha", 6, 0x10);
    let beta = enroll(&lab, "beta", 8, 0x12);
    for (request, revision, token, body) in [
        (1, 0, OPERATOR.to_string(), register()),
        (2, 1, alpha.clone(), propose()),
        (3, 2, alpha.clone(), fence()),
        (4, 3, beta.clone(), stage()),
    ] {
        let (status, body) = command(&lab, Some(&token), &[], request, revision, body);
        ok(status, &body, &(revision + 1).to_string());
    }
    let authority = format!("/v1/authority/{:032x}", grid().logical_id.0);
    let epoch = operator_get(&lab, &authority)["owner_epoch"].clone();

    let revoked = revoke(&lab, "beta", 0x12);
    assert_eq!(revoked["held"], json!([]), "{revoked}");
    let abandoned = revoked["abandoned"].as_array().unwrap();
    assert_eq!(abandoned.len(), 1, "{revoked}");
    let hold = abandoned[0].as_i64().unwrap();

    let row = operator_get(&lab, &authority);
    assert_eq!(row["phase"], "SourceOwns", "{row}");
    assert_eq!(row["owner_node"], "alpha", "{row}");
    assert_eq!(row["owner_epoch"], epoch, "{row}");
    assert_eq!(row["revision"], "5", "{row}");
    assert_eq!(
        operator_get(&lab, "/v1/holds?status=open")["holds"],
        json!([])
    );
    let detail = operator_get(&lab, &format!("/v1/holds/{hold}"));
    assert_eq!(detail["hold"]["reason"], "destination-session-revoked");
    assert_eq!(detail["hold"]["status"], "resolved", "{detail}");
    assert_eq!(detail["hold"]["action"], "abandon", "{detail}");
    let audit = detail["audit"].as_array().unwrap();
    assert_eq!(audit.len(), 2, "{detail}");
    assert!(audit.iter().all(|entry| entry["actor"] == "controller"));
    // The grant can no longer happen, and the staged bytes were released.
    let (status, body) = command(&lab, Some(OPERATOR), &[], 5, 5, grant());
    assert_ne!(status, 200, "{body}");
    // Re-enrolling beta re-grants nothing.
    let enrolled = enroll_body(&lab, "beta", 8, 0x13);
    assert_eq!(enrolled["regranted"], json!([]), "{enrolled}");
    // The source's revocation is not the destination's: revoking alpha now
    // touches no row.
    let revoked = revoke(&lab, "alpha", 0x10);
    assert_eq!(revoked["abandoned"], json!([]), "{revoked}");
}

/// L1-19: no re-grant once the destination saved, a node that re-enrolled
/// before the old boot was revoked takes over at the revocation, a later
/// session never acts without a retry, and a second crash holds again.
#[test]
fn a_regrant_needs_the_retry_and_follows_every_restart_until_the_save() {
    let lab = start("regrant-order");
    let (_alpha, _beta) = to_activation_started(&lab);
    let authority = format!("/v1/authority/{:032x}", grid().logical_id.0);

    // A later session of beta without any retry is still a stale session.
    let early = enroll(&lab, "beta", 8, 0x13);
    let (status, body) = command(&lab, Some(&early), &[], 10, 6, activate());
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["error"], "stale-session", "{body}");
    let early_auth = bearer(&early);
    let (status, _) = send(
        lab.address,
        "GET",
        &format!("{authority}/activation"),
        &[("Authorization", &early_auth)],
        "",
    );
    assert_eq!(status, 403);

    // Re-enrolled first, revoked after: the revocation holds and re-grants at once.
    let revoked = revoke(&lab, "beta", 0x12);
    assert_eq!(revoked["held"].as_array().unwrap().len(), 1, "{revoked}");
    assert_eq!(revoked["regranted"], revoked["held"], "{revoked}");
    let (status, body) = command(&lab, Some(&early), &[], 11, 6, activate());
    ok(status, &body, "6");

    // That boot dies too, before saving: a new hold, and the next boot takes over.
    let revoked = revoke(&lab, "beta", 0x13);
    assert_eq!(revoked["held"].as_array().unwrap().len(), 1, "{revoked}");
    assert_eq!(revoked["regranted"], json!([]), "{revoked}");
    let open = operator_get(&lab, "/v1/holds?status=open");
    assert_eq!(open["holds"].as_array().unwrap().len(), 1, "{open}");
    let hold = open["holds"][0]["id"].as_i64().unwrap();
    // The operator's retry works once the node has a later session.
    let late = enroll_body(&lab, "beta", 8, 0x15);
    assert_eq!(late["regranted"], json!([hold]), "{late}");
    let late = late["credential"].as_str().unwrap().to_string();
    let (status, body) = command(&lab, Some(&late), &[], 12, 6, acknowledge());
    ok(status, &body, "7");

    // Saved: revoking that boot opens nothing, and no later session acts.
    let revoked = revoke(&lab, "beta", 0x15);
    assert_eq!(revoked["held"], json!([]), "{revoked}");
    let after = enroll_body(&lab, "beta", 8, 0x16);
    assert_eq!(after["regranted"], json!([]), "{after}");
}

/// L1-19: the operator's own retry, when the Controller's re-grant was not
/// automatic (the hold was opened, then the operator acts after re-enroll).
#[test]
fn the_operator_retry_regrants_a_revoked_destination() {
    let lab = start("regrant-operator");
    to_activation_started(&lab);
    let revoked = revoke(&lab, "beta", 0x12);
    let hold = revoked["held"][0].as_i64().unwrap();
    // Re-enroll a different node only: beta still has no later session.
    enroll(&lab, "gamma", 9, 0x14);
    let (status, body) = resolve(&lab, hold, "retry", "6");
    assert_eq!(status, 409, "{body}");
    // Beta's re-enrollment already re-grants; a retry afterwards finds it resolved.
    enroll(&lab, "beta", 8, 0x13);
    let (status, body) = resolve(&lab, hold, "retry", "6");
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["error"], "hold-already-resolved", "{body}");
}

#[test]
fn enrollments_survive_a_controller_restart_and_keep_their_history() {
    let mut lab = start("enrollments");
    let first = enroll(&lab, "alpha", 6, 0x10);
    let second = enroll(&lab, "alpha", 6, 0x11);
    let beta = enroll(&lab, "beta", 8, 0x12);

    // A session can be enrolled only once, so a superseded session can never
    // become current again.
    let operator = bearer(OPERATOR);
    let (status, body) = send(
        lab.address,
        "POST",
        "/v1/nodes/enroll",
        &[("Authorization", &operator)],
        &json!({
            "node": "alpha",
            "world": format!("{:032x}", 6),
            "session": format!("{:032x}", 0x10),
        })
        .to_string(),
    );
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["error"], "session-already-enrolled");

    lab.restart();

    let reservations = |token: &str| {
        let auth = bearer(token);
        send(
            lab.address,
            "GET",
            "/v1/reservations/alpha",
            &[("Authorization", &auth)],
            "",
        )
        .0
    };
    // The current binding still authenticates after a restart (404: no
    // reservations stored, but authenticated); the superseded one does not.
    assert_eq!(reservations(&second), 404);
    assert_eq!(reservations(&first), 401);
    assert_eq!(reservations(&beta), 403);
    drop(lab.child);

    // Only hashes are stored, and the whole history is kept in order.
    let bytes = std::fs::read(&lab.database).unwrap();
    for token in [&first, &second, &beta] {
        assert!(
            !bytes
                .windows(token.len())
                .any(|window| window == token.as_bytes()),
            "a plaintext credential reached the database file"
        );
    }
    let store = heimdall_controller::AuthorityStore::open(&lab.database, ClusterId(id(1))).unwrap();
    let history = store
        .enrollment_history(&NodeId::new("alpha").unwrap())
        .unwrap();
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].session, session("alpha", 6, 0x10));
    assert_eq!(history[1].session, session("alpha", 6, 0x11));
    assert!(history[0].sequence < history[1].sequence);
    let digest: [u8; 32] = Sha256::digest(second.as_bytes()).into();
    assert_eq!(history[1].credential_sha256, digest);
    let current = store.current_enrollments().unwrap();
    assert_eq!(current.len(), 2);
}

#[test]
fn a_rebooted_source_retires_from_its_later_enrolled_session() {
    let lab = start("succession");
    let alpha = enroll(&lab, "alpha", 6, 0x10);
    let beta = enroll(&lab, "beta", 8, 0x12);
    for (request, revision, token, body) in [
        (1, 0, OPERATOR, register()),
        (2, 1, alpha.as_str(), propose()),
        (3, 2, alpha.as_str(), fence()),
        (4, 3, beta.as_str(), stage()),
        (5, 4, OPERATOR, grant()),
        (6, 5, beta.as_str(), activate()),
        (7, 6, beta.as_str(), acknowledge()),
    ] {
        let (status, response) = command(&lab, Some(token), &[], request, revision, body);
        ok(status, &response, &(revision + 1).to_string());
    }

    // The source reboots after the destination saved.
    let rebooted = enroll(&lab, "alpha", 6, 0x11);
    let before = store_rows(&lab.database);
    let (status, body) = command(&lab, Some(&alpha), &[], 8, 7, retire());
    assert_eq!(status, 401, "{body}");
    // Another node cannot retire the source, rebooted or not.
    let (status, body) = command(&lab, Some(&beta), &[], 8, 7, retire());
    assert_eq!(status, 403, "{body}");
    assert_eq!(body["error"], "wrong-node");
    // A body cannot carry its own succession evidence.
    let mut claimed = retire();
    claimed["retire"]["successor"] = common::session(&session("alpha", 6, 0x11));
    let (status, body) = command(&lab, Some(&rebooted), &[], 8, 7, claimed);
    assert_eq!(status, 400, "{body}");
    assert_eq!(body["error"], "invalid-command");
    assert_eq!(store_rows(&lab.database), before);

    // The later-enrolled session of the same node and world retires.
    let (status, body) = command(&lab, Some(&rebooted), &[], 8, 7, retire());
    ok(status, &body, "8");
}

/// The acceptance case over HTTP. The destination's acknowledge commits but
/// the reply is lost; the destination restarts and the host enrolls a new
/// session. The new session re-sends the identical request and gets the
/// recorded decision back, with no second transition. A destination that
/// restarted before its acknowledge arrived lands it from the new session.
#[test]
fn a_restarted_destination_re_sends_its_acknowledge_from_its_new_session() {
    let lab = start("ack-successor");
    let alpha = enroll(&lab, "alpha", 6, 0x10);
    let beta = enroll(&lab, "beta", 8, 0x12);
    for (request, revision, token, body) in [
        (1, 0, OPERATOR, register()),
        (2, 1, alpha.as_str(), propose()),
        (3, 2, alpha.as_str(), fence()),
        (4, 3, beta.as_str(), stage()),
        (5, 4, OPERATOR, grant()),
        (6, 5, beta.as_str(), activate()),
        (7, 6, beta.as_str(), acknowledge()),
    ] {
        let (status, response) = command(&lab, Some(token), &[], request, revision, body);
        ok(status, &response, &(revision + 1).to_string());
    }
    let restarted = enroll(&lab, "beta", 8, 0x15);
    let committed = store_rows(&lab.database);
    // The old credential is gone with the old session.
    let (status, body) = command(&lab, Some(&beta), &[], 7, 6, acknowledge());
    assert_eq!(status, 401, "{body}");
    // The source cannot acknowledge for the destination.
    let (status, body) = command(&lab, Some(&alpha), &[], 7, 6, acknowledge());
    assert_eq!(status, 403, "{body}");
    assert_eq!(body["error"], "wrong-node");
    // The new session re-sends the identical request: a replay.
    let (status, body) = command(&lab, Some(&restarted), &[], 7, 6, acknowledge());
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["replayedRequest"], true, "{body}");
    assert_eq!(body["revision"], "7", "{body}");
    assert_eq!(store_rows(&lab.database), committed);
}

#[test]
fn a_destination_restarted_before_its_acknowledge_arrived_lands_it_from_the_new_session() {
    let lab = start("ack-successor-fresh");
    let alpha = enroll(&lab, "alpha", 6, 0x10);
    let beta = enroll(&lab, "beta", 8, 0x12);
    for (request, revision, token, body) in [
        (1, 0, OPERATOR, register()),
        (2, 1, alpha.as_str(), propose()),
        (3, 2, alpha.as_str(), fence()),
        (4, 3, beta.as_str(), stage()),
        (5, 4, OPERATOR, grant()),
        (6, 5, beta.as_str(), activate()),
    ] {
        let (status, response) = command(&lab, Some(token), &[], request, revision, body);
        ok(status, &response, &(revision + 1).to_string());
    }
    let restarted = enroll(&lab, "beta", 8, 0x15);
    let (status, body) = command(&lab, Some(&restarted), &[], 7, 6, acknowledge());
    ok(status, &body, "7");
    assert_eq!(body["replayedRequest"], false, "{body}");
}

fn offer(payload: &[u8]) -> Value {
    json!({"offer": {
        "proposal": proposal_json(),
        "staged": common::staged(&StagedGrid {
            payload_digest: Sha256::digest(payload).into(),
            structural_digest: [4; 32],
        }),
        "payloadHex": hex(payload),
    }})
}

fn get(lab: &Lab, token: &str, path: &str) -> (u16, Value) {
    let auth = bearer(token);
    send(lab.address, "GET", path, &[("Authorization", &auth)], "")
}

/// Slice D: the fenced source hands the exact bytes to the Controller, and
/// only the committed destination session can read them back. The
/// destination's stage must name the offered digests. Refusals leave every
/// row unchanged.
#[test]
fn the_controller_carries_the_offered_bytes_to_the_destination_only() {
    let lab = start("offer");
    let alpha = enroll(&lab, "alpha", 6, 0x10);
    let beta = enroll(&lab, "beta", 8, 0x12);
    let gamma = enroll(&lab, "gamma", 9, 0x14);
    let offer_path = format!("/v1/authority/{:032x}/offer", grid().logical_id.0);
    for (request, revision, token, body) in [
        (1, 0, OPERATOR, register()),
        (2, 1, alpha.as_str(), propose()),
    ] {
        let (status, response) = command(&lab, Some(token), &[], request, revision, body);
        ok(status, &response, &(revision + 1).to_string());
    }
    // Before the fence: wrong phase, nothing stored.
    let before = store_rows(&lab.database);
    let (status, body) = command(&lab, Some(&alpha), &[], 3, 2, offer(PAYLOAD));
    assert_eq!(status, 409, "{body}");
    assert_eq!(store_rows(&lab.database), before);
    let (status, response) = command(&lab, Some(&alpha), &[], 4, 2, fence());
    ok(status, &response, "3");
    // Nothing offered yet.
    let (status, _) = get(&lab, &beta, &offer_path);
    assert_eq!(status, 404);

    // Only the source may offer.
    let before = store_rows(&lab.database);
    let (status, body) = command(&lab, Some(&beta), &[], 5, 3, offer(PAYLOAD));
    assert_eq!(status, 403, "{body}");
    assert_eq!(body["error"], "wrong-node");
    // A digest that does not match the bytes is refused before the store.
    let mut forged = offer(PAYLOAD);
    forged["offer"]["payloadHex"] = json!(hex(b"other bytes"));
    let (status, body) = command(&lab, Some(&alpha), &[], 6, 3, forged);
    assert!(status >= 400, "{status} {body}");
    assert_eq!(store_rows(&lab.database), before);

    let (status, response) = command(&lab, Some(&alpha), &[], 7, 3, offer(PAYLOAD));
    ok(status, &response, "4");
    // A second, different offer conflicts; the same one replays.
    let before = store_rows(&lab.database);
    let (status, body) = command(&lab, Some(&alpha), &[], 8, 4, offer(b"different payload"));
    assert_eq!(status, 409, "{body}");
    assert_eq!(store_rows(&lab.database), before);
    let (status, body) = command(&lab, Some(&alpha), &[], 7, 3, offer(PAYLOAD));
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["replayedRequest"], true);

    // The destination reads the exact bytes and the committed proposal.
    let (status, body) = get(&lab, &beta, &offer_path);
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["schema"], "heimdall.transfer-offer.v1");
    assert_eq!(body["payloadHex"], hex(PAYLOAD));
    assert_eq!(body["payloadSha256"], hex(&staged().payload_digest));
    assert_eq!(body["phase"], "SourceFenced");
    assert_eq!(body["proposal"], proposal_json(), "{body}");
    // The source and an unrelated node cannot.
    let (status, _) = get(&lab, &alpha, &offer_path);
    assert_eq!(status, 403);
    let (status, _) = get(&lab, &gamma, &offer_path);
    assert_eq!(status, 403);

    // Staging different bytes than were offered conflicts.
    let before = store_rows(&lab.database);
    let mut other = stage();
    other["stage"]["staged"] = common::staged(&StagedGrid {
        payload_digest: Sha256::digest(b"different payload").into(),
        structural_digest: [4; 32],
    });
    other["stage"]["payloadHex"] = json!(hex(b"different payload"));
    let (status, body) = command(&lab, Some(&beta), &[], 9, 4, other);
    assert_eq!(status, 409, "{body}");
    assert_eq!(store_rows(&lab.database), before);
    // Staging the offered bytes proceeds as before.
    let (status, response) = command(&lab, Some(&beta), &[], 10, 4, stage());
    ok(status, &response, "5");
    let (status, response) = command(&lab, Some(OPERATOR), &[], 11, 5, grant());
    ok(status, &response, "6");
}

/// Slice D: a source restarted mid-transfer (new session) still reads the
/// authority row after the grant moved ownership away, so it can remove and
/// retire. An unrelated node still cannot; the activation grant and the offer
/// stay bound to the exact destination session.
#[test]
fn a_restarted_source_still_reads_the_authority_row_but_not_the_grant() {
    let lab = start("source-restart-read");
    let alpha = enroll(&lab, "alpha", 6, 0x10);
    let beta = enroll(&lab, "beta", 8, 0x12);
    let gamma = enroll(&lab, "gamma", 9, 0x14);
    for (request, revision, token, body) in [
        (1, 0, OPERATOR, register()),
        (2, 1, alpha.as_str(), propose()),
        (3, 2, alpha.as_str(), fence()),
        (4, 3, beta.as_str(), stage()),
        (5, 4, OPERATOR, grant()),
    ] {
        let (status, response) = command(&lab, Some(token), &[], request, revision, body);
        ok(status, &response, &(revision + 1).to_string());
    }
    let restarted = enroll(&lab, "alpha", 6, 0x11);
    let authority = format!("/v1/authority/{:032x}", grid().logical_id.0);
    let (status, body) = get(&lab, &restarted, &authority);
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["phase"], "DestinationGranted");
    assert_eq!(body["owner_node"], "beta");
    let (status, _) = get(&lab, &gamma, &authority);
    assert_eq!(status, 403);
    let activation = format!("/v1/authority/{:032x}/activation", grid().logical_id.0);
    let (status, _) = get(&lab, &restarted, &activation);
    assert_eq!(status, 403);
    let restarted_beta = enroll(&lab, "beta", 8, 0x13);
    let (status, _) = get(&lab, &restarted_beta, &activation);
    assert_eq!(status, 403);
    let offer = format!("/v1/authority/{:032x}/offer", grid().logical_id.0);
    let (status, _) = get(&lab, &restarted_beta, &offer);
    assert_eq!(status, 403);
}

fn post(lab: &Lab, token: Option<&str>, path: &str, body: &Value) -> (u16, Value) {
    let auth = token.map(bearer);
    let mut headers: Vec<(&str, &str)> = Vec::new();
    if let Some(auth) = &auth {
        headers.push(("Authorization", auth));
    }
    send(lab.address, "POST", path, &headers, &body.to_string())
}

/// Slice E item 2 (L4-02 request 1): the host revokes a boot's credential at
/// boot end. The revoked credential gets 401 at once and after a Controller
/// restart, the store keeps the row, and the node can enroll a new boot.
#[test]
fn a_revoked_boot_credential_is_refused_and_stays_refused_after_a_restart() {
    let mut lab = start("revoke");
    let alpha = enroll(&lab, "alpha", 6, 0x10);
    let (status, body) = command(&lab, Some(OPERATOR), &[], 1, 0, register());
    ok(status, &body, "1");
    let authority = format!("/v1/authority/{:032x}", grid().logical_id.0);
    assert_eq!(get(&lab, &alpha, &authority).0, 200);

    let revoke = "/v1/nodes/alpha/revoke";
    let session = json!({"session": format!("{:032x}", 0x10)});
    // Only the operator; malformed and unknown sessions are refused unchanged.
    let before = store_rows(&lab.database);
    let (status, body) = post(&lab, Some(&alpha), revoke, &session);
    assert_eq!(
        (status, body["error"].as_str()),
        (403, Some("operator-required")),
        "{body}"
    );
    let (status, _) = post(&lab, None, revoke, &session);
    assert_eq!(status, 401);
    let (status, body) = post(&lab, Some(OPERATOR), revoke, &json!({"session": "xyz"}));
    assert_eq!(
        (status, body["error"].as_str()),
        (400, Some("invalid-revocation")),
        "{body}"
    );
    let extra = json!({"session": session["session"], "extra": 1});
    let (status, body) = post(&lab, Some(OPERATOR), revoke, &extra);
    assert_eq!(status, 400, "{body}");
    let unknown = json!({"session": format!("{:032x}", 0x99)});
    let (status, body) = post(&lab, Some(OPERATOR), revoke, &unknown);
    assert_eq!(
        (status, body["error"].as_str()),
        (404, Some("session-not-enrolled")),
        "{body}"
    );
    let (status, body) = post(&lab, Some(OPERATOR), "/v1/nodes/beta/revoke", &session);
    assert_eq!(status, 404, "{body}");
    assert_eq!(store_rows(&lab.database), before);

    let (status, body) = post(&lab, Some(OPERATOR), revoke, &session);
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["schema"], "heimdall.revocation.v1");
    assert_eq!(body["already"], false);
    assert_eq!(get(&lab, &alpha, &authority).0, 401);
    // Idempotent: the first row is returned.
    let (status, again) = post(&lab, Some(OPERATOR), revoke, &session);
    assert_eq!(status, 200);
    assert_eq!(again["already"], true);
    assert_eq!(again["sequence"], body["sequence"]);

    // Durable: still refused after a restart.
    lab.restart();
    assert_eq!(get(&lab, &alpha, &authority).0, 401);
    // A new boot enrolls and works; the revoked session cannot come back.
    let next = enroll(&lab, "alpha", 6, 0x11);
    assert_eq!(get(&lab, &next, &authority).0, 200);
    let reuse = json!({
        "node": "alpha",
        "world": format!("{:032x}", 6),
        "session": format!("{:032x}", 0x10),
    });
    let (status, _) = post(&lab, Some(OPERATOR), "/v1/nodes/enroll", &reuse);
    assert_eq!(status, 409);
    // Revoking the older, superseded session again leaves the current one working.
    let (status, _) = post(&lab, Some(OPERATOR), revoke, &session);
    assert_eq!(status, 200);
    assert_eq!(get(&lab, &next, &authority).0, 200);
}

fn hold_body(side: &str, reason: &str) -> Value {
    json!({
        "schema": "heimdall.transfer-hold.v1",
        "proposal": proposal_json(),
        "side": side,
        "reason": reason,
        "detail": "lab",
    })
}

fn resolution(action: &str, revision: &str) -> Value {
    json!({"action": action, "expectedRevision": revision, "note": "op"})
}

/// Slice E item 7: plugins report holds; the operator lists them and resolves
/// one by release, retry or abandon. Every action is audited; every refusal
/// leaves every row unchanged.
#[test]
fn operator_hold_review_lists_resolves_and_audits_with_refusals() {
    let lab = start("holds");
    let alpha = enroll(&lab, "alpha", 6, 0x10);
    let beta = enroll(&lab, "beta", 8, 0x12);
    let gamma = enroll(&lab, "gamma", 9, 0x14);
    for (request, revision, token, body) in [
        (1, 0, OPERATOR, register()),
        (2, 1, alpha.as_str(), propose()),
        (3, 2, alpha.as_str(), fence()),
    ] {
        let (status, response) = command(&lab, Some(token), &[], request, revision, body);
        ok(status, &response, &(revision + 1).to_string());
    }
    let holds = format!("/v1/authority/{:032x}/holds", grid().logical_id.0);

    // Report refusals: wrong side's node, unknown reason, operator, bad schema.
    let before = store_rows(&lab.database);
    let (status, body) = post(
        &lab,
        Some(&beta),
        &holds,
        &hold_body("source", "group-changed"),
    );
    assert_eq!(
        (status, body["error"].as_str()),
        (403, Some("wrong-node")),
        "{body}"
    );
    let (status, body) = post(
        &lab,
        Some(&gamma),
        &holds,
        &hold_body("destination", "structure-hash"),
    );
    assert_eq!(status, 403, "{body}");
    let (status, body) = post(&lab, Some(&alpha), &holds, &hold_body("source", "made-up"));
    assert_eq!(
        (status, body["error"].as_str()),
        (400, Some("invalid-hold")),
        "{body}"
    );
    let (status, _) = post(
        &lab,
        Some(OPERATOR),
        &holds,
        &hold_body("source", "group-changed"),
    );
    assert_eq!(status, 403);
    let mut wrong = hold_body("source", "group-changed");
    wrong["schema"] = json!("other");
    assert_eq!(post(&lab, Some(&alpha), &holds, &wrong).0, 400);
    let mut stale = hold_body("source", "group-changed");
    stale["proposal"]["attempt"] = json!(format!("{:032x}", 0x7777));
    let (status, body) = post(&lab, Some(&alpha), &holds, &stale);
    assert_eq!(
        (status, body["error"].as_str()),
        (409, Some("proposal-mismatch")),
        "{body}"
    );
    assert_eq!(store_rows(&lab.database), before);

    // The source reports; a repeat returns the same open hold.
    let (status, first) = post(
        &lab,
        Some(&alpha),
        &holds,
        &hold_body("source", "group-changed"),
    );
    assert_eq!(status, 200, "{first}");
    assert_eq!(first["existing"], false);
    let id = first["hold"]["id"].as_i64().unwrap();
    let (status, repeat) = post(
        &lab,
        Some(&alpha),
        &holds,
        &hold_body("source", "group-changed"),
    );
    assert_eq!(status, 200);
    assert_eq!(repeat["existing"], true);
    assert_eq!(repeat["hold"]["id"].as_i64(), Some(id));

    // Reads: the proposal's nodes see the grid's holds; the operator lists all.
    let (status, mine) = get(&lab, &alpha, &holds);
    assert_eq!(status, 200);
    assert_eq!(mine["holds"].as_array().unwrap().len(), 1);
    assert_eq!(get(&lab, &gamma, &holds).0, 403);
    let (status, open) = get(&lab, OPERATOR, "/v1/holds?status=open");
    assert_eq!(status, 200, "{open}");
    assert_eq!(open["schema"], "heimdall.transfer-holds.v1");
    let listed = &open["holds"][0];
    assert_eq!(listed["reason"], "group-changed");
    assert_eq!(listed["side"], "source");
    assert_eq!(listed["phase"], "SourceFenced");
    assert_eq!(listed["revision"], "3");
    assert_eq!(get(&lab, &alpha, "/v1/holds").0, 403);
    assert_eq!(get(&lab, OPERATOR, "/v1/holds?status=bogus").0, 400);

    // Resolve refusals: node principal, bad action, stale revision, unknown id.
    let resolve = format!("/v1/holds/{id}/resolve");
    let before = store_rows(&lab.database);
    assert_eq!(
        post(&lab, Some(&alpha), &resolve, &resolution("retry", "3")).0,
        403
    );
    assert_eq!(
        post(&lab, Some(OPERATOR), &resolve, &resolution("delete", "3")).0,
        400
    );
    let (status, body) = post(&lab, Some(OPERATOR), &resolve, &resolution("retry", "2"));
    assert_eq!(
        (status, body["error"].as_str()),
        (409, Some("stale-revision")),
        "{body}"
    );
    let (status, body) = post(
        &lab,
        Some(OPERATOR),
        "/v1/holds/9999/resolve",
        &resolution("retry", "3"),
    );
    assert_eq!(
        (status, body["error"].as_str()),
        (404, Some("hold-not-found")),
        "{body}"
    );
    assert_eq!(store_rows(&lab.database), before);

    // Retry: no authority change, the hold is resolved and audited.
    let (status, body) = post(&lab, Some(OPERATOR), &resolve, &resolution("retry", "3"));
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["revision"], "3");
    assert_eq!(body["hold"]["status"], "resolved");
    assert_eq!(body["hold"]["action"], "retry");
    let (status, body) = post(&lab, Some(OPERATOR), &resolve, &resolution("retry", "3"));
    assert_eq!(
        (status, body["error"].as_str()),
        (409, Some("hold-already-resolved")),
        "{body}"
    );
    let (status, detail) = get(&lab, OPERATOR, &format!("/v1/holds/{id}"));
    assert_eq!(status, 200);
    let audit = detail["audit"].as_array().unwrap();
    assert_eq!(audit.len(), 2, "{detail}");
    assert_eq!(audit[0]["event"], "reported");
    assert_eq!(audit[1]["event"], "resolved");
    assert_eq!(audit[1]["action"], "retry");

    // Abandon before the grant: the attempt is dropped and the source owns it.
    let (status, second) = post(
        &lab,
        Some(&alpha),
        &holds,
        &hold_body("source", "export-failed"),
    );
    assert_eq!(status, 200);
    let second_id = second["hold"]["id"].as_i64().unwrap();
    let path = format!("/v1/holds/{second_id}/resolve");
    let (status, body) = post(&lab, Some(OPERATOR), &path, &resolution("abandon", "3"));
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["revision"], "4");
    let authority = format!("/v1/authority/{:032x}", grid().logical_id.0);
    let (_, row) = get(&lab, OPERATOR, &authority);
    assert_eq!(row["phase"], "SourceOwns", "{row}");
    assert_eq!(row["owner_node"], "alpha", "{row}");
    // The abandoned attempt's proposal no longer matches: no new hold on it.
    let (status, _) = post(
        &lab,
        Some(&alpha),
        &holds,
        &hold_body("source", "group-changed"),
    );
    assert_eq!(status, 409);
}

/// Abandon is refused after the grant (the destination may have activated);
/// release clears an activation hold.
#[test]
fn abandon_is_refused_after_the_grant_and_release_clears_an_activation_hold() {
    let lab = start("holds-grant");
    let alpha = enroll(&lab, "alpha", 6, 0x10);
    let beta = enroll(&lab, "beta", 8, 0x12);
    let hold = json!({"hold": {"proposal": proposal_json(), "reason": "save-uncertain"}});
    for (request, revision, token, body) in [
        (1, 0, OPERATOR, register()),
        (2, 1, alpha.as_str(), propose()),
        (3, 2, alpha.as_str(), fence()),
        (4, 3, beta.as_str(), stage()),
        (5, 4, OPERATOR, grant()),
        (6, 5, beta.as_str(), activate()),
        (7, 6, beta.as_str(), hold),
    ] {
        let (status, response) = command(&lab, Some(token), &[], request, revision, body);
        ok(status, &response, &(revision + 1).to_string());
    }
    let holds = format!("/v1/authority/{:032x}/holds", grid().logical_id.0);
    let (status, reported) = post(
        &lab,
        Some(&beta),
        &holds,
        &hold_body("destination", "dest-save-uncertain"),
    );
    assert_eq!(status, 200, "{reported}");
    let id = reported["hold"]["id"].as_i64().unwrap();
    let resolve = format!("/v1/holds/{id}/resolve");
    let before = store_rows(&lab.database);
    let (status, body) = post(&lab, Some(OPERATOR), &resolve, &resolution("abandon", "7"));
    assert_eq!(
        (status, body["error"].as_str()),
        (409, Some("abandon-after-grant")),
        "{body}"
    );
    assert_eq!(store_rows(&lab.database), before);
    let (status, body) = post(&lab, Some(OPERATOR), &resolve, &resolution("release", "7"));
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["revision"], "8");
    let authority = format!("/v1/authority/{:032x}", grid().logical_id.0);
    let (_, row) = get(&lab, OPERATOR, &authority);
    assert_eq!(row["hold"], Value::Null, "{row}");
    assert_eq!(row["phase"], "ActivationStarted");
}

/// Slice F2 foundation: a row becomes a player only with `--player-transfer`
/// (off by default until the owner's F0 client test passes), only under its
/// Steam ID's player key, and only while it is just registered.
#[test]
fn player_kind_needs_the_flag_the_player_key_and_a_fresh_row() {
    const STEAM: &str = "76561198000000101";
    // First 128 bits of SHA-256 over "heimdall-player", a newline, then STEAM.
    const KEY: &str = "3ec40534d5d5a25a98f130637969bbe1";
    let operator = bearer(OPERATOR);
    let headers = [("Authorization", operator.as_str())];
    let kind = |lab: &Lab, id: &str, body: Value| {
        send(
            lab.address,
            "PUT",
            &format!("/v1/authority/{id}/kind"),
            &headers,
            &body.to_string(),
        )
    };
    let register_at = |lab: &Lab, id: &str| {
        send(
            lab.address,
            "POST",
            &format!("/v1/authority/{id}/commands"),
            &headers,
            &write_body(0x51, 0, register()),
        )
    };
    let player = json!({"schema": "heimdall.authority-kind.v1", "kind": "player", "steam": STEAM});

    let off = start("kind-off");
    let (status, body) = register_at(&off, KEY);
    ok(status, &body, "1");
    let (status, body) = kind(&off, KEY, player.clone());
    assert_eq!(
        (status, body["error"].as_str()),
        (403, Some("player-transfer-disabled")),
        "{body}"
    );
    let (status, body) = kind(
        &off,
        KEY,
        json!({"schema": "heimdall.authority-kind.v1", "kind": "grid"}),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["changed"], false);
    drop(off);

    let lab = start_with("kind-on", &["--player-transfer"]);
    let (status, body) = register_at(&lab, KEY);
    ok(status, &body, "1");
    let grid_id = format!("{:032x}", grid().logical_id.0);
    let (status, body) = command(&lab, Some(OPERATOR), &[], 0x52, 0, register());
    ok(status, &body, "1");
    // A player row must be named by that Steam ID's key.
    let (status, body) = kind(&lab, &grid_id, player.clone());
    assert_eq!(
        (status, body["error"].as_str()),
        (400, Some("player-key-mismatch")),
        "{body}"
    );
    let (status, body) = kind(
        &lab,
        KEY,
        json!({"schema": "heimdall.authority-kind.v1", "kind": "player", "steam": "76561198000000102"}),
    );
    assert_eq!(
        (status, body["error"].as_str()),
        (400, Some("player-key-mismatch")),
        "{body}"
    );
    let (status, body) = kind(
        &lab,
        KEY,
        json!({"schema": "heimdall.authority-kind.v1", "kind": "grid", "steam": STEAM}),
    );
    assert_eq!(
        (status, body["error"].as_str()),
        (400, Some("invalid-kind")),
        "{body}"
    );
    let (status, body) = kind(
        &lab,
        "ffffffffffffffffffffffffffffffff",
        json!({"schema": "heimdall.authority-kind.v1", "kind": "ship-with-players"}),
    );
    assert_eq!(
        (status, body["error"].as_str()),
        (404, Some("unknown-grid")),
        "{body}"
    );
    // Nodes may not set it.
    let node = enroll(&lab, "alpha", 6, 0x10);
    let node_auth = bearer(&node);
    let (status, _) = send(
        lab.address,
        "PUT",
        &format!("/v1/authority/{KEY}/kind"),
        &[("Authorization", node_auth.as_str())],
        &player.to_string(),
    );
    assert_eq!(status, 403);

    let (status, body) = kind(&lab, KEY, player.clone());
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        (body["kind"].as_str(), body["changed"].as_bool()),
        (Some("player"), Some(true))
    );
    let (_, row) = get(&lab, OPERATOR, &format!("/v1/authority/{KEY}"));
    assert_eq!(row["kind"], "player", "{row}");
    let (_, row) = get(&lab, OPERATOR, &format!("/v1/authority/{grid_id}"));
    assert_eq!(row["kind"], "grid", "{row}");
    let (status, body) = kind(&lab, KEY, player);
    assert_eq!(
        (status, body["changed"].as_bool()),
        (200, Some(false)),
        "{body}"
    );

    // F2 end to end: after a restart without the flag, a player row takes no
    // transfer command at all (refused before the store), while a grid row
    // still does. With the flag back, the same command reaches the store.
    let mut lab = lab;
    lab.flags = &[];
    lab.restart();
    let later = |lab: &Lab, id: &str| {
        send(
            lab.address,
            "POST",
            &format!("/v1/authority/{id}/commands"),
            &headers,
            &write_body(0x53, 1, register()),
        )
    };
    let (status, body) = later(&lab, KEY);
    assert_eq!(
        (status, body["error"].as_str()),
        (403, Some("player-transfer-disabled")),
        "{body}"
    );
    let (status, body) = later(&lab, &grid_id);
    assert_ne!(status, 403, "{body}");
    lab.flags = &["--player-transfer"];
    lab.restart();
    let (status, body) = later(&lab, KEY);
    assert_ne!(
        body["error"].as_str(),
        Some("player-transfer-disabled"),
        "{status} {body}"
    );
}

/// L1-16: a node registers the players who join it. Each new player gets a
/// `player` row owned by that node, a resent body changes nothing, another
/// node can't take the row, and an operator's row is never rewritten.
#[test]
fn a_node_registers_its_joining_players_once_and_never_overrides_a_row() {
    const STEAM: &str = "76561198000000101";
    const KEY: &str = "3ec40534d5d5a25a98f130637969bbe1";
    const OTHER: &str = "76561198000000102";
    let body =
        |players: &[&str]| json!({"schema": "heimdall.player-register.v1", "players": players});

    let off = start("register-off");
    let alpha = enroll(&off, "alpha", 6, 0x10);
    let (status, answer) = post(&off, Some(&alpha), "/v1/players/register", &body(&[STEAM]));
    assert_eq!(
        (status, answer["error"].as_str()),
        (403, Some("player-transfer-disabled")),
        "{answer}"
    );
    drop(off);

    let lab = start_with("register-on", &["--player-transfer"]);
    let alpha = enroll(&lab, "alpha", 6, 0x10);
    let beta = enroll(&lab, "beta", 7, 0x11);
    // Only nodes; and a well-formed list of distinct Steam IDs.
    let (status, _) = post(
        &lab,
        Some(OPERATOR),
        "/v1/players/register",
        &body(&[STEAM]),
    );
    assert_eq!(status, 403);
    for bad in [
        json!({"schema": "heimdall.player-register.v1", "players": []}),
        json!({"schema": "heimdall.player-register.v1", "players": [STEAM, STEAM]}),
        json!({"schema": "heimdall.player-register.v1", "players": ["0"]}),
        json!({"schema": "heimdall.player-register.v1", "players": ["12a"]}),
        json!({"schema": "heimdall.player-register.v9", "players": [STEAM]}),
        json!({"schema": "heimdall.player-register.v1", "players": [STEAM], "owner": "beta"}),
    ] {
        let (status, answer) = post(&lab, Some(&alpha), "/v1/players/register", &bad);
        assert_eq!(
            (status, answer["error"].as_str()),
            (400, Some("invalid-players")),
            "{bad} {answer}"
        );
    }
    let many: Vec<String> = (0..65)
        .map(|n| (76561198000001000u64 + n).to_string())
        .collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    let (status, _) = post(&lab, Some(&alpha), "/v1/players/register", &body(&many));
    assert_eq!(status, 400);

    // L9-02 #3: a node registers only players its presence report lists.
    let presence = |token: &str, steams: &[&str]| {
        let players: Vec<Value> = steams
            .iter()
            .map(|steam| json!({"steamId": steam, "name": "p", "joinedUnixMs": 1}))
            .collect();
        let (status, answer) = post(
            &lab,
            Some(token),
            "/v1/presence",
            &json!({"schema": "heimdall.presence-report.v1", "reason": "refresh", "players": players}),
        );
        assert_eq!(status, 200, "{answer}");
    };
    let (status, answer) = post(&lab, Some(&alpha), "/v1/players/register", &body(&[STEAM]));
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer["players"][0]["status"], "not-present", "{answer}");
    let (status, _) = get(&lab, OPERATOR, &format!("/v1/authority/{KEY}"));
    assert_eq!(
        status, 404,
        "nothing written for a player not reported online"
    );
    presence(&alpha, &[STEAM]);
    presence(&beta, &[OTHER, STEAM, "76561198000000103", "1"]);

    let (status, answer) = post(&lab, Some(&alpha), "/v1/players/register", &body(&[STEAM]));
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer["schema"], "heimdall.player-register.v1");
    assert_eq!(answer["players"][0]["status"], "registered", "{answer}");
    assert_eq!(answer["players"][0]["logicalGrid"], KEY);
    assert_eq!(answer["players"][0]["owner"], "alpha");
    let (_, row) = get(&lab, OPERATOR, &format!("/v1/authority/{KEY}"));
    assert_eq!(
        (
            row["kind"].as_str(),
            row["owner_node"].as_str(),
            row["revision"].as_str()
        ),
        (Some("player"), Some("alpha"), Some("1")),
        "{row}"
    );

    // The same bytes again (a lost reply, a 504): nothing written.
    let (status, answer) = post(&lab, Some(&alpha), "/v1/players/register", &body(&[STEAM]));
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer["players"][0]["status"], "existing", "{answer}");
    assert_eq!(answer["players"][0]["owner"], "alpha");
    // Another node seeing the same player is told where the row lives.
    let (status, answer) = post(
        &lab,
        Some(&beta),
        "/v1/players/register",
        &body(&[OTHER, STEAM]),
    );
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer["players"][0]["status"], "registered");
    assert_eq!(answer["players"][0]["owner"], "beta");
    assert_eq!(answer["players"][1]["status"], "existing");
    assert_eq!(answer["players"][1]["owner"], "alpha");
    let (_, row) = get(&lab, OPERATOR, &format!("/v1/authority/{KEY}"));
    assert_eq!(
        (row["owner_node"].as_str(), row["revision"].as_str()),
        (Some("alpha"), Some("1"))
    );

    // L1-17: beta is not this player's home. With no join address for alpha
    // they stay (and the operator is alerted); with one, beta sends them home.
    assert_eq!(
        answer["players"][1]["redirect"]["action"], "stay",
        "{answer}"
    );
    assert_eq!(
        answer["players"][1]["redirect"]["reason"],
        "home-address-missing"
    );
    assert!(answer["players"][0].get("redirect").is_none(), "{answer}");
    let operator_auth = bearer(OPERATOR);
    let (status, saved) = send(
        lab.address,
        "PUT",
        "/v1/lobby/settings",
        &[("Authorization", operator_auth.as_str())],
        &json!({"schema": "heimdall.lobby-settings.v1", "enabled": false, "addresses": {"alpha": "127.0.0.1:27101"}}).to_string(),
    );
    assert_eq!(status, 200, "{saved}");
    let (status, answer) = post(&lab, Some(&beta), "/v1/players/register", &body(&[STEAM]));
    assert_eq!(status, 200, "{answer}");
    assert_eq!(
        (
            answer["players"][0]["redirect"]["action"].as_str(),
            answer["players"][0]["redirect"]["address"].as_str()
        ),
        (Some("home"), Some("127.0.0.1:27101")),
        "{answer}"
    );
    // alpha itself is home: no redirect.
    let (_, answer) = post(&lab, Some(&alpha), "/v1/players/register", &body(&[STEAM]));
    assert!(answer["players"][0].get("redirect").is_none(), "{answer}");
    // Every decision is audited.
    let (_, status_body) = get(&lab, OPERATOR, "/v1/lobby");
    let audit = status_body["redirects"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(audit.len(), 2, "{status_body}");
    assert_eq!(
        (
            audit[1]["node"].as_str(),
            audit[1]["home"].as_str(),
            audit[1]["action"].as_str()
        ),
        (Some("beta"), Some("alpha"), Some("home"))
    );

    // L1-17: a node's join address comes with its enrollment (the
    // supervisor's public_host and game port); a malformed one is refused.
    let enroll_with = |node: &str, address: &str, source: &str| {
        send(
            lab.address,
            "POST",
            "/v1/nodes/enroll",
            &[("Authorization", operator_auth.as_str())],
            &json!({
                "node": node,
                "world": format!("{:032x}", 8u128),
                "session": format!("{:032x}", 0x12u128 + address.len() as u128),
                "joinAddress": address,
                "joinAddressSource": source,
            })
            .to_string(),
        )
    };
    for (address, source) in [
        ("10.0.0.5", "lan"),
        ("10.0.0.5:27107;x", "lan"),
        ("10.0.0.5:27107", "guess"),
    ] {
        let (status, refused) = enroll_with("gamma", address, source);
        assert_eq!(
            (status, refused["error"].as_str()),
            (400, Some("invalid-enrollment")),
            "{address} {source}"
        );
    }
    let (status, enrolled) = enroll_with("gamma", "10.0.0.5:27107", "lan");
    assert_eq!(status, 200, "{enrolled}");
    let gamma = enrolled["credential"].as_str().unwrap().to_string();
    const GAMMA_STEAM: &str = "76561198000000103";
    presence(&gamma, &[GAMMA_STEAM]);
    let (_, answer) = post(
        &lab,
        Some(&gamma),
        "/v1/players/register",
        &body(&[GAMMA_STEAM]),
    );
    assert_eq!(answer["players"][0]["status"], "registered", "{answer}");
    let (_, answer) = post(
        &lab,
        Some(&beta),
        "/v1/players/register",
        &body(&[GAMMA_STEAM]),
    );
    assert_eq!(
        (
            answer["players"][0]["redirect"]["action"].as_str(),
            answer["players"][0]["redirect"]["address"].as_str()
        ),
        (Some("home"), Some("10.0.0.5:27107")),
        "{answer}"
    );
    let (_, status_body) = get(&lab, OPERATOR, "/v1/lobby");
    assert_eq!(
        status_body["joinAddresses"]["gamma"]["source"], "lan",
        "{status_body}"
    );
    assert_eq!(status_body["joinAddresses"]["alpha"]["source"], "settings");
    assert!(
        status_body["warnings"][0]
            .as_str()
            .is_some_and(|text| text.contains("gamma") && text.contains("public_host")),
        "{status_body}"
    );

    // Enabling the lobby needs no typed address once the lobby node enrolled
    // with one; a node that never enrolled is still refused.
    let lobby_settings = |node: &str| {
        send(
            lab.address,
            "PUT",
            "/v1/lobby/settings",
            &[("Authorization", operator_auth.as_str())],
            &json!({"schema": "heimdall.lobby-settings.v1", "enabled": true, "lobbyNode": node, "addresses": {"alpha": "127.0.0.1:27101"}}).to_string(),
        )
    };
    let (status, refused) = lobby_settings("delta");
    assert_eq!(
        (status, refused["error"].as_str()),
        (400, Some("lobby-node-unknown-address"))
    );
    let (status, saved) = lobby_settings("gamma");
    assert_eq!(status, 200, "{saved}");
    let (_, status_body) = get(&lab, OPERATOR, "/v1/lobby");
    assert_eq!(status_body["active"], true, "{status_body}");

    // L9-02 #1: a node audits the player it disconnected after they ignored
    // the move home.
    let gone =
        json!({"schema": "heimdall.stray-disconnected.v1", "steamId": STEAM, "home": "alpha"});
    let (status, _) = post(&lab, Some(OPERATOR), "/v1/lobby/strays/disconnected", &gone);
    assert_eq!(status, 403);
    let (status, answer) = post(&lab, Some(&beta), "/v1/lobby/strays/disconnected", &gone);
    assert_eq!(status, 200, "{answer}");
    let (_, status_body) = get(&lab, OPERATOR, "/v1/lobby");
    let last = status_body["redirects"]
        .as_array()
        .and_then(|list| list.last().cloned())
        .unwrap_or_default();
    assert_eq!(
        (
            last["action"].as_str(),
            last["node"].as_str(),
            last["home"].as_str()
        ),
        (Some("disconnected"), Some("beta"), Some("alpha")),
        "{status_body}"
    );

    // Older characters on the wrong node: an operator alert, nothing deleted.
    let kept =
        json!({"schema": "heimdall.stray-kept.v1", "steamId": STEAM, "home": "alpha", "count": 2});
    let (status, _) = post(&lab, Some(OPERATOR), "/v1/lobby/strays/kept", &kept);
    assert_eq!(status, 403);
    let (status, _) = post(
        &lab,
        Some(&beta),
        "/v1/lobby/strays/kept",
        &json!({"schema": "heimdall.stray-kept.v1", "steamId": STEAM, "home": "alpha", "count": 0}),
    );
    assert_eq!(status, 400);
    let (status, answer) = post(&lab, Some(&beta), "/v1/lobby/strays/kept", &kept);
    assert_eq!(status, 200, "{answer}");
    let (_, status_body) = get(&lab, OPERATOR, "/v1/lobby");
    let alert = status_body["alerts"]
        .as_array()
        .and_then(|alerts| {
            alerts
                .iter()
                .find(|alert| alert["code"] == "stray-characters-kept")
                .cloned()
        })
        .unwrap_or_default();
    assert_eq!(alert["node"], "beta", "{status_body}");
    assert!(alert["text"].as_str().unwrap_or_default().contains(STEAM));

    // An operator's row for a player key (the admin override) is reported
    // as it is and never rewritten.
    const ADMIN_STEAM: &str = "1";
    const ADMIN_KEY: &str = "ad7d6fc86e1483918f152dea52f6323f";
    let operator = bearer(OPERATOR);
    let (status, answer) = send(
        lab.address,
        "POST",
        &format!("/v1/authority/{ADMIN_KEY}/commands"),
        &[("Authorization", operator.as_str())],
        &write_body(0x61, 0, register()),
    );
    ok(status, &answer, "1");
    let (status, answer) = post(
        &lab,
        Some(&beta),
        "/v1/players/register",
        &body(&[ADMIN_STEAM]),
    );
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer["players"][0]["status"], "existing", "{answer}");
    assert_eq!(answer["players"][0]["kind"], "grid");
    let (_, row) = get(&lab, OPERATOR, &format!("/v1/authority/{ADMIN_KEY}"));
    assert_eq!(row["kind"], "grid", "{row}");
}

/// Slice F3: a Controller with the flag, a sector plan (alpha owns x in
/// [-1000, 1000] m, beta owns [1000, 3000] m) and one operator gate.
fn start_policy_lab(label: &str) -> Lab {
    let stamp = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "heimdall-l1-{label}-{}-{stamp}",
        std::process::id()
    ));
    std::fs::create_dir(&path).unwrap();
    let scratch = Scratch(path);
    std::fs::write(scratch.0.join("operator.token"), OPERATOR).unwrap();
    let plan = scratch.0.join("sector-plan.json");
    std::fs::write(
        &plan,
        json!({
            "schemaVersion": 1,
            "units": "km",
            "host": { "nodeId": "alpha" },
            "universe": {
                "bodies": [{"id": "far", "kind": "planet", "name": "far", "position": [0.0, 50.0, 0.0], "radius": 1.0}],
                "sectors": [
                    {"id": "a", "kind": "box", "name": "a", "owner": "alpha", "position": [0.0, 0.0, 0.0], "size": [2.0, 2.0, 2.0]},
                    {"id": "b", "kind": "box", "name": "b", "owner": "beta", "position": [2.0, 0.0, 0.0], "size": [2.0, 2.0, 2.0]}
                ]
            }
        })
        .to_string(),
    )
    .unwrap();
    let gates = scratch.0.join("gates.json");
    std::fs::write(
        &gates,
        json!([{
            "id": "ring", "fromSector": "a", "toSector": "b",
            "sourceAnchor": [0.0, 0.0, 0.0], "destinationAnchor": [2000.0, 0.0, 0.0],
            "yawDegrees": 0.0, "arrivalRadius": 300.0, "allowed": ["alpha"]
        }])
        .to_string(),
    )
    .unwrap();
    let plan_text = plan.to_str().unwrap().to_string();
    let gates_text = gates.to_str().unwrap().to_string();
    let flags = [
        "--player-transfer",
        "--sector-plan",
        plan_text.as_str(),
        "--sector-revision",
        "1",
        "--gates",
        gates_text.as_str(),
    ];
    let (child, address) = launch(&scratch.0, &flags);
    Lab {
        child,
        address,
        database: scratch.0.join("authority.db"),
        scratch,
        flags: &[],
    }
}

fn attempt_text() -> String {
    format!("heimdall-attempt.v1:{CLUSTER}:alpha:1:{:032x}", 1000u128)
}

fn intent(point: [f64; 3]) -> Value {
    json!({
        "schema": "heimdall.transfer-intent.v1",
        "logicalGrid": format!("{:032x}", grid().logical_id.0),
        "attemptKey": attempt_text(),
        "trigger": "boundary",
        "point": point,
        "radius": 20.0,
    })
}

#[test]
fn auto_grant_needs_a_boundary_intent_the_destination_and_the_plan() {
    let lab = start_policy_lab("auto-grant");
    let alpha = enroll(&lab, "alpha", 6, 0x10);
    let beta = enroll(&lab, "beta", 8, 0x12);
    let auto = format!("/v1/authority/{:032x}/auto-grant", grid().logical_id.0);
    let empty = json!({});

    // Drive the row to DestinationStaged.
    let (status, body) = command(&lab, Some(OPERATOR), &[], 1, 0, register());
    ok(status, &body, "1");
    let (status, body) = command(&lab, Some(&alpha), &[], 2, 1, propose());
    ok(status, &body, "2");
    let (status, body) = command(&lab, Some(&alpha), &[], 3, 2, fence());
    ok(status, &body, "3");
    let (status, body) = command(&lab, Some(&beta), &[], 4, 3, stage());
    ok(status, &body, "4");

    // No intent: an operator move, never auto-granted. The operator may not
    // use the node route either.
    let (status, body) = post(&lab, Some(&beta), &auto, &empty);
    assert_eq!(
        (status, body["error"].as_str()),
        (403, Some("operator-move")),
        "{body}"
    );
    let (status, body) = post(&lab, Some(OPERATOR), &auto, &empty);
    assert_eq!(
        (status, body["error"].as_str()),
        (403, Some("node-credential-required")),
        "{body}"
    );

    // Only the originating node may record the intent.
    let (status, body) = post(
        &lab,
        Some(&beta),
        "/v1/transfers/intent",
        &intent([1500.0, 0.0, 0.0]),
    );
    assert_eq!(
        (status, body["error"].as_str()),
        (403, Some("intent-source-mismatch")),
        "{body}"
    );
    let mut gate_intent = intent([10.0, 0.0, 0.0]);
    gate_intent["trigger"] = json!("gate");
    gate_intent["gate"] = json!("nowhere");
    let (status, body) = post(&lab, Some(&alpha), "/v1/transfers/intent", &gate_intent);
    assert_eq!(
        (status, body["error"].as_str()),
        (403, Some("unknown-gate")),
        "{body}"
    );

    // A boundary point inside alpha's own space does not route to beta.
    let (status, body) = post(
        &lab,
        Some(&alpha),
        "/v1/transfers/intent",
        &intent([500.0, 0.0, 0.0]),
    );
    assert_eq!(
        (status, body["recorded"].as_bool()),
        (200, Some(true)),
        "{body}"
    );
    let (status, body) = post(&lab, Some(&beta), &auto, &empty);
    assert_eq!(
        (status, body["error"].as_str()),
        (403, Some("route-mismatch")),
        "{body}"
    );

    // The same session re-records the real crossing point.
    let (status, _) = post(
        &lab,
        Some(&alpha),
        "/v1/transfers/intent",
        &intent([1500.0, 0.0, 0.0]),
    );
    assert_eq!(status, 200);
    // Only the proposal's destination may ask.
    let (status, body) = post(&lab, Some(&alpha), &auto, &empty);
    assert_eq!(
        (status, body["error"].as_str()),
        (403, Some("not-destination")),
        "{body}"
    );

    // A draining destination is refused; the operator controls it.
    let (status, _) = send(
        lab.address,
        "PUT",
        "/v1/nodes/beta/draining",
        &[("Authorization", &bearer(&beta))],
        r#"{"draining":true}"#,
    );
    assert_eq!(status, 403);
    let (status, body) = send(
        lab.address,
        "PUT",
        "/v1/nodes/beta/draining",
        &[("Authorization", &bearer(OPERATOR))],
        r#"{"draining":true}"#,
    );
    assert_eq!(
        (status, body["changed"].as_bool()),
        (200, Some(true)),
        "{body}"
    );
    let (status, body) = post(&lab, Some(&beta), &auto, &empty);
    assert_eq!(
        (status, body["error"].as_str()),
        (409, Some("destination-draining")),
        "{body}"
    );
    let (status, _) = send(
        lab.address,
        "PUT",
        "/v1/nodes/beta/draining",
        &[("Authorization", &bearer(OPERATOR))],
        r#"{"draining":false}"#,
    );
    assert_eq!(status, 200);

    // Every term holds: granted by policy, once.
    let (status, body) = post(&lab, Some(&beta), &auto, &empty);
    ok(status, &body, "5");
    assert_eq!(
        (body["trigger"].as_str(), body["destination"].as_str()),
        (Some("boundary"), Some("beta")),
        "{body}"
    );
    assert_eq!(body["replayedRequest"], false);
    let (_, row) = get(
        &lab,
        OPERATOR,
        &format!("/v1/authority/{:032x}", grid().logical_id.0),
    );
    assert_eq!(row["phase"], "DestinationGranted", "{row}");
    let (status, body) = post(&lab, Some(&beta), &auto, &empty);
    ok(status, &body, "5");
    assert_eq!(body["replayedRequest"], true, "{body}");

    // The rest of the transfer is unchanged: the destination activates.
    let (status, body) = command(&lab, Some(&beta), &[], 6, 5, activate());
    ok(status, &body, "6");

    // The operator view names the gate.
    let (status, body) = get(&lab, OPERATOR, "/v1/auto-grant");
    assert_eq!(
        (status, body["gates"][0]["id"].as_str()),
        (200, Some("ring")),
        "{body}"
    );
}

#[test]
fn travel_observe_reports_one_debounced_crossing_with_the_destination_binding() {
    let lab = start_policy_lab("travel");
    let alpha = enroll(&lab, "alpha", 6, 0x10);
    let _beta = enroll(&lab, "beta", 8, 0x12);
    let observe = |points: &[[f64; 3]]| {
        let samples: Vec<Value> = points
            .iter()
            .map(|point| json!({"entity": "77", "point": point}))
            .collect();
        post(
            &lab,
            Some(&alpha),
            "/v1/travel/observe",
            &json!({"schema": "heimdall.travel-observe.v1", "margin": 25.0, "samples": samples}),
        )
    };
    // Confirmed deep inside a, then hovering on the boundary: no crossing.
    for point in [[0.0, 0.0, 0.0], [990.0, 0.0, 0.0]] {
        let (status, body) = observe(&[point]);
        assert_eq!(
            (status, body["crossings"].as_array().map(Vec::len)),
            (200, Some(0)),
            "{body}"
        );
    }
    // 1010 is only 10 m inside b, less than the 25 m margin: not yet a crossing.
    let (_, body) = observe(&[[1010.0, 0.0, 0.0]]);
    assert_eq!(
        body["crossings"].as_array().map(Vec::len),
        Some(0),
        "{body}"
    );
    // Back in a, then 500 m deep in b: exactly one crossing to beta.
    let (_, body) = observe(&[[500.0, 0.0, 0.0]]);
    assert_eq!(
        body["crossings"].as_array().map(Vec::len),
        Some(0),
        "{body}"
    );
    let (status, body) = observe(&[[1500.0, 0.0, 0.0]]);
    assert_eq!(status, 200, "{body}");
    let crossing = &body["crossings"][0];
    assert_eq!(
        (crossing["owner"].as_str(), crossing["toSector"].as_str()),
        (Some("beta"), Some("b")),
        "{body}"
    );
    assert_eq!(
        crossing["destination"]["session"],
        format!("{:032x}", 0x12u128),
        "{body}"
    );
    assert_eq!(
        crossing["destination"]["world"],
        format!("{:032x}", 8u128),
        "{body}"
    );
    let (_, body) = observe(&[[1600.0, 0.0, 0.0]]);
    assert_eq!(
        body["crossings"].as_array().map(Vec::len),
        Some(0),
        "{body}"
    );

    // Bad input and the operator are refused.
    let (status, _) = post(
        &lab,
        Some(&alpha),
        "/v1/travel/observe",
        &json!({"schema": "nope", "samples": []}),
    );
    assert_eq!(status, 400);
    let (status, _) = post(
        &lab,
        Some(OPERATOR),
        "/v1/travel/observe",
        &json!({"schema": "heimdall.travel-observe.v1", "samples": []}),
    );
    assert_eq!(status, 403);

    // Without the flag every F3 route answers player-transfer-disabled.
    let off = start("travel-off");
    let alpha_off = enroll(&off, "alpha", 6, 0x10);
    let (status, body) = post(
        &off,
        Some(&alpha_off),
        "/v1/travel/observe",
        &json!({"schema": "heimdall.travel-observe.v1", "samples": []}),
    );
    assert_eq!(
        (status, body["error"].as_str()),
        (403, Some("player-transfer-disabled")),
        "{body}"
    );
    let (status, body) = post(
        &off,
        Some(&alpha_off),
        "/v1/transfers/intent",
        &intent([1500.0, 0.0, 0.0]),
    );
    assert_eq!(
        (status, body["error"].as_str()),
        (403, Some("player-transfer-disabled")),
        "{body}"
    );
    let (status, body) = post(
        &off,
        Some(&alpha_off),
        &format!("/v1/authority/{:032x}/auto-grant", grid().logical_id.0),
        &json!({}),
    );
    assert_eq!(
        (status, body["error"].as_str()),
        (403, Some("player-transfer-disabled")),
        "{body}"
    );
}

#[test]
fn a_gate_names_its_destination_and_is_granted_at_the_transformed_arrival() {
    let lab = start_policy_lab("gate");
    let alpha = enroll(&lab, "alpha", 6, 0x10);
    let beta = enroll(&lab, "beta", 8, 0x12);

    // The gate's destination, for the node that may use it.
    let (status, body) = get(&lab, &alpha, "/v1/gates/ring");
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        (body["owner"].as_str(), body["toSector"].as_str()),
        (Some("beta"), Some("b")),
        "{body}"
    );
    assert_eq!(
        body["destination"]["session"],
        format!("{:032x}", 0x12u128),
        "{body}"
    );
    let (status, body) = get(&lab, &beta, "/v1/gates/ring");
    assert_eq!(
        (status, body["error"].as_str()),
        (403, Some("gate-permission-denied")),
        "{body}"
    );
    let (status, body) = get(&lab, &alpha, "/v1/gates/nowhere");
    assert_eq!(
        (status, body["error"].as_str()),
        (404, Some("unknown-gate")),
        "{body}"
    );

    let (status, body) = command(&lab, Some(OPERATOR), &[], 1, 0, register());
    ok(status, &body, "1");
    let (status, body) = command(&lab, Some(&alpha), &[], 2, 1, propose());
    ok(status, &body, "2");
    let (status, body) = command(&lab, Some(&alpha), &[], 3, 2, fence());
    ok(status, &body, "3");
    let (status, body) = command(&lab, Some(&beta), &[], 4, 3, stage());
    ok(status, &body, "4");

    let mut gate_intent = intent([10.0, 0.0, 0.0]);
    gate_intent["trigger"] = json!("gate");
    gate_intent["gate"] = json!("ring");
    let (status, body) = post(&lab, Some(&alpha), "/v1/transfers/intent", &gate_intent);
    assert_eq!(
        (status, body["trigger"].as_str()),
        (200, Some("gate")),
        "{body}"
    );
    let auto = format!("/v1/authority/{:032x}/auto-grant", grid().logical_id.0);
    let (status, body) = post(&lab, Some(&beta), &auto, &json!({}));
    ok(status, &body, "5");
    assert_eq!(
        (body["trigger"].as_str(), body["gate"].as_str()),
        (Some("gate"), Some("ring")),
        "{body}"
    );
    // Source offset +10 m from the source anchor lands +10 m from the
    // destination anchor (yaw 0).
    assert_eq!(body["arrival"], json!([2010.0, 0.0, 0.0]), "{body}");
}

#[test]
fn identities_are_listed_in_steam_order_with_faction_and_last_node_for_the_operator() {
    let lab = start("identity-page");
    let alpha = enroll(&lab, "alpha", 6, 0x10);
    let put = |token: &str, steam: &str, name: &str| {
        send(
            lab.address,
            "PUT",
            &format!("/v1/identities/{steam}"),
            &[("Authorization", &bearer(token))],
            &json!({"schema": "heimdall.identity.v1", "record": {"displayName": name}}).to_string(),
        )
    };
    // 9 < 10 < 100 numerically; a text order would put "10" and "100" first.
    for (token, steam, name) in [
        (alpha.as_str(), "76561198000000100", "Hundred"),
        (OPERATOR, "9", "Nine"),
        (alpha.as_str(), "10", "Ten"),
    ] {
        let (status, body) = put(token, steam, name);
        assert_eq!(status, 200, "{body}");
    }
    let (status, body) = post(
        &lab,
        Some(OPERATOR),
        "/v1/factions",
        &json!({"requestId": format!("{:032x}", 7u128), "founder": "10", "tag": "RED", "name": "Red"}),
    );
    assert_eq!(status, 201, "{body}");

    let (status, body) = get(&lab, OPERATOR, "/v1/identities?limit=2");
    assert_eq!(status, 200, "{body}");
    let steams: Vec<&str> = body["identities"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["steam"].as_str().unwrap())
        .collect();
    assert_eq!(steams, ["9", "10"], "{body}");
    assert_eq!(body["next"], "10", "{body}");
    let ten = &body["identities"][1];
    assert_eq!(
        (
            ten["displayName"].as_str(),
            ten["factionTag"].as_str(),
            ten["factionRank"].as_str()
        ),
        (Some("Ten"), Some("RED"), Some("founder")),
        "{body}"
    );
    assert_eq!(ten["lastSeenNode"], "alpha", "{body}");
    assert_eq!(body["identities"][0]["lastSeenNode"], Value::Null, "{body}");
    assert_eq!(body["identities"][0]["factionTag"], Value::Null, "{body}");

    let (status, body) = get(&lab, OPERATOR, "/v1/identities?after=10&limit=2");
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body["identities"].as_array().map(Vec::len),
        Some(1),
        "{body}"
    );
    assert_eq!(
        body["identities"][0]["steam"], "76561198000000100",
        "{body}"
    );
    assert_eq!(body["next"], Value::Null, "{body}");

    // Operator only; bad cursor and limits are refused.
    let (status, body) = get(&lab, &alpha, "/v1/identities");
    assert_eq!(
        (status, body["error"].as_str()),
        (403, Some("operator-required")),
        "{body}"
    );
    for query in ["limit=0", "limit=501", "after=abc"] {
        let (status, _) = get(&lab, OPERATOR, &format!("/v1/identities?{query}"));
        assert_eq!(status, 400, "{query}");
    }
}

// ---------------------------------------------------------------- L1-14a

fn proposal_for(logical: u128, sequence: u64, attempt: u128) -> Proposal {
    let mut proposal = proposal();
    proposal.grid.logical_id = LogicalGridId(id(logical));
    proposal.key.transfer.sequence = NonZeroU64::new(sequence).unwrap();
    proposal.key.attempt = AttemptId(id(attempt));
    proposal
}

fn command_on(
    lab: &Lab,
    token: &str,
    logical: u128,
    request: u128,
    expected_revision: i64,
    command: Value,
) -> (u16, Value) {
    let auth = bearer(token);
    send(
        lab.address,
        "POST",
        &format!("/v1/authority/{logical:032x}/commands"),
        &[("Authorization", &auth)],
        &write_body(request, expected_revision, command),
    )
}

fn arrivals_of(lab: &Lab, token: &str, node: &str) -> (u16, Value) {
    get(lab, token, &format!("/v1/nodes/{node}/arrivals"))
}

fn listed(body: &Value) -> Vec<String> {
    body["arrivals"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .map(|row| row["logicalGrid"].as_str().unwrap_or_default().to_string())
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn a_node_lists_only_its_own_unfinished_arrivals_and_never_the_bytes() {
    let lab = start("arrivals");
    let alpha = enroll(&lab, "alpha", 6, 0x10);
    let beta = enroll(&lab, "beta", 8, 0x12);
    let first = 0x21u128;
    let second = 0x22u128;
    let owner = json!({"register": {"owner": common::owner(&Owner {
        node: NodeId::new("alpha").unwrap(),
        epoch: OwnerEpoch(3),
    })}});

    // Nothing yet: an empty list, not a 404.
    let (status, body) = arrivals_of(&lab, &beta, "beta");
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["schema"], "heimdall.arrivals.v1");
    assert_eq!(listed(&body), Vec::<String>::new());

    // Two grids from alpha to beta, in flight at once.
    let mut request = 100u128;
    for (logical, sequence, attempt) in [(first, 1u64, 1000u128), (second, 2, 1001)] {
        let proposal = common::proposal(&proposal_for(logical, sequence, attempt));
        let (status, body) = command_on(&lab, OPERATOR, logical, request, 0, owner.clone());
        assert_eq!(status, 200, "{body}");
        let (status, body) = command_on(
            &lab,
            &alpha,
            logical,
            request + 1,
            1,
            json!({"propose": {"proposal": proposal}}),
        );
        assert_eq!(status, 200, "{body}");
        request += 10;
    }
    let (status, body) = arrivals_of(&lab, &beta, "beta");
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        listed(&body),
        vec![format!("{first:032x}"), format!("{second:032x}")]
    );
    let row = &body["arrivals"][0];
    assert_eq!(row["phase"], "IntentRecorded", "{body}");
    assert_eq!(row["kind"], "grid", "{body}");
    assert_eq!(row["proposal"]["destination"]["node"], "beta", "{body}");
    assert_eq!(
        row["proposal"]["attempt"],
        format!("{:032x}", 1000u128),
        "{body}"
    );

    // The source lists nothing of its own; another node and the operator are refused.
    let (status, body) = arrivals_of(&lab, &alpha, "alpha");
    assert_eq!(status, 200, "{body}");
    assert_eq!(listed(&body), Vec::<String>::new());
    let before = store_rows(&lab.database);
    let (status, body) = arrivals_of(&lab, &alpha, "beta");
    assert_eq!(status, 403, "{body}");
    let (status, body) = arrivals_of(&lab, OPERATOR, "beta");
    assert_eq!(status, 403, "{body}");
    assert_eq!(body["error"], "node-only");
    assert_eq!(
        store_rows(&lab.database),
        before,
        "a refusal changes nothing"
    );

    // Drive the first grid to the save: it stays listed while the destination
    // has work (staged, granted, activated) and never carries the bytes.
    let proposal = proposal_for(first, 1, 1000);
    let wire = common::proposal(&proposal);
    let (status, body) = command_on(
        &lab,
        &alpha,
        first,
        200,
        2,
        json!({"fence": {"proposal": wire}}),
    );
    assert_eq!(status, 200, "{body}");
    let (status, body) = command_on(
        &lab,
        &beta,
        first,
        201,
        3,
        json!({"stage": {
            "proposal": wire,
            "staged": common::staged(&staged()),
            "payloadHex": hex(PAYLOAD),
        }}),
    );
    assert_eq!(status, 200, "{body}");
    let (status, body) = command_on(
        &lab,
        OPERATOR,
        first,
        202,
        4,
        json!({"grant": {"proposal": wire}}),
    );
    assert_eq!(status, 200, "{body}");
    let (status, body) = command_on(
        &lab,
        &beta,
        first,
        203,
        5,
        json!({"activate": {"proposal": wire}}),
    );
    assert_eq!(status, 200, "{body}");
    let (status, body) = arrivals_of(&lab, &beta, "beta");
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["arrivals"][0]["phase"], "ActivationStarted", "{body}");
    let text = body.to_string();
    assert!(
        !text.contains(&hex(PAYLOAD)),
        "no payload in the listing: {text}"
    );
    assert!(!text.contains("payloadHex"), "{text}");

    let mut receipt = save_receipt();
    receipt.attempt = proposal.key.clone();
    receipt.logical_grid = proposal.grid;
    let (status, body) = command_on(
        &lab,
        &beta,
        first,
        204,
        6,
        json!({"acknowledge": {"proposal": wire, "receipt": common::save_receipt(&receipt)}}),
    );
    assert_eq!(status, 200, "{body}");

    // Saved at the destination: no longer an arrival. The second still is.
    let (status, body) = arrivals_of(&lab, &beta, "beta");
    assert_eq!(status, 200, "{body}");
    assert_eq!(listed(&body), vec![format!("{second:032x}")]);
    assert_eq!(body["truncated"], false);
}

// ---------------------------------------------------------------- L9-01

/// L9-01: the arrivals-forbidden audit line names the asked node from the
/// URL path. A `%0A` there must not forge a second stdout line.
#[test]
fn a_forbidden_arrivals_audit_line_cannot_forge_a_log_line() {
    let stamp = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!("heimdall-l9-log-{}-{stamp}", std::process::id()));
    std::fs::create_dir(&path).unwrap();
    let scratch = Scratch(path);
    std::fs::write(scratch.0.join("operator.token"), OPERATOR).unwrap();
    let mut child = Running(
        Process::new(env!("CARGO_BIN_EXE_heimdall-controller"))
            .args(["serve", "127.0.0.1:0"])
            .arg(scratch.0.join("authority.db"))
            .arg(CLUSTER)
            .arg("--operator-token-file")
            .arg(scratch.0.join("operator.token"))
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let (lines_tx, lines) = std::sync::mpsc::channel::<String>();
    let stdout = child.0.stdout.take().unwrap();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if lines_tx.send(line).is_err() {
                break;
            }
        }
    });
    let first = lines.recv_timeout(Duration::from_secs(30)).unwrap();
    let address: SocketAddr = first.strip_prefix("listening=").unwrap().parse().unwrap();
    let lab = Lab {
        child,
        address,
        database: scratch.0.join("authority.db"),
        scratch,
        flags: &[],
    };
    let alpha = enroll(&lab, "alpha", 6, 0x10);
    let (status, _) = arrivals_of(&lab, &alpha, "beta%0Aevent=forged%20caller=operator");
    assert_eq!(status, 403);
    let audit = loop {
        let line = lines.recv_timeout(Duration::from_secs(30)).unwrap();
        if line.starts_with("event=arrivals-forbidden") {
            break line;
        }
        assert!(!line.starts_with("event=forged"), "forged line: {line}");
    };
    assert!(audit.contains("asked=beta?event=forged"), "{audit}");
    while let Ok(line) = lines.recv_timeout(Duration::from_millis(300)) {
        assert!(!line.starts_with("event=forged"), "forged line: {line}");
    }
}
