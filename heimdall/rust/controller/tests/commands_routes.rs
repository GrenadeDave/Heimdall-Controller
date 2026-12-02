//! L5 slice A: the admin-command routes on the real Controller binary.
//!
//! - Operator routes (ranks, assignments, bans, MOTD, audit) need the operator
//!   credential; node routes (authorize, outcome) need a node session.
//! - Every refusal (no credential, the wrong principal, a foreign Host, a
//!   browser Origin) leaves every command table unchanged.
//! - A ban takes effect only through its audited, allowed request and
//!   survives a Controller restart.

use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command as Process, Stdio};
use std::time::{Duration, SystemTime};

const OPERATOR: &str = "l5-operator-token-0123456789abcdef0123";
const CLUSTER: &str = "00000000000000000000000000000001";
const ADMIN: &str = "76561198000000001";
const PLAYER: &str = "76561198000000042";
/// How long a 503/504 is retried (L5-12: under heavy load the Controller's 3 s
/// store deadline can trip several times in a row).
const RETRY_BUDGET: Duration = Duration::from_secs(60);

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
    scratch: Scratch,
    store_limit_ms: Option<u64>,
}

/// L5-12: the store deadline the route tests give the Controller. Under heavy
/// load the production 3 s can pass while a write still commits; the 504 and
/// the retry then made several tests flaky (a create seen as a replay, a
/// settings write audited twice, a DELETE that found nothing). With 60 s a
/// busy machine only slows the tests down.
const TEST_STORE_LIMIT_MS: u64 = 60_000;

fn launch(scratch: &Path, store_limit_ms: Option<u64>) -> (Running, SocketAddr) {
    let mut process = Process::new(env!("CARGO_BIN_EXE_heimdall-controller"));
    if let Some(ms) = store_limit_ms {
        process.env("HEIMDALL_COMMANDS_STORE_LIMIT_MS", ms.to_string());
    }
    let mut child = Running(
        process
            .args(["serve", "127.0.0.1:0"])
            .arg(scratch.join("authority.db"))
            .arg(CLUSTER)
            .arg("--operator-token-file")
            .arg(scratch.join("operator.token"))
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
    start_with(label, Some(TEST_STORE_LIMIT_MS))
}

/// `store_limit_ms`: None keeps the Controller's production deadline (3 s).
fn start_with(label: &str, store_limit_ms: Option<u64>) -> Lab {
    let stamp = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "heimdall-l5-{label}-{}-{stamp}",
        std::process::id()
    ));
    std::fs::create_dir(&path).unwrap();
    let scratch = Scratch(path);
    std::fs::write(scratch.0.join("operator.token"), OPERATOR).unwrap();
    let (child, address) = launch(&scratch.0, store_limit_ms);
    Lab {
        child,
        address,
        scratch,
        store_limit_ms,
    }
}

impl Lab {
    fn restart(&mut self) {
        let _ = self.child.0.kill();
        let _ = self.child.0.wait();
        let (child, address) = launch(&self.scratch.0, self.store_limit_ms);
        self.child = child;
        self.address = address;
    }

    fn database(&self) -> PathBuf {
        self.scratch.0.join("authority.db")
    }

    fn call(
        &self,
        method: &str,
        path: &str,
        token: Option<&str>,
        body: Option<Value>,
    ) -> (u16, Value) {
        let auth = token.map(|token| format!("Bearer {token}"));
        let mut headers = Vec::new();
        if let Some(auth) = &auth {
            headers.push(("Authorization", auth.as_str()));
        }
        let body = body.map(|body| body.to_string()).unwrap_or_default();
        // The plugin's contract: a 503/504 (store busy or past its deadline) is
        // retried with the same bytes, so a committed write replays. Under heavy
        // disk I/O the 3 s store deadline can trip, several times in a row on
        // a busy machine (L5-12); retry the same way for up to 60 s. A DELETE
        // doesn't replay: a caller that checks what it removed uses
        // `Lab::delete` and its ambiguity flag.
        if method == "DELETE" {
            let (status, body, _) = self.delete(path, token);
            return (status, body);
        }
        let mut reply = send(self.address, method, path, &headers, &body);
        let started = std::time::Instant::now();
        while (reply.0 == 503 || reply.0 == 504) && started.elapsed() < RETRY_BUDGET {
            std::thread::sleep(Duration::from_millis(500));
            reply = send(self.address, method, path, &headers, &body);
        }
        reply
    }

    /// A DELETE, which `call` must not retry blindly. A write carries a
    /// request ID and replays, but a DELETE doesn't: when the store misses its
    /// 3 s deadline the route answers 504 while the first attempt still runs
    /// and may commit, so a retry then finds nothing ("removed": false, 404).
    /// That was the L5-12 flake under heavy load. A 503 (store busy, rolled
    /// back) is retried as usual. After a 504 the request is retried too, and
    /// the third value says the first attempt's fate is unknown; callers then
    /// check the outcome (gone, done once), not which attempt did it.
    fn delete(&self, path: &str, token: Option<&str>) -> (u16, Value, bool) {
        let auth = token.map(|token| format!("Bearer {token}"));
        let mut headers = Vec::new();
        if let Some(auth) = &auth {
            headers.push(("Authorization", auth.as_str()));
        }
        let mut ambiguous = false;
        let mut reply = send(self.address, "DELETE", path, &headers, "");
        let started = std::time::Instant::now();
        while (reply.0 == 503 || reply.0 == 504) && started.elapsed() < RETRY_BUDGET {
            ambiguous |= reply.0 == 504;
            std::thread::sleep(Duration::from_millis(500));
            reply = send(self.address, "DELETE", path, &headers, "");
        }
        (reply.0, reply.1, ambiguous)
    }

    fn enroll(&self, node: &str, session: u128) -> String {
        let (status, body) = self.call(
            "POST",
            "/v1/nodes/enroll",
            Some(OPERATOR),
            Some(json!({
                "node": node,
                "world": format!("{:032x}", 6),
                "session": format!("{session:032x}"),
            })),
        );
        assert_eq!(status, 200, "{body}");
        body["credential"].as_str().unwrap().to_string()
    }
}

fn send(
    address: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (u16, Value) {
    // Longer than TEST_STORE_LIMIT_MS, so a slow store answers instead of the socket timing out.
    let deadline = Duration::from_millis(TEST_STORE_LIMIT_MS + 30_000);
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

/// Every row of every `command_*` table.
fn command_tables(path: &Path) -> BTreeMap<String, Vec<String>> {
    let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let mut out = BTreeMap::new();
    for table in [
        "command_ranks",
        "command_rank_assignments",
        "command_bans",
        "command_settings",
        "command_audit",
    ] {
        let mut statement = connection
            .prepare(&format!("SELECT * FROM {table}"))
            .unwrap();
        let columns = statement.column_count();
        let mut rows: Vec<String> = statement
            .query_map([], |row| {
                let mut text = String::new();
                for index in 0..columns {
                    let value: rusqlite::types::Value = row.get(index)?;
                    text.push_str(&format!("{value:?}|"));
                }
                Ok(text)
            })
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        rows.sort();
        out.insert(table.to_string(), rows);
    }
    out
}

/// A `Lab::delete` that should have removed something. `key` is the reply's
/// flag ("removed", "queued"). When the first attempt timed out (504), that
/// attempt may be the one that did the work, so the retry's flag may be false;
/// the caller then checks the state itself.
fn assert_deleted(reply: &(u16, Value, bool), status: u16, key: &str) {
    let (got, body, ambiguous) = reply;
    assert_eq!(*got, status, "{body}");
    if *ambiguous {
        assert!(body[key].is_boolean(), "{body}");
    } else {
        assert_eq!(body[key], true, "{body}");
    }
}

fn authorize_body(
    request: u128,
    actor: &str,
    command: &str,
    target: Option<&str>,
    arguments: &[&str],
) -> Value {
    json!({
        "schema": "heimdall.command-authorize.v1",
        "requestId": format!("{request:032x}"),
        "actor": actor,
        "command": command,
        "target": target,
        "targetSubject": target,
        "arguments": arguments,
    })
}

/// method, path, bearer token, body, expected status, expected error code.
type Case<'a> = (
    &'a str,
    &'a str,
    Option<&'a str>,
    Option<Value>,
    u16,
    &'a str,
);

#[test]
fn every_refusal_leaves_the_command_tables_unchanged() {
    let lab = start("refusals");
    let node = lab.enroll("alpha", 0x10);
    let before = command_tables(&lab.database());
    let rank = json!({"base": "player", "grants": ["save"]});
    let ban_path = format!("/v1/commands/bans/{PLAYER}");
    let cases: Vec<Case> = vec![
        (
            "PUT",
            "/v1/commands/ranks/vip",
            None,
            Some(rank.clone()),
            401,
            "unauthenticated",
        ),
        (
            "PUT",
            "/v1/commands/ranks/vip",
            Some("wrong-token"),
            Some(rank.clone()),
            401,
            "unauthenticated",
        ),
        (
            "PUT",
            "/v1/commands/ranks/vip",
            Some(&node),
            Some(rank.clone()),
            403,
            "operator-required",
        ),
        (
            "GET",
            "/v1/commands/audit",
            Some(&node),
            None,
            403,
            "operator-required",
        ),
        (
            "GET",
            "/v1/commands/ranks",
            Some(&node),
            None,
            403,
            "operator-required",
        ),
        (
            "PUT",
            "/v1/commands/motd",
            Some(&node),
            Some(json!({"motd": "x"})),
            403,
            "operator-required",
        ),
        (
            "PUT",
            &ban_path,
            Some(&node),
            Some(json!({"reason": "x"})),
            403,
            "operator-required",
        ),
        (
            "POST",
            "/v1/commands/authorize",
            None,
            Some(authorize_body(1, ADMIN, "save", None, &[])),
            401,
            "unauthenticated",
        ),
        (
            "POST",
            "/v1/commands/authorize",
            Some(OPERATOR),
            Some(authorize_body(1, ADMIN, "save", None, &[])),
            403,
            "node-credential-required",
        ),
        (
            "POST",
            "/v1/commands/authorize",
            Some(&node),
            Some(authorize_body(1, ADMIN, "fly", None, &[])),
            400,
            "unknown-command",
        ),
        (
            "POST",
            "/v1/commands/authorize",
            Some(&node),
            Some(authorize_body(1, "admin", "save", None, &[])),
            400,
            "invalid-field",
        ),
        (
            "POST",
            "/v1/commands/authorize",
            Some(&node),
            Some(authorize_body(0, ADMIN, "save", None, &[])),
            400,
            "invalid-field",
        ),
        (
            "POST",
            "/v1/commands/authorize",
            Some(&node),
            Some(authorize_body(1, ADMIN, "ban", None, &[])),
            400,
            "invalid-field",
        ),
        // L7: an origin must be a short lowercase word.
        (
            "POST",
            "/v1/commands/authorize",
            Some(&node),
            Some(
                json!({"schema": "heimdall.command-authorize.v1", "requestId": format!("{:032x}", 1), "actor": ADMIN, "command": "save", "origin": "Panel!"}),
            ),
            400,
            "invalid-field",
        ),
        (
            "POST",
            "/v1/commands/authorize",
            Some(&node),
            Some(
                json!({"schema": "heimdall.command-authorize.v1", "requestId": format!("{:032x}", 1), "actor": ADMIN, "command": "save", "origin": ""}),
            ),
            400,
            "invalid-field",
        ),
        (
            "POST",
            "/v1/commands/authorize",
            Some(&node),
            Some(
                json!({"schema": "heimdall.command-authorize.v1", "requestId": format!("{:032x}", 1), "actor": ADMIN, "command": "save", "extra": 1}),
            ),
            400,
            "invalid-command-request",
        ),
        (
            "POST",
            "/v1/commands/outcome",
            Some(&node),
            Some(
                json!({"schema": "heimdall.command-outcome-report.v1", "requestId": format!("{:032x}", 9), "outcome": "succeeded"}),
            ),
            404,
            "unknown-request",
        ),
        (
            "PUT",
            "/v1/commands/ranks/admin",
            Some(OPERATOR),
            Some(rank.clone()),
            400,
            "builtin-rank",
        ),
        (
            "PUT",
            "/v1/commands/ranks/vip",
            Some(OPERATOR),
            Some(json!({"base": "owner"})),
            400,
            "invalid-rank-base",
        ),
        (
            "PUT",
            "/v1/commands/ranks/vip",
            Some(OPERATOR),
            Some(json!({"base": "player", "grants": ["fly"]})),
            400,
            "unknown-command",
        ),
        (
            "DELETE",
            "/v1/commands/ranks/owner",
            Some(OPERATOR),
            None,
            409,
            "builtin-rank",
        ),
        (
            "PUT",
            "/v1/commands/subjects/console/rank",
            Some(OPERATOR),
            Some(json!({"rank": "nope"})),
            404,
            "unknown-rank",
        ),
        (
            "PUT",
            "/v1/commands/subjects/0123/rank",
            Some(OPERATOR),
            Some(json!({"rank": "admin"})),
            400,
            "invalid-subject",
        ),
        (
            "PUT",
            "/v1/commands/bans/console",
            Some(OPERATOR),
            Some(json!({"reason": "x"})),
            400,
            "invalid-subject",
        ),
    ];
    for (method, path, token, body, status, code) in cases {
        let (got, reply) = lab.call(method, path, token, body);
        assert_eq!(got, status, "{method} {path}: {reply}");
        assert_eq!(reply["error"], code, "{method} {path}: {reply}");
    }
    // The Host/Origin layer covers the command routes too.
    let auth = format!("Bearer {OPERATOR}");
    let (status, _) = send(
        lab.address,
        "PUT",
        "/v1/commands/motd",
        &[("Authorization", &auth), ("Host", "evil.example:80")],
        &json!({"motd": "x"}).to_string(),
    );
    assert_eq!(status, 421);
    let (status, reply) = send(
        lab.address,
        "PUT",
        "/v1/commands/motd",
        &[("Authorization", &auth), ("Origin", "http://evil.example")],
        &json!({"motd": "x"}).to_string(),
    );
    assert_eq!(
        (status, reply["error"].as_str()),
        (403, Some("origin-not-allowed"))
    );
    assert_eq!(command_tables(&lab.database()), before);
}

#[test]
fn ranks_authorize_audit_and_persisted_bans_end_to_end() {
    let mut lab = start("flow");
    let node = lab.enroll("alpha", 0x10);

    // Operator: a custom rank for the console, an admin, a MOTD.
    let (status, rank) = lab.call(
        "PUT",
        "/v1/commands/ranks/lab-console",
        Some(OPERATOR),
        Some(json!({"base": "player", "grants": ["save"]})),
    );
    assert_eq!(status, 201, "{rank}");
    assert_eq!(
        rank["commands"],
        json!([
            "help",
            "motd",
            "players",
            "save",
            "vote",
            "backup.list",
            "backup.restore",
            "kits.list",
            "kits.claim"
        ])
    );
    for (subject, rank) in [("console", "lab-console"), (ADMIN, "admin")] {
        let (status, reply) = lab.call(
            "PUT",
            &format!("/v1/commands/subjects/{subject}/rank"),
            Some(OPERATOR),
            Some(json!({ "rank": rank })),
        );
        assert_eq!(status, 200, "{reply}");
    }
    let (status, _) = lab.call(
        "PUT",
        "/v1/commands/motd",
        Some(OPERATOR),
        Some(json!({"motd": "Welcome to Heimdall"})),
    );
    assert_eq!(status, 200);
    let (status, reply) = lab.call(
        "DELETE",
        "/v1/commands/ranks/lab-console",
        Some(OPERATOR),
        None,
    );
    assert_eq!(
        (status, reply["error"].as_str()),
        (409, Some("rank-in-use"))
    );

    // Node: rank lookup, MOTD and catalogue reads.
    let (status, looked) = lab.call("GET", "/v1/commands/rank/console", Some(&node), None);
    assert_eq!(status, 200);
    assert_eq!(looked["rank"], "lab-console");
    assert_eq!(looked["banned"], false);
    let (_, unknown) = lab.call(
        "GET",
        &format!("/v1/commands/rank/{PLAYER}"),
        Some(&node),
        None,
    );
    assert_eq!(unknown["rank"], "player");
    let (_, motd) = lab.call("GET", "/v1/commands/motd", Some(&node), None);
    assert_eq!(motd["motd"], "Welcome to Heimdall");
    let (status, catalog) = lab.call("GET", "/v1/commands/catalog", Some(&node), None);
    assert_eq!(status, 200);
    // 22 since slice D (mute, unmute); 24 since L5-09 (kits.list, kits.claim).
    assert_eq!(catalog["commands"].as_array().unwrap().len(), 24);

    // Console: save is granted, ban is refused.
    let (status, save) = lab.call(
        "POST",
        "/v1/commands/authorize",
        Some(&node),
        Some(authorize_body(1, "console", "save", None, &[])),
    );
    assert_eq!(status, 200, "{save}");
    assert_eq!(
        (save["allowed"].as_bool(), save["reason"].as_str()),
        (Some(true), Some("granted"))
    );
    let (_, denied) = lab.call(
        "POST",
        "/v1/commands/authorize",
        Some(&node),
        Some(authorize_body(
            2,
            "console",
            "ban",
            Some(PLAYER),
            &[PLAYER, "griefing"],
        )),
    );
    assert_eq!(
        (denied["allowed"].as_bool(), denied["reason"].as_str()),
        (Some(false), Some("rank-too-low"))
    );
    // A retry with the same request ID replays; a different body conflicts.
    let (_, replay) = lab.call(
        "POST",
        "/v1/commands/authorize",
        Some(&node),
        Some(authorize_body(1, "console", "save", None, &[])),
    );
    assert_eq!(replay["replayed"], true);
    assert_eq!(replay["auditSeq"], save["auditSeq"]);
    let (status, conflict) = lab.call(
        "POST",
        "/v1/commands/authorize",
        Some(&node),
        Some(authorize_body(1, "console", "help", None, &[])),
    );
    assert_eq!(
        (status, conflict["error"].as_str()),
        (409, Some("request-conflict"))
    );
    let outcome = |request: u128, result: &str, detail: &str| {
        json!({
            "schema": "heimdall.command-outcome-report.v1",
            "requestId": format!("{request:032x}"),
            "outcome": result,
            "detail": detail,
        })
    };
    let (status, saved) = lab.call(
        "POST",
        "/v1/commands/outcome",
        Some(&node),
        Some(outcome(1, "succeeded", "durable")),
    );
    assert_eq!(
        (status, saved["outcome"].as_str()),
        (200, Some("succeeded"))
    );
    let (status, refused) = lab.call(
        "POST",
        "/v1/commands/outcome",
        Some(&node),
        Some(outcome(2, "succeeded", "x")),
    );
    assert_eq!(
        (status, refused["error"].as_str()),
        (409, Some("not-allowed"))
    );

    // A second node cannot report this node's outcome.
    let other = lab.enroll("beta", 0x20);
    let (_, ban) = lab.call(
        "POST",
        "/v1/commands/authorize",
        Some(&node),
        Some(authorize_body(
            3,
            ADMIN,
            "ban",
            Some(PLAYER),
            &[PLAYER, "griefing"],
        )),
    );
    assert_eq!(ban["allowed"], true, "{ban}");
    let (_, bans) = lab.call("GET", "/v1/commands/bans", Some(&node), None);
    assert_eq!(bans["bans"], json!([]));
    let (status, wrong) = lab.call(
        "POST",
        "/v1/commands/outcome",
        Some(&other),
        Some(outcome(3, "succeeded", "kicked")),
    );
    assert_eq!((status, wrong["error"].as_str()), (403, Some("wrong-node")));
    let (status, _) = lab.call(
        "POST",
        "/v1/commands/outcome",
        Some(&node),
        Some(outcome(3, "succeeded", "kicked")),
    );
    assert_eq!(status, 200);
    // A protected target: an admin may not ban another admin.
    let (_, protected) = lab.call(
        "POST",
        "/v1/commands/authorize",
        Some(&node),
        Some(authorize_body(4, ADMIN, "ban", Some(ADMIN), &[ADMIN])),
    );
    assert_eq!(protected["reason"], "target-outranks", "{protected}");

    // The ban survives a restart, and the banned player is refused.
    lab.restart();
    let node = lab.enroll("alpha", 0x11);
    let (_, bans) = lab.call("GET", "/v1/commands/bans", Some(&node), None);
    assert_eq!(bans["bans"][0]["subject"], PLAYER);
    assert_eq!(bans["bans"][0]["reason"], "griefing");
    assert_eq!(bans["bans"][0]["bannedBy"], ADMIN);
    let (_, help) = lab.call(
        "POST",
        "/v1/commands/authorize",
        Some(&node),
        Some(authorize_body(5, PLAYER, "help", None, &[])),
    );
    assert_eq!(help["reason"], "actor-banned");

    // Operator: the audit log holds every decision with who, what, target, result.
    let (status, audit) = lab.call(
        "GET",
        "/v1/commands/audit?after=0&limit=500",
        Some(OPERATOR),
        None,
    );
    assert_eq!(status, 200);
    let entries = audit["entries"].as_array().unwrap();
    let nodes: Vec<_> = entries.iter().filter(|e| e["node"] == "alpha").collect();
    let summary: Vec<(String, String, String, String)> = nodes
        .iter()
        .map(|e| {
            (
                e["actor"].as_str().unwrap().to_string(),
                e["command"].as_str().unwrap().to_string(),
                e["decision"].as_str().unwrap().to_string(),
                e["outcome"].as_str().unwrap_or("-").to_string(),
            )
        })
        .collect();
    let expect = |actor: &str, command: &str, decision: &str, outcome: &str| {
        (
            actor.to_string(),
            command.to_string(),
            decision.to_string(),
            outcome.to_string(),
        )
    };
    assert_eq!(
        summary,
        [
            expect("console", "save", "allowed", "succeeded"),
            expect("console", "ban", "denied", "-"),
            expect(ADMIN, "ban", "allowed", "succeeded"),
            expect(ADMIN, "ban", "denied", "-"),
            expect(PLAYER, "help", "denied", "-"),
        ]
    );
    let denied_ban = nodes[1];
    assert_eq!(denied_ban["targetSubject"], PLAYER);
    assert_eq!(denied_ban["reason"], "rank-too-low");
    assert_eq!(denied_ban["actorRank"], "lab-console");
    assert!(
        entries
            .iter()
            .any(|e| e["actor"] == "operator" && e["command"] == "rank.assign")
    );
    // Paging continues after the last sequence number.
    let next = audit["next"].as_str().unwrap();
    let (_, rest) = lab.call(
        "GET",
        &format!("/v1/commands/audit?after={next}"),
        Some(OPERATOR),
        None,
    );
    assert_eq!(rest["entries"], json!([]));

    // Operator unban.
    let removed = lab.delete(&format!("/v1/commands/bans/{PLAYER}"), Some(OPERATOR));
    assert_deleted(&removed, 200, "removed");
    let (_, bans) = lab.call("GET", "/v1/commands/bans", Some(OPERATOR), None);
    assert_eq!(bans["bans"], json!([]));
}

#[test]
fn slice_b_settings_rank_changes_and_restart_requests() {
    let lab = start("slice-b");
    let node = lab.enroll("alpha", 0x10);

    // Settings: defaults, validated writes, operator only.
    let (status, settings) = lab.call("GET", "/v1/commands/settings", Some(&node), None);
    assert_eq!(status, 200);
    assert_eq!(settings["votes"]["thresholdPercent"], 60);
    assert_eq!(settings["join"]["motd"], true);
    let auto = json!({"enabled": true, "entries": [
        {"id": "notice", "command": "say", "text": "Hello from the scheduler", "everySeconds": 30},
        {"id": "save", "command": "save", "everySeconds": 60, "offsetSeconds": 15}]});
    let (status, reply) = lab.call(
        "PUT",
        "/v1/commands/settings/auto",
        Some(&node),
        Some(auto.clone()),
    );
    assert_eq!(
        (status, reply["error"].as_str()),
        (403, Some("operator-required"))
    );
    let (status, _) = lab.call(
        "PUT",
        "/v1/commands/settings/auto",
        Some(OPERATOR),
        Some(auto),
    );
    assert_eq!(status, 200);
    let (status, reply) = lab.call(
        "PUT",
        "/v1/commands/settings/auto",
        Some(OPERATOR),
        Some(json!({"entries": [{"id": "x", "command": "ban", "everySeconds": 60}]})),
    );
    assert_eq!(
        (status, reply["error"].as_str()),
        (400, Some("invalid-settings"))
    );
    let (status, reply) = lab.call(
        "PUT",
        "/v1/commands/settings/motd",
        Some(OPERATOR),
        Some(json!({})),
    );
    assert_eq!(
        (status, reply["error"].as_str()),
        (404, Some("unknown-setting"))
    );
    let (_, settings) = lab.call("GET", "/v1/commands/settings", Some(&node), None);
    assert_eq!(settings["auto"]["entries"][1]["offsetSeconds"], 15);

    // Reserved subjects cannot be assigned a rank or banned.
    for subject in ["scheduler", "vote"] {
        let (status, _) = lab.call(
            "PUT",
            &format!("/v1/commands/subjects/{subject}/rank"),
            Some(OPERATOR),
            Some(json!({"rank": "admin"})),
        );
        assert_eq!(status, 400, "{subject}");
    }

    // Promote over HTTP: decided at authorize, applied with the outcome.
    let (status, _) = lab.call(
        "PUT",
        &format!("/v1/commands/subjects/{ADMIN}/rank"),
        Some(OPERATOR),
        Some(json!({"rank": "admin"})),
    );
    assert_eq!(status, 200);
    let (_, promote) = lab.call(
        "POST",
        "/v1/commands/authorize",
        Some(&node),
        Some(authorize_body(7, ADMIN, "promote", Some(PLAYER), &[PLAYER])),
    );
    assert_eq!(
        (promote["allowed"].as_bool(), promote["newRank"].as_str()),
        (Some(true), Some("moderator"))
    );
    let (status, missing) = lab.call(
        "POST",
        "/v1/commands/authorize",
        Some(&node),
        Some(authorize_body(8, ADMIN, "promote", None, &[])),
    );
    assert_eq!(
        (status, missing["field"].as_str()),
        (400, Some("targetSubject"))
    );
    let outcome = json!({"schema": "heimdall.command-outcome-report.v1", "requestId": format!("{:032x}", 7), "outcome": "succeeded", "detail": "promoted"});
    let (status, _) = lab.call("POST", "/v1/commands/outcome", Some(&node), Some(outcome));
    assert_eq!(status, 200);
    let (_, looked) = lab.call(
        "GET",
        &format!("/v1/commands/rank/{PLAYER}"),
        Some(&node),
        None,
    );
    assert_eq!(looked["rank"], "moderator");

    // A passed vote's restart request, for the host.
    let (_, vote) = lab.call(
        "POST",
        "/v1/commands/authorize",
        Some(&node),
        Some(authorize_body(
            9,
            "vote",
            "vote.restart",
            None,
            &["yes=2", "online=2"],
        )),
    );
    assert_eq!(vote["reason"], "vote-passed");
    let (_, none) = lab.call("GET", "/v1/commands/restart-request", Some(OPERATOR), None);
    assert_eq!(none["request"], Value::Null);
    let outcome = json!({"schema": "heimdall.command-outcome-report.v1", "requestId": format!("{:032x}", 9), "outcome": "succeeded", "detail": "saved"});
    lab.call("POST", "/v1/commands/outcome", Some(&node), Some(outcome));
    let (status, pending) = lab.call("GET", "/v1/commands/restart-request", Some(OPERATOR), None);
    assert_eq!(
        (status, pending["request"]["node"].as_str()),
        (200, Some("alpha"))
    );
    let (status, _) = lab.call("GET", "/v1/commands/restart-request", Some(&node), None);
    assert_eq!(status, 403);
    // L5-12: this assert flaked under load (a 504 whose first attempt still
    // committed, then a retry that found nothing). Check the outcome instead:
    // the request is gone, and it was cleared (and audited) exactly once.
    let cleared = lab.delete("/v1/commands/restart-request", Some(OPERATOR));
    assert_deleted(&cleared, 200, "removed");
    let (_, after) = lab.call("GET", "/v1/commands/restart-request", Some(OPERATOR), None);
    assert_eq!(after["request"], Value::Null);
    let (_, audit) = lab.call(
        "GET",
        "/v1/commands/audit?after=0&limit=500",
        Some(OPERATOR),
        None,
    );
    let clears = audit["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["command"] == "restart-request.clear")
        .count();
    assert_eq!(clears, 1, "{audit}");
    let (status, again) = lab.call(
        "DELETE",
        "/v1/commands/restart-request",
        Some(OPERATOR),
        None,
    );
    assert_eq!((status, again["removed"].as_bool()), (200, Some(false)));
    // A player cannot name an internal action.
    let (_, internal) = lab.call(
        "POST",
        "/v1/commands/authorize",
        Some(&node),
        Some(authorize_body(10, ADMIN, "vote.restart", None, &[])),
    );
    assert_eq!(internal["reason"], "internal-command");
}

#[test]
fn slice_c_sdk_extension_commands_are_ranked_audited_and_node_scoped() {
    let lab = start("slice-c");
    let alpha = lab.enroll("alpha", 0x20);
    let beta = lab.enroll("beta", 0x21);
    let registration = json!({"schema": "heimdall.command-extensions.v1", "commands": [
        {"name": "ext.sample.hello", "level": "player", "usage": "!sample hello [name]", "summary": "Say hello."},
        {"name": "ext.sample.events", "level": "moderator", "usage": "!sample events", "summary": "Recent events."},
        {"name": "ext.grids.wipe", "level": "player"},
        {"name": "ext.sample.root", "level": "owner"}]});

    // Node only; bad entries are refused one by one.
    let (status, _) = lab.call(
        "POST",
        "/v1/commands/extensions",
        Some(OPERATOR),
        Some(registration.clone()),
    );
    assert_eq!(status, 403);
    let (status, reply) = lab.call(
        "POST",
        "/v1/commands/extensions",
        Some(&alpha),
        Some(registration),
    );
    assert_eq!(status, 200, "{reply}");
    assert_eq!(
        reply["accepted"],
        json!(["ext.sample.hello", "ext.sample.events"])
    );
    let refused: Vec<_> = reply["refused"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["error"].as_str().unwrap())
        .collect();
    assert_eq!(refused, ["invalid-name", "invalid-level"]);
    let (_, catalog) = lab.call("GET", "/v1/commands/catalog", Some(&beta), None);
    assert_eq!(catalog["extensions"].as_array().unwrap().len(), 2);
    assert_eq!(catalog["extensions"][0]["node"], "alpha");

    // Ranked and audited like a built-in command.
    let (status, hello) = lab.call(
        "POST",
        "/v1/commands/authorize",
        Some(&alpha),
        Some(authorize_body(
            1,
            PLAYER,
            "ext.sample.hello",
            None,
            &["Ada"],
        )),
    );
    assert_eq!(status, 200, "{hello}");
    assert_eq!(
        (hello["allowed"].as_bool(), hello["reason"].as_str()),
        (Some(true), Some("rank-level"))
    );
    let (status, _) = lab.call(
        "POST",
        "/v1/commands/outcome",
        Some(&alpha),
        Some(json!({"schema": "heimdall.command-outcome-report.v1", "requestId": format!("{:032x}", 1), "outcome": "succeeded", "detail": "replied"})),
    );
    assert_eq!(status, 200);
    let (_, events) = lab.call(
        "POST",
        "/v1/commands/authorize",
        Some(&alpha),
        Some(authorize_body(2, PLAYER, "ext.sample.events", None, &[])),
    );
    assert_eq!(events["reason"], "rank-too-low");

    // Node-scoped: beta never registered it.
    let (status, reply) = lab.call(
        "POST",
        "/v1/commands/authorize",
        Some(&beta),
        Some(authorize_body(3, PLAYER, "ext.sample.hello", None, &[])),
    );
    assert_eq!(
        (status, reply["error"].as_str()),
        (400, Some("unknown-command"))
    );
    let (status, _) = lab.call(
        "POST",
        "/v1/commands/authorize",
        Some(&alpha),
        Some(authorize_body(4, PLAYER, "ext.sample.nothing", None, &[])),
    );
    assert_eq!(status, 400);

    // A custom rank may grant an extension command by name.
    let (status, _) = lab.call(
        "PUT",
        "/v1/commands/ranks/watcher",
        Some(OPERATOR),
        Some(json!({"base": "player", "grants": ["ext.sample.events"]})),
    );
    assert_eq!(status, 201);
    let (status, _) = lab.call(
        "PUT",
        &format!("/v1/commands/subjects/{PLAYER}/rank"),
        Some(OPERATOR),
        Some(json!({"rank": "watcher"})),
    );
    assert_eq!(status, 200);
    let (_, events) = lab.call(
        "POST",
        "/v1/commands/authorize",
        Some(&alpha),
        Some(authorize_body(5, PLAYER, "ext.sample.events", None, &[])),
    );
    assert_eq!(events["reason"], "granted");

    // The operator overrides the plugin's level, or disables the command.
    let (status, _) = lab.call(
        "PUT",
        "/v1/commands/settings/extensions",
        Some(OPERATOR),
        Some(json!({"levels": {"ext.sample.hello": "admin"}, "disabled": ["ext.sample.events"]})),
    );
    assert_eq!(status, 200);
    let (_, hello) = lab.call(
        "POST",
        "/v1/commands/authorize",
        Some(&alpha),
        Some(authorize_body(6, PLAYER, "ext.sample.hello", None, &[])),
    );
    assert_eq!(hello["reason"], "rank-too-low");
    let (_, events) = lab.call(
        "POST",
        "/v1/commands/authorize",
        Some(&alpha),
        Some(authorize_body(7, PLAYER, "ext.sample.events", None, &[])),
    );
    assert_eq!(
        (events["allowed"].as_bool(), events["reason"].as_str()),
        (Some(false), Some("disabled-by-operator"))
    );
    let (_, catalog) = lab.call("GET", "/v1/commands/catalog", Some(&alpha), None);
    assert_eq!(catalog["extensions"][0]["effectiveLevel"], "admin");

    // Every decision is in the audit log, and the outcome is recorded.
    let (_, audit) = lab.call(
        "GET",
        "/v1/commands/audit?after=0&limit=500",
        Some(OPERATOR),
        None,
    );
    let rows: Vec<(String, String, String)> = audit["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["command"].as_str().unwrap_or("").starts_with("ext."))
        .map(|e| {
            (
                e["command"].as_str().unwrap().to_string(),
                e["reason"].as_str().unwrap().to_string(),
                e["outcome"].as_str().unwrap_or("-").to_string(),
            )
        })
        .collect();
    let row = |c: &str, r: &str, o: &str| (c.to_string(), r.to_string(), o.to_string());
    assert_eq!(
        rows,
        [
            row("ext.sample.hello", "rank-level", "succeeded"),
            row("ext.sample.events", "rank-too-low", "-"),
            row("ext.sample.events", "granted", "pending"),
            row("ext.sample.hello", "rank-too-low", "-"),
            row("ext.sample.events", "disabled-by-operator", "-"),
        ]
    );

    // After a Controller restart the registration is gone until re-posted:
    // fail closed, and the recorded decision still replays.
    let mut lab = lab;
    lab.restart();
    let (status, _) = lab.call(
        "POST",
        "/v1/commands/authorize",
        Some(&alpha),
        Some(authorize_body(8, PLAYER, "ext.sample.hello", None, &[])),
    );
    assert_eq!(status, 400);
    let (status, replay) = lab.call(
        "POST",
        "/v1/commands/authorize",
        Some(&alpha),
        Some(authorize_body(
            1,
            PLAYER,
            "ext.sample.hello",
            None,
            &["Ada"],
        )),
    );
    assert_eq!(status, 200, "{replay}");
    assert_eq!(replay["replayed"], true);
}

#[test]
fn slice_d_mutes_commit_with_their_outcome_and_the_chat_bus_refuses_them() {
    let lab = start("slice-d");
    let alpha = lab.enroll("alpha", 0x30);
    let beta = lab.enroll("beta", 0x31);
    const MODERATOR: &str = "76561198000000002";
    let (status, _) = lab.call(
        "PUT",
        &format!("/v1/commands/subjects/{MODERATOR}/rank"),
        Some(OPERATOR),
        Some(json!({"rank": "moderator"})),
    );
    assert_eq!(status, 200);
    let (status, _) = lab.call(
        "PUT",
        &format!("/v1/commands/subjects/{ADMIN}/rank"),
        Some(OPERATOR),
        Some(json!({"rank": "admin"})),
    );
    assert_eq!(status, 200);

    // The chat setting: off by default, validated, readable by the node.
    let (_, settings) = lab.call("GET", "/v1/commands/settings", Some(&alpha), None);
    assert_eq!(
        settings["chat"],
        json!({"bus": false, "prefix": "[{node}]"})
    );
    let (status, _) = lab.call(
        "PUT",
        "/v1/commands/settings/chat",
        Some(OPERATOR),
        Some(json!({"bus": true, "prefix": "line\nbreak"})),
    );
    assert_eq!(status, 400);
    let (status, chat) = lab.call(
        "PUT",
        "/v1/commands/settings/chat",
        Some(OPERATOR),
        Some(json!({"bus": true})),
    );
    assert_eq!(status, 200, "{chat}");
    let (_, settings) = lab.call("GET", "/v1/commands/settings", Some(&beta), None);
    assert_eq!(settings["chat"], json!({"bus": true, "prefix": "[{node}]"}));

    let post = |token: &str, id: u128, author: &str, text: &str| {
        lab.call(
            "POST",
            "/v1/chat",
            Some(token),
            Some(
                json!({"requestId": format!("{id:032x}"), "author": author, "authorName": "Ada",
                        "channel": "global", "text": text, "sentUnixMs": 1}),
            ),
        )
    };
    let (status, first) = post(&alpha, 0x100, PLAYER, "before the mute");
    assert_eq!(status, 201, "{first}");

    // A player may not mute; a moderator needs a target and cannot mute upward.
    let (_, denied) = lab.call(
        "POST",
        "/v1/commands/authorize",
        Some(&alpha),
        Some(authorize_body(
            0x10,
            PLAYER,
            "mute",
            Some(MODERATOR),
            &[MODERATOR],
        )),
    );
    assert_eq!(denied["reason"], "rank-too-low");
    let (status, _) = lab.call(
        "POST",
        "/v1/commands/authorize",
        Some(&alpha),
        Some(authorize_body(0x11, MODERATOR, "mute", None, &["x"])),
    );
    assert_eq!(status, 400);
    let (_, upward) = lab.call(
        "POST",
        "/v1/commands/authorize",
        Some(&alpha),
        Some(authorize_body(
            0x12,
            MODERATOR,
            "mute",
            Some(ADMIN),
            &[ADMIN],
        )),
    );
    assert_eq!(upward["allowed"], false, "{upward}");

    // The mute is written only with its succeeded outcome.
    let (_, allowed) = lab.call(
        "POST",
        "/v1/commands/authorize",
        Some(&alpha),
        Some(authorize_body(
            0x13,
            MODERATOR,
            "mute",
            Some(PLAYER),
            &[PLAYER, "10", "spamming", "chat"],
        )),
    );
    assert_eq!(allowed["allowed"], true, "{allowed}");
    let (_, mutes) = lab.call("GET", "/v1/commands/mutes", Some(&beta), None);
    assert_eq!(mutes["mutes"], json!([]));
    let (status, _) = lab.call(
        "POST",
        "/v1/commands/outcome",
        Some(&alpha),
        Some(json!({"schema": "heimdall.command-outcome-report.v1", "requestId": format!("{:032x}", 0x13), "outcome": "succeeded", "detail": "muted"})),
    );
    assert_eq!(status, 200);
    let (_, mutes) = lab.call("GET", "/v1/commands/mutes", Some(&beta), None);
    let mute = &mutes["mutes"][0];
    assert_eq!(mutes["schema"], "heimdall.command-mutes.v1");
    assert_eq!(
        (
            mute["subject"].as_str(),
            mute["reason"].as_str(),
            mute["mutedBy"].as_str()
        ),
        (Some(PLAYER), Some("spamming chat"), Some(MODERATOR))
    );
    let expires: i64 = mute["expiresUnixMs"].as_str().unwrap().parse().unwrap();
    let created: i64 = mute["createdUnixMs"].as_str().unwrap().parse().unwrap();
    assert_eq!(expires - created, 10 * 60_000);
    let (_, rank) = lab.call(
        "GET",
        &format!("/v1/commands/rank/{PLAYER}"),
        Some(&beta),
        None,
    );
    assert_eq!(
        (rank["muted"].as_bool(), rank["banned"].as_bool()),
        (Some(true), Some(false))
    );

    // L1's bus refuses the muted author from any node; others still post.
    let (status, refused) = post(&beta, 0x101, PLAYER, "after the mute");
    assert_eq!((status, refused["error"].as_str()), (403, Some("muted")));
    let (status, _) = post(&beta, 0x102, MODERATOR, "still heard");
    assert_eq!(status, 201);
    // A retry of the earlier post still replays: the mute does not rewrite history.
    let (status, replay) = post(&alpha, 0x100, PLAYER, "before the mute");
    assert_eq!(
        (status, replay["replay"].as_bool()),
        (200, Some(true)),
        "{replay}"
    );

    // !unmute through the same path; then the player is heard again.
    let (_, unmute) = lab.call(
        "POST",
        "/v1/commands/authorize",
        Some(&beta),
        Some(authorize_body(
            0x14,
            MODERATOR,
            "unmute",
            Some(PLAYER),
            &[PLAYER],
        )),
    );
    assert_eq!(unmute["allowed"], true, "{unmute}");
    lab.call(
        "POST",
        "/v1/commands/outcome",
        Some(&beta),
        Some(json!({"schema": "heimdall.command-outcome-report.v1", "requestId": format!("{:032x}", 0x14), "outcome": "succeeded", "detail": "unmuted"})),
    );
    let (status, _) = post(&beta, 0x103, PLAYER, "heard again");
    assert_eq!(status, 201);

    // Operator mute routes, audited.
    let (status, _) = lab.call(
        "PUT",
        &format!("/v1/commands/mutes/{PLAYER}"),
        Some(&alpha),
        Some(json!({"reason": "x"})),
    );
    assert_eq!(status, 403);
    let (status, put) = lab.call(
        "PUT",
        &format!("/v1/commands/mutes/{PLAYER}"),
        Some(OPERATOR),
        Some(json!({"reason": "operator mute"})),
    );
    assert_eq!(
        (status, put["mutedBy"].as_str()),
        (200, Some("operator")),
        "{put}"
    );
    let (status, _) = post(&alpha, 0x104, PLAYER, "muted by the operator");
    assert_eq!(status, 403);
    let removed = lab.delete(&format!("/v1/commands/mutes/{PLAYER}"), Some(OPERATOR));
    assert_deleted(&removed, 200, "removed");
    let (_, audit) = lab.call(
        "GET",
        "/v1/commands/audit?after=0&limit=500",
        Some(OPERATOR),
        None,
    );
    let rows: Vec<String> = audit["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["command"].as_str().is_some_and(|c| c.contains("mute")))
        .map(|row| {
            format!(
                "{}:{}:{}",
                row["command"].as_str().unwrap(),
                row["decision"].as_str().unwrap(),
                row["outcome"].as_str().unwrap_or("-")
            )
        })
        .collect();
    assert_eq!(
        rows,
        [
            "mute:denied:-",
            "mute:denied:-",
            "mute:allowed:succeeded",
            "unmute:allowed:succeeded",
            "mute.put:allowed:succeeded",
            "mute.delete:allowed:succeeded"
        ],
        "{audit}"
    );

    // The bus log holds each accepted line once.
    let (_, log) = lab.call("GET", "/v1/chat?after=0", Some(OPERATOR), None);
    let texts: Vec<&str> = log["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["text"].as_str().unwrap())
        .collect();
    assert_eq!(texts, ["before the mute", "still heard", "heard again"]);
}

#[test]
fn slice_e_presence_is_node_reported_and_cluster_wide() {
    let lab = start("slice-e");
    let alpha = lab.enroll("alpha", 0x40);
    let beta = lab.enroll("beta", 0x41);
    let report = |players: Value, reason: &str| json!({"schema": "heimdall.presence-report.v1", "reason": reason, "players": players});

    // Nothing reported yet, just after start: warming (never zero).
    let (status, empty) = lab.call("GET", "/v1/presence", Some(OPERATOR), None);
    assert_eq!((status, empty["state"].as_str()), (200, Some("warming")));
    let (_, atlas) = lab.call("GET", "/v1/atlas", None, None);
    assert_eq!(atlas["presence"]["state"], "warming");
    assert!(atlas["presence"].get("count").is_none());
    let (status, _) = lab.call("GET", "/v1/presence", None, None);
    assert_eq!(status, 401);

    // Node credential only for reports; bad lists are refused whole.
    let ada = json!({"steamId": PLAYER, "name": "Ada", "factionTag": "ADA", "joinedUnixMs": 10});
    let (status, _) = lab.call(
        "POST",
        "/v1/presence",
        Some(OPERATOR),
        Some(report(json!([ada]), "join")),
    );
    assert_eq!(status, 403);
    let (status, bad) = lab.call(
        "POST",
        "/v1/presence",
        Some(&alpha),
        Some(report(json!([ada, ada]), "join")),
    );
    assert_eq!(
        (status, bad["error"].as_str()),
        (400, Some("invalid-presence"))
    );

    let (status, posted) = lab.call(
        "POST",
        "/v1/presence",
        Some(&alpha),
        Some(report(
            json!([ada, {"steamId": ADMIN, "name": "Root", "joinedUnixMs": 11}]),
            "join",
        )),
    );
    assert_eq!(
        (status, posted["node"].as_str(), posted["count"].as_u64()),
        (200, Some("alpha"), Some(2))
    );
    let (status, _) = lab.call(
        "POST",
        "/v1/presence",
        Some(&beta),
        Some(report(
            json!([{"steamId": "76561198000000043", "name": "Bea", "joinedUnixMs": 12}]),
            "join",
        )),
    );
    assert_eq!(status, 200);

    // Either credential reads the whole cluster.
    let (_, cluster) = lab.call("GET", "/v1/presence", Some(&beta), None);
    assert_eq!(
        (cluster["state"].as_str(), cluster["count"].as_u64()),
        (Some("available"), Some(3))
    );
    let on: Vec<String> = cluster["players"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            format!(
                "{}@{}",
                p["name"].as_str().unwrap(),
                p["node"].as_str().unwrap()
            )
        })
        .collect();
    assert_eq!(on, ["Root@alpha", "Ada@alpha", "Bea@beta"]);
    assert_eq!(cluster["players"][1]["factionTag"], "ADA");
    // /v1/atlas carries the count in the shape L3 parses (no topology here).
    let (_, atlas) = lab.call("GET", "/v1/atlas", None, None);
    assert_eq!(
        (
            atlas["presence"]["state"].as_str(),
            atlas["presence"]["count"].as_u64()
        ),
        (Some("available"), Some(3))
    );
    assert_eq!(
        atlas["presence"]["nodes"],
        json!([{"node": "alpha", "count": 2}, {"node": "beta", "count": 1}])
    );

    // A leave is the shorter list; the node is the credential's, never the body's.
    let (status, _) = lab.call(
        "POST",
        "/v1/presence",
        Some(&alpha),
        Some(report(
            json!([{"steamId": ADMIN, "name": "Root", "joinedUnixMs": 11}]),
            "leave",
        )),
    );
    assert_eq!(status, 200);
    let (_, cluster) = lab.call("GET", "/v1/presence", Some(OPERATOR), None);
    assert_eq!(cluster["count"], 2);
    assert_eq!(cluster["nodes"].as_array().unwrap().len(), 2);
    let (status, _) = lab.call(
        "POST",
        "/v1/presence",
        Some(&alpha),
        Some(json!({"schema": "heimdall.presence-report.v1", "node": "beta", "players": []})),
    );
    assert_eq!(status, 400);
}

#[test]
fn slice_h_shared_spawn_points_are_reported_listed_revoked_and_audited() {
    let lab = start("slice-h");
    let alpha = lab.enroll("alpha", 0x50);
    let (_, settings) = lab.call("GET", "/v1/commands/settings", Some(&alpha), None);
    assert_eq!(settings["respawn"]["enabled"], false);
    assert_eq!(settings["respawn"]["maxFactions"], 3);
    let (status, _) = lab.call(
        "PUT",
        "/v1/commands/settings/respawn",
        Some(OPERATOR),
        Some(json!({"enabled": true, "maxFactions": 0})),
    );
    assert_eq!(status, 400);
    let (status, _) = lab.call(
        "PUT",
        "/v1/commands/settings/respawn",
        Some(OPERATOR),
        Some(json!({"enabled": true, "cooldownSeconds": 30})),
    );
    assert_eq!(status, 200);

    let point = json!({"block": "500", "grid": "70", "name": "Medbay", "grantor": "101", "grantorSteam": PLAYER,
                       "grantorFaction": "RED", "factions": ["BLU"], "atUnixMs": 1});
    let report = |points: Value, events: Value| json!({"schema": "heimdall.respawn-report.v1", "points": points, "events": events});
    // Node only; whole-report validation.
    let (status, _) = lab.call(
        "POST",
        "/v1/respawn/points",
        Some(OPERATOR),
        Some(report(json!([point]), json!([]))),
    );
    assert_eq!(status, 403);
    let (status, _) = lab.call(
        "POST",
        "/v1/respawn/points",
        Some(&alpha),
        Some(report(json!([point, point]), json!([]))),
    );
    assert_eq!(status, 400);
    let grant = json!({"kind": "grant", "block": "500", "grid": "70", "grantor": "101", "grantorSteam": PLAYER,
                       "factions": ["BLU"], "reason": "owner-granted", "atUnixMs": 1});
    let (status, posted) = lab.call(
        "POST",
        "/v1/respawn/points",
        Some(&alpha),
        Some(report(json!([point]), json!([grant]))),
    );
    assert_eq!(
        (
            status,
            posted["points"].as_u64(),
            posted["audited"].as_u64()
        ),
        (200, Some(1), Some(1)),
        "{posted}"
    );
    assert_eq!(posted["revoke"], json!([]));

    // Operator list (a node may not read it).
    let (status, _) = lab.call("GET", "/v1/respawn/points", Some(&alpha), None);
    assert_eq!(status, 403);
    let (_, listed) = lab.call("GET", "/v1/respawn/points", Some(OPERATOR), None);
    assert_eq!(listed["nodes"][0]["node"], "alpha");
    assert_eq!(listed["nodes"][0]["points"][0]["factions"], json!(["BLU"]));
    assert_eq!(listed["nodes"][0]["points"][0]["revokePending"], false);

    // Revoke: unknown point 404; real one 202 and pending until the node confirms.
    let (status, _) = lab.call(
        "DELETE",
        "/v1/respawn/points/alpha/999",
        Some(OPERATOR),
        None,
    );
    assert_eq!(status, 404);
    let revoked = lab.delete("/v1/respawn/points/alpha/500", Some(OPERATOR));
    assert_deleted(&revoked, 202, "queued");
    let (_, posted) = lab.call(
        "POST",
        "/v1/respawn/points",
        Some(&alpha),
        Some(report(json!([point]), json!([]))),
    );
    assert_eq!(posted["revoke"], json!(["500"]));
    let (_, listed) = lab.call("GET", "/v1/respawn/points", Some(OPERATOR), None);
    assert_eq!(listed["nodes"][0]["points"][0]["revokePending"], true);
    // The node applied it: its list no longer has the block, so the revoke is done.
    let revoke = json!({"kind": "revoke", "block": "500", "grantor": "101", "grantorSteam": PLAYER,
                        "factions": ["BLU"], "reason": "operator-revoked", "atUnixMs": 2});
    let (_, posted) = lab.call(
        "POST",
        "/v1/respawn/points",
        Some(&alpha),
        Some(report(json!([]), json!([revoke]))),
    );
    assert_eq!(posted["revoke"], json!([]));
    let (_, listed) = lab.call("GET", "/v1/respawn/points", Some(OPERATOR), None);
    assert_eq!(listed["pendingRevokes"], json!([]));

    // Every grant, revoke and use is in the audit log.
    let used = json!({"kind": "use", "block": "501", "grantor": "101", "grantorSteam": PLAYER, "player": ADMIN,
                      "factions": ["BLU"], "reason": "shared-respawn", "atUnixMs": 3});
    lab.call(
        "POST",
        "/v1/respawn/points",
        Some(&alpha),
        Some(report(json!([]), json!([used]))),
    );
    let (_, audit) = lab.call(
        "GET",
        "/v1/commands/audit?after=0&limit=500",
        Some(OPERATOR),
        None,
    );
    let rows: Vec<String> = audit["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| {
            row["command"]
                .as_str()
                .is_some_and(|c| c.starts_with("respawn."))
        })
        .map(|row| {
            format!(
                "{}:{}:{}:{}",
                row["command"].as_str().unwrap(),
                row["actor"].as_str().unwrap(),
                row["reason"].as_str().unwrap(),
                row["target"].as_str().unwrap_or("-")
            )
        })
        .collect();
    assert_eq!(
        rows,
        [
            format!("respawn.grant:{PLAYER}:owner-granted:500"),
            "respawn.revoke:operator:operator:500".to_string(),
            format!("respawn.revoke:{PLAYER}:operator-revoked:500"),
            format!("respawn.use:{ADMIN}:shared-respawn:501"),
        ],
        "{audit}"
    );
}

#[test]
fn l5_09_kits_are_edited_reserved_against_their_authorize_row_resolved_reconciled_and_audited() {
    let lab = start("kits");
    let alpha = lab.enroll("alpha", 0x60);
    let kit = json!({"title": "Starter", "items": [{"item": "Component/SteelPlate", "amount": 50}],
                     "price": 250, "cooldown": {"mode": "repeat", "seconds": 3600}});
    // Editor: operator only, validated, revision-checked.
    let (status, _) = lab.call(
        "PUT",
        "/v1/kits/catalog/starter",
        Some(&alpha),
        Some(json!({"kit": kit})),
    );
    assert_eq!(status, 403);
    let (status, bad) = lab.call(
        "PUT",
        "/v1/kits/catalog/starter",
        Some(OPERATOR),
        Some(json!({"kit": {"title": "x", "items": [], "cooldown": {"mode": "once"}}})),
    );
    assert_eq!(
        (status, bad["field"].as_str()),
        (400, Some("items")),
        "{bad}"
    );
    let (status, _) = lab.call(
        "PUT",
        "/v1/kits/catalog/Bad",
        Some(OPERATOR),
        Some(json!({"kit": kit})),
    );
    assert_eq!(status, 400);
    let (status, created) = lab.call(
        "PUT",
        "/v1/kits/catalog/starter",
        Some(OPERATOR),
        Some(json!({"kit": kit})),
    );
    assert_eq!(
        (status, created["revision"].as_u64()),
        (201, Some(1)),
        "{created}"
    );
    let (status, again) = lab.call(
        "PUT",
        "/v1/kits/catalog/starter",
        Some(OPERATOR),
        Some(json!({"kit": kit})),
    );
    assert_eq!(
        (status, again["error"].as_str()),
        (409, Some("kit-revision-conflict"))
    );
    let (status, catalog) = lab.call("GET", "/v1/kits/catalog", Some(OPERATOR), None);
    assert_eq!(
        (status, catalog["kits"][0]["id"].as_str()),
        (200, Some("starter"))
    );

    // Reserve: needs this node's own allowed kits.claim row.
    let claim = |request: u128| json!({"requestId": format!("{request:032x}"), "subject": PLAYER, "kitId": "starter", "kitRevision": 1});
    let (status, refused) = lab.call("POST", "/v1/kits/claims", Some(&alpha), Some(claim(0x700)));
    assert_eq!(
        (status, refused["error"].as_str()),
        (404, Some("unknown-request"))
    );
    let (status, decision) = lab.call(
        "POST",
        "/v1/commands/authorize",
        Some(&alpha),
        Some(authorize_body(
            0x701,
            PLAYER,
            "kits.claim",
            None,
            &["starter", "1"],
        )),
    );
    assert_eq!(
        (status, decision["allowed"].as_bool()),
        (200, Some(true)),
        "{decision}"
    );
    let (status, reserved) = lab.call("POST", "/v1/kits/claims", Some(&alpha), Some(claim(0x701)));
    assert_eq!(
        (status, reserved["state"].as_str()),
        (201, Some("reserved")),
        "{reserved}"
    );
    assert_eq!(reserved["claim"]["price"], 250);
    let (status, replay) = lab.call("POST", "/v1/kits/claims", Some(&alpha), Some(claim(0x701)));
    assert_eq!((status, replay["replayed"].as_bool()), (200, Some(true)));
    // Spam: a second authorized click while the first is open.
    lab.call(
        "POST",
        "/v1/commands/authorize",
        Some(&alpha),
        Some(authorize_body(
            0x702,
            PLAYER,
            "kits.claim",
            None,
            &["starter"],
        )),
    );
    let (_, pending) = lab.call("POST", "/v1/kits/claims", Some(&alpha), Some(claim(0x702)));
    assert_eq!(
        (pending["state"].as_str(), pending["reason"].as_str()),
        (Some("refused"), Some("claim-pending"))
    );
    // The operator cannot reserve; the node's sync shows the pending tile.
    let (status, _) = lab.call(
        "POST",
        "/v1/kits/claims",
        Some(OPERATOR),
        Some(claim(0x701)),
    );
    assert_eq!(status, 403);
    let (status, sync) = lab.call(
        "POST",
        "/v1/kits/sync",
        Some(&alpha),
        Some(json!({"catalogRevision": 0, "players": [PLAYER]})),
    );
    assert_eq!(status, 200);
    assert_eq!(
        sync["players"][PLAYER]["kits"][0]["state"], "pending",
        "{sync}"
    );
    assert!(sync["catalog"].is_array());

    // Outcome: delivered; a contradicting resend is refused.
    let claim_id = format!("{:032x}", 0x701);
    let path = format!("/v1/kits/claims/{claim_id}/outcome");
    let (status, delivered) = lab.call(
        "POST",
        &path,
        Some(&alpha),
        Some(json!({"state": "delivered"})),
    );
    assert_eq!(
        (status, delivered["claim"]["state"].as_str()),
        (200, Some("delivered"))
    );
    let (status, conflict) = lab.call(
        "POST",
        &path,
        Some(&alpha),
        Some(json!({"state": "cancelled", "reason": "node-error"})),
    );
    assert_eq!(
        (status, conflict["error"].as_str()),
        (409, Some("outcome-conflict"))
    );
    lab.call(
        "POST",
        "/v1/commands/authorize",
        Some(&alpha),
        Some(authorize_body(
            0x703,
            PLAYER,
            "kits.claim",
            None,
            &["starter"],
        )),
    );
    let (_, cooldown) = lab.call("POST", "/v1/kits/claims", Some(&alpha), Some(claim(0x703)));
    assert_eq!(cooldown["reason"], "cooldown");
    assert!(cooldown["nextClaimAtUnixMs"].as_i64().is_some());

    // A restart: the new session reconciles; no marker, so rolled back.
    let restarted = lab.enroll("alpha", 0x61);
    let (status, open) = lab.call("GET", "/v1/kits/reconcile", Some(&restarted), None);
    assert_eq!(status, 200);
    assert_eq!(open["claims"].as_array().map(Vec::len), Some(1), "{open}");
    assert_eq!(open["claims"][0]["claimId"], claim_id);
    let (status, rolled) = lab.call(
        "POST",
        &path,
        Some(&restarted),
        Some(json!({"state": "rolled-back"})),
    );
    assert_eq!(
        (status, rolled["claim"]["state"].as_str()),
        (200, Some("rolled-back")),
        "{rolled}"
    );
    // The old session's credential ended with the restart.
    let (_, after) = lab.call(
        "POST",
        "/v1/kits/claims",
        Some(&restarted),
        Some(claim(0x703)),
    );
    assert_eq!(after["state"], "reserved", "{after}");

    // Claims log and audit.
    let (status, log) = lab.call(
        "GET",
        &format!("/v1/kits/claims?subject={PLAYER}"),
        Some(OPERATOR),
        None,
    );
    assert_eq!(status, 200);
    let states: Vec<&str> = log["claims"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["state"].as_str())
        .collect();
    assert_eq!(states, ["reserved", "rolled-back"], "{log}");
    let (status, settled) = lab.call(
        "POST",
        &format!("/v1/kits/claims/{:032x}/resolve", 0x703),
        Some(OPERATOR),
        Some(json!({"state": "cancelled"})),
    );
    assert_eq!(
        (status, settled["reason"].as_str()),
        (200, Some("operator"))
    );
    let (_, audit) = lab.call(
        "GET",
        "/v1/commands/audit?after=0&limit=200",
        Some(OPERATOR),
        None,
    );
    let commands: Vec<String> = audit["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            format!(
                "{}:{}",
                row["command"].as_str().unwrap_or(""),
                row["reason"].as_str().unwrap_or("")
            )
        })
        .collect();
    for expected in [
        "kits.edit:operator",
        "kits.delivered:delivered",
        "kits.rolled-back:rolled-back",
        "kits.cancelled:operator",
    ] {
        assert!(
            commands.iter().any(|row| row == expected),
            "{expected} in {commands:?}"
        );
    }
    // Delete needs the current revision.
    let (status, _) = lab.call(
        "DELETE",
        "/v1/kits/catalog/starter?revision=9",
        Some(OPERATOR),
        None,
    );
    assert_eq!(status, 409);
    // After a 504 the first attempt may have deleted it; the retry then finds
    // no kit. Either way it must be gone.
    let (status, body, ambiguous) =
        lab.delete("/v1/kits/catalog/starter?revision=1", Some(OPERATOR));
    assert!(
        status == 200 || (ambiguous && status == 404 && body["error"] == "unknown-kit"),
        "{status} {body}"
    );
    let (_, catalog) = lab.call("GET", "/v1/kits/catalog", Some(OPERATOR), None);
    assert!(!catalog.to_string().contains("\"starter\""), "{catalog}");
}

#[test]
fn l5_10_pve_is_set_by_the_operator_served_per_node_answered_and_audited() {
    let lab = start("pve");
    let alpha = lab.enroll("alpha", 0x80);
    let beta = lab.enroll("beta", 0x81);
    // Off by default, for every node.
    let (status, settings) = lab.call("GET", "/v1/commands/settings", Some(&alpha), None);
    assert_eq!(status, 200);
    assert_eq!(settings["pveHere"]["scope"], "off", "{settings}");
    assert_eq!(settings["pve"]["cluster"], false);
    let (_, operator_view) = lab.call("GET", "/v1/commands/settings", Some(OPERATOR), None);
    assert!(operator_view.get("pveHere").is_none());

    // Only the operator sets it, and it is validated.
    let zone = json!({"nodes": ["beta"], "zones": [{"id": "spawn", "node": "alpha", "x": 100.0, "y": 0.0, "z": 0.0, "radius": 50.0}]});
    let (status, _) = lab.call(
        "PUT",
        "/v1/commands/settings/pve",
        Some(&alpha),
        Some(zone.clone()),
    );
    assert_eq!(status, 403);
    let (status, bad) = lab.call(
        "PUT",
        "/v1/commands/settings/pve",
        Some(OPERATOR),
        Some(json!({"zones": [{"id": "x", "node": "alpha", "x": 0, "y": 0, "z": 0, "radius": 0}]})),
    );
    assert_eq!(
        (status, bad["error"].as_str()),
        (400, Some("invalid-settings"))
    );
    let (status, saved) = lab.call(
        "PUT",
        "/v1/commands/settings/pve",
        Some(OPERATOR),
        Some(zone),
    );
    assert_eq!(status, 200, "{saved}");

    // Each node gets what it enforces.
    let (_, here) = lab.call("GET", "/v1/commands/settings", Some(&alpha), None);
    assert_eq!(
        (
            here["pveHere"]["scope"].as_str(),
            here["pveHere"]["whole"].as_bool()
        ),
        (Some("zones"), Some(false)),
        "{here}"
    );
    assert_eq!(here["pveHere"]["zones"][0]["id"], "spawn");
    let (_, there) = lab.call("GET", "/v1/commands/settings", Some(&beta), None);
    assert_eq!(there["pveHere"]["scope"], "node");

    // Status: a node asks about itself; the operator names the node.
    let (status, inside) = lab.call("GET", "/v1/pve/status?x=140&y=0&z=0", Some(&alpha), None);
    assert_eq!(
        (status, inside["scope"].as_str(), inside["zone"].as_str()),
        (200, Some("zone"), Some("spawn")),
        "{inside}"
    );
    let (_, outside) = lab.call("GET", "/v1/pve/status?x=151&y=0&z=0", Some(&alpha), None);
    assert_eq!(outside["pve"], false);
    let (status, _) = lab.call("GET", "/v1/pve/status?node=beta", Some(&alpha), None);
    assert_eq!(status, 403);
    let (_, named) = lab.call("GET", "/v1/pve/status?node=beta", Some(OPERATOR), None);
    assert_eq!(
        (named["pve"].as_bool(), named["scope"].as_str()),
        (Some(true), Some("node"))
    );
    let (status, _) = lab.call("GET", "/v1/pve/status", Some(OPERATOR), None);
    assert_eq!(status, 400);
    let (status, _) = lab.call("GET", "/v1/pve/status?x=1&y=2", Some(&alpha), None);
    assert_eq!(status, 400);

    // The change is audited, and turning the cluster on reaches every node.
    let (status, _) = lab.call(
        "PUT",
        "/v1/commands/settings/pve",
        Some(OPERATOR),
        Some(json!({"cluster": true})),
    );
    assert_eq!(status, 200);
    let (_, all) = lab.call("GET", "/v1/commands/settings", Some(&alpha), None);
    assert_eq!(all["pveHere"]["scope"], "cluster");
    let (_, audit) = lab.call(
        "GET",
        "/v1/commands/audit?after=0&limit=200",
        Some(OPERATOR),
        None,
    );
    let puts = audit["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["command"] == "settings.put" && row["target"] == "pve")
        .count();
    assert_eq!(puts, 2, "{audit}");
}

/// L5-11: a node gets `panel` from its own `panel:<node>` row, else the
/// cluster's `panel` row, else no key (the plugin's defaults). L7's
/// `PUT /v1/panel/settings` writes those rows; here they are written directly.
#[test]
fn l5_11_panel_switches_are_served_per_node_then_cluster_then_omitted() {
    let lab = start("panel");
    let alpha = lab.enroll("alpha", 0x90);
    let beta = lab.enroll("beta", 0x91);
    let panel_of = |token: &str| {
        let (status, settings) = lab.call("GET", "/v1/commands/settings", Some(token), None);
        assert_eq!(status, 200, "{settings}");
        settings.get("panel").cloned()
    };
    let write = |key: &str, value: &str| {
        let connection = Connection::open(lab.database()).unwrap();
        connection
            .execute(
                "INSERT INTO command_settings (key, value, updated_unix_ms) VALUES (?1, ?2, 1)
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                [key, value],
            )
            .unwrap();
    };

    // Neither row: no key, for every node and the operator.
    assert_eq!(panel_of(&alpha), None);
    assert_eq!(panel_of(&beta), None);

    // The cluster row reaches every node.
    write("panel", r#"{"fixEnabled":true,"gamesEnabled":true}"#);
    let cluster = json!({"fixEnabled": true, "gamesEnabled": true});
    assert_eq!(panel_of(&alpha), Some(cluster.clone()));
    assert_eq!(panel_of(&beta), Some(cluster.clone()));

    // A node row wins for that node only.
    write(
        "panel:alpha",
        r#"{"fixEnabled":false,"gamesEnabled":false}"#,
    );
    assert_eq!(
        panel_of(&alpha),
        Some(json!({"fixEnabled": false, "gamesEnabled": false}))
    );
    assert_eq!(panel_of(&beta), Some(cluster));

    // The operator's view is the stored settings, with no per-node panel.
    assert_eq!(panel_of(OPERATOR), None);

    // An unreadable row is served as its text (the plugin keeps its last good
    // value) and never fails the settings call.
    write("panel:beta", "not json");
    assert_eq!(panel_of(&beta), Some(json!("not json")));
}

/// L5-12: the slice_b flake, forced. The store's 3 s deadline passes (504)
/// while the first DELETE is still waiting, and that attempt then commits. A
/// blind retry answered "removed": false here. `Lab::delete` flags the reply
/// ambiguous, and the outcome is what's checked: the request is gone, and it
/// was cleared and audited once. Timing only decides which attempt did the
/// work, so nothing below depends on it.
#[test]
fn l5_12_a_delete_past_the_store_deadline_still_clears_once() {
    // The production deadline: this test is about what happens when it passes.
    let lab = start_with("l5-12", None);
    let node = lab.enroll("alpha", 0x70);
    let (_, vote) = lab.call(
        "POST",
        "/v1/commands/authorize",
        Some(&node),
        Some(authorize_body(
            9,
            "vote",
            "vote.restart",
            None,
            &["yes=2", "online=2"],
        )),
    );
    assert_eq!(vote["reason"], "vote-passed");
    let outcome = json!({"schema": "heimdall.command-outcome-report.v1", "requestId": format!("{:032x}", 9), "outcome": "succeeded", "detail": "saved"});
    let (status, _) = lab.call("POST", "/v1/commands/outcome", Some(&node), Some(outcome));
    assert_eq!(status, 200);
    let (_, pending) = lab.call("GET", "/v1/commands/restart-request", Some(OPERATOR), None);
    assert_eq!(pending["request"]["node"], "alpha");

    // Another connection holds the database's write lock. A settings write
    // takes the store mutex and waits out its 2 s busy timeout (503); the
    // DELETE queues behind it and passes its own 3 s deadline (504) while it
    // waits; the lock is released after that, so the DELETE then commits.
    let blocker = Connection::open(lab.database()).unwrap();
    blocker.execute_batch("BEGIN IMMEDIATE").unwrap();
    let address = lab.address;
    let auth = format!("Bearer {OPERATOR}");
    let write = std::thread::spawn(move || {
        send(
            address,
            "PUT",
            "/v1/commands/settings/votes",
            &[("Authorization", auth.as_str())],
            r#"{"enabled":true,"thresholdPercent":60,"minimumVoters":2,"durationSeconds":60,"cooldownSeconds":600}"#,
        )
        .0
    });
    std::thread::sleep(Duration::from_millis(300));
    let cleared = std::thread::scope(|scope| {
        let lab = &lab;
        let delete =
            scope.spawn(move || lab.delete("/v1/commands/restart-request", Some(OPERATOR)));
        std::thread::sleep(Duration::from_millis(3400));
        blocker.execute_batch("COMMIT").unwrap();
        delete.join().unwrap()
    });
    let _ = write.join().unwrap();
    eprintln!(
        "l5-12: delete {} {} ambiguous={}",
        cleared.0, cleared.1, cleared.2
    );

    assert_deleted(&cleared, 200, "removed");
    let (_, after) = lab.call("GET", "/v1/commands/restart-request", Some(OPERATOR), None);
    assert_eq!(after["request"], Value::Null);
    let (_, audit) = lab.call(
        "GET",
        "/v1/commands/audit?after=0&limit=500",
        Some(OPERATOR),
        None,
    );
    let clears = audit["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["command"] == "restart-request.clear")
        .count();
    assert_eq!(clears, 1, "{audit}");
}

/// L5-13: send one request so that it passes the store's production 3 s
/// deadline while it waits, then commits. Another connection holds the
/// database's write lock; a settings write takes the store and waits out its
/// 2 s busy timeout; the request queues behind it; the lock is released after
/// the request's deadline. Returns the request's first status (504 when the
/// timing lands as intended; any other status still leaves one effect to check).
fn force_past_deadline(lab: &Lab, method: &str, path: &str, token: &str, body: &Value) -> u16 {
    let blocker = Connection::open(lab.database()).unwrap();
    blocker.execute_batch("BEGIN IMMEDIATE").unwrap();
    let address = lab.address;
    let operator = format!("Bearer {OPERATOR}");
    let filler = std::thread::spawn(move || {
        send(
            address,
            "PUT",
            "/v1/commands/settings/votes",
            &[("Authorization", operator.as_str())],
            r#"{"enabled":true,"thresholdPercent":60,"minimumVoters":2,"durationSeconds":60,"cooldownSeconds":600}"#,
        )
        .0
    });
    std::thread::sleep(Duration::from_millis(300));
    let auth = format!("Bearer {token}");
    let (method, path, body) = (method.to_owned(), path.to_owned(), body.to_string());
    let first = std::thread::spawn(move || {
        send(
            address,
            &method,
            &path,
            &[("Authorization", auth.as_str())],
            &body,
        )
        .0
    });
    std::thread::sleep(Duration::from_millis(3400));
    blocker.execute_batch("COMMIT").unwrap();
    let status = first.join().unwrap();
    let _ = filler.join().unwrap();
    status
}

/// Audit rows for one command (and, when given, one detail).
fn audit_count(lab: &Lab, command: &str, detail: Option<&str>) -> usize {
    let (_, audit) = lab.call(
        "GET",
        "/v1/commands/audit?after=0&limit=500",
        Some(OPERATOR),
        None,
    );
    audit["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| {
            row["command"] == command && detail.is_none_or(|detail| row["detail"] == detail)
        })
        .count()
}

/// L5-13: every retried write that moves credits or items, or that the node
/// resends, takes effect once when its first attempt passed the deadline (504)
/// and still committed. The retry is the node's: the same bytes.
#[test]
fn l5_13_retried_money_and_item_writes_take_effect_once() {
    let lab = start_with("l5-13", None);
    let alpha = lab.enroll("alpha", 0x90);
    let kit = json!({"title": "Starter", "items": [{"item": "Component/SteelPlate", "amount": 50}],
                     "price": 250, "cooldown": {"mode": "repeat", "seconds": 3600}});
    let (status, _) = lab.call(
        "PUT",
        "/v1/kits/catalog/starter",
        Some(OPERATOR),
        Some(json!({"kit": kit})),
    );
    assert_eq!(status, 201);
    let mut forced = Vec::new();

    // 1. Authorize kits.claim (the request ID replays).
    let authorize = authorize_body(0x901, PLAYER, "kits.claim", None, &["starter", "1"]);
    forced.push(force_past_deadline(
        &lab,
        "POST",
        "/v1/commands/authorize",
        &alpha,
        &authorize,
    ));
    let (status, decision) = lab.call(
        "POST",
        "/v1/commands/authorize",
        Some(&alpha),
        Some(authorize),
    );
    assert_eq!(
        (status, decision["allowed"].as_bool()),
        (200, Some(true)),
        "{decision}"
    );
    assert_eq!(audit_count(&lab, "kits.claim", None), 1);

    // 2. Reserve: one claim (the claim ID is the request ID).
    let claim = json!({"requestId": format!("{:032x}", 0x901), "subject": PLAYER, "kitId": "starter", "kitRevision": 1});
    forced.push(force_past_deadline(
        &lab,
        "POST",
        "/v1/kits/claims",
        &alpha,
        &claim,
    ));
    let (status, reserved) = lab.call("POST", "/v1/kits/claims", Some(&alpha), Some(claim));
    assert_eq!(
        (status, reserved["state"].as_str()),
        (200, Some("reserved")),
        "{reserved}"
    );
    assert_eq!(reserved["replayed"], true, "{reserved}");
    let (_, claims) = lab.call(
        "GET",
        &format!("/v1/kits/claims?subject={PLAYER}"),
        Some(OPERATOR),
        None,
    );
    assert_eq!(
        claims["claims"].as_array().map(Vec::len),
        Some(1),
        "{claims}"
    );

    // 3. The node's outcome: delivered once, audited once.
    let claim_id = format!("{:032x}", 0x901);
    let path = format!("/v1/kits/claims/{claim_id}/outcome");
    let delivered = json!({"state": "delivered"});
    forced.push(force_past_deadline(&lab, "POST", &path, &alpha, &delivered));
    let (status, reply) = lab.call("POST", &path, Some(&alpha), Some(delivered));
    assert_eq!(
        (status, reply["claim"]["state"].as_str()),
        (200, Some("delivered")),
        "{reply}"
    );
    assert_eq!(audit_count(&lab, "kits.delivered", Some(&claim_id)), 1);

    // 4. The operator's resolve of a stuck claim: once, and the retry answers
    // the same claim instead of a conflict.
    let gift_kit = json!({"kit": {"title": "Gift", "items": [{"item": "Ore/Iron", "amount": 10}], "price": 0, "cooldown": {"mode": "once"}}});
    let (status, _) = lab.call(
        "PUT",
        "/v1/kits/catalog/gift",
        Some(OPERATOR),
        Some(gift_kit),
    );
    assert_eq!(status, 201);
    let (_, decision) = lab.call(
        "POST",
        "/v1/commands/authorize",
        Some(&alpha),
        Some(authorize_body(0x902, PLAYER, "kits.claim", None, &["gift"])),
    );
    assert_eq!(decision["allowed"], true, "{decision}");
    let gift = format!("{:032x}", 0x902);
    let (status, _) = lab.call(
        "POST",
        "/v1/kits/claims",
        Some(&alpha),
        Some(json!({"requestId": gift, "subject": PLAYER, "kitId": "gift"})),
    );
    assert_eq!(status, 201);
    let resolve_path = format!("/v1/kits/claims/{gift}/resolve");
    let cancel = json!({"state": "cancelled"});
    forced.push(force_past_deadline(
        &lab,
        "POST",
        &resolve_path,
        OPERATOR,
        &cancel,
    ));
    let (status, resolved) = lab.call("POST", &resolve_path, Some(OPERATOR), Some(cancel));
    assert_eq!(
        (status, resolved["state"].as_str()),
        (200, Some("cancelled")),
        "{resolved}"
    );
    assert_eq!(audit_count(&lab, "kits.cancelled", Some(&gift)), 1);
    // A different state after it is still a conflict.
    let (status, _) = lab.call(
        "POST",
        &resolve_path,
        Some(OPERATOR),
        Some(json!({"state": "delivered"})),
    );
    assert_eq!(status, 409);

    // 5. The respawn report: resent as the same bytes, then folded into a
    // newer, different report. Each event is audited once.
    let (status, _) = lab.call(
        "PUT",
        "/v1/commands/settings/respawn",
        Some(OPERATOR),
        Some(json!({"enabled": true, "cooldownSeconds": 30})),
    );
    assert_eq!(status, 200);
    let point = json!({"block": "500", "grid": "70", "name": "Medbay", "grantor": "101", "grantorSteam": PLAYER,
                       "grantorFaction": "RED", "factions": ["BLU"], "atUnixMs": 1});
    let grant = json!({"kind": "grant", "block": "500", "grid": "70", "grantor": "101", "grantorSteam": PLAYER,
                       "factions": ["BLU"], "reason": "owner-granted", "atUnixMs": 7});
    let report =
        json!({"schema": "heimdall.respawn-report.v1", "points": [point], "events": [grant]});
    forced.push(force_past_deadline(
        &lab,
        "POST",
        "/v1/respawn/points",
        &alpha,
        &report,
    ));
    let (status, _) = lab.call("POST", "/v1/respawn/points", Some(&alpha), Some(report));
    assert_eq!(status, 200);
    let used = json!({"kind": "use", "block": "500", "grid": "70", "player": ADMIN, "factions": ["BLU"],
                      "reason": "shared-respawn", "atUnixMs": 9});
    let newer =
        json!({"schema": "heimdall.respawn-report.v1", "points": [point], "events": [grant, used]});
    let (status, _) = lab.call("POST", "/v1/respawn/points", Some(&alpha), Some(newer));
    assert_eq!(status, 200);
    assert_eq!(audit_count(&lab, "respawn.grant", None), 1);
    assert_eq!(audit_count(&lab, "respawn.use", None), 1);
    // A new event with the same fields at another time still lands.
    let later = json!({"kind": "grant", "block": "500", "grid": "70", "grantor": "101", "grantorSteam": PLAYER,
                       "factions": ["BLU"], "reason": "owner-granted", "atUnixMs": 8});
    let (status, _) = lab.call(
        "POST",
        "/v1/respawn/points",
        Some(&alpha),
        Some(json!({"schema": "heimdall.respawn-report.v1", "points": [point], "events": [later]})),
    );
    assert_eq!(status, 200);
    assert_eq!(audit_count(&lab, "respawn.grant", None), 2);

    eprintln!("l5-13: first attempts {forced:?}");
}

/// L5-14: a reserve that committed past the deadline while the node gave up on
/// it (three uncertain tries, "controller unreachable") no longer blocks the
/// kit. After 10 minutes the node's reconcile lists it back as `stale`; the
/// node answers from its world marker (none: released as `reserve-expired`;
/// present: delivered); the player can claim again. An outcome the node kept in
/// its outbox and re-sends later, with the same bytes, lands once.
#[test]
fn l5_14_stale_reserves_are_settled_and_kept_outcomes_land_once() {
    let lab = start_with("l5-14", None);
    let alpha = lab.enroll("alpha", 0xa0);
    let kit = json!({"kit": {"title": "Starter", "items": [{"item": "Component/SteelPlate", "amount": 50}],
                     "price": 250, "cooldown": {"mode": "repeat", "seconds": 3600}}});
    let (status, _) = lab.call("PUT", "/v1/kits/catalog/starter", Some(OPERATOR), Some(kit));
    assert_eq!(status, 201);
    let authorize = |request: u128| {
        let (status, decision) = lab.call(
            "POST",
            "/v1/commands/authorize",
            Some(&alpha),
            Some(authorize_body(
                request,
                PLAYER,
                "kits.claim",
                None,
                &["starter"],
            )),
        );
        assert_eq!(
            (status, decision["allowed"].as_bool()),
            (200, Some(true)),
            "{decision}"
        );
    };
    let reserve_body = |request: u128| json!({"requestId": format!("{request:032x}"), "subject": PLAYER, "kitId": "starter"});
    let reconcile = || {
        let (status, listed) = lab.call("GET", "/v1/kits/reconcile", Some(&alpha), None);
        assert_eq!(status, 200, "{listed}");
        listed["claims"].as_array().cloned().unwrap_or_default()
    };
    let age = |claim: &str, minutes: i64| {
        let connection = Connection::open(lab.database()).unwrap();
        connection
            .execute(
                "UPDATE kit_claims SET created_unix_ms = created_unix_ms - ?1 WHERE claim_id = ?2",
                rusqlite::params![minutes * 60_000, claim],
            )
            .unwrap();
    };

    // 1. The reserve passes the deadline (504) and commits; the node gives up.
    authorize(0xa01);
    let first = force_past_deadline(
        &lab,
        "POST",
        "/v1/kits/claims",
        &alpha,
        &reserve_body(0xa01),
    );
    let stuck = format!("{:032x}", 0xa01);
    let (_, claims) = lab.call(
        "GET",
        &format!("/v1/kits/claims?subject={PLAYER}"),
        Some(OPERATOR),
        None,
    );
    assert_eq!(claims["claims"][0]["state"], "reserved", "{claims}");
    // The player's retype (a new request) is refused while it is open.
    authorize(0xa02);
    let (_, pending) = lab.call(
        "POST",
        "/v1/kits/claims",
        Some(&alpha),
        Some(reserve_body(0xa02)),
    );
    assert_eq!(pending["reason"], "claim-pending", "{pending}");

    // 2. Not stale yet: this session's claims aren't listed.
    assert!(reconcile().is_empty());
    age(&stuck, 9);
    assert!(reconcile().is_empty(), "9 minutes is not stale");

    // 3. Past 10 minutes it is listed back to its node, marked stale.
    age(&stuck, 2);
    let listed = reconcile();
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(
        (listed[0]["claimId"].as_str(), listed[0]["stale"].as_bool()),
        (Some(stuck.as_str()), Some(true))
    );

    // 4. No world marker: the node releases it; one audit row; the kit is open again.
    let path = format!("/v1/kits/claims/{stuck}/outcome");
    let released = json!({"state": "cancelled", "reason": "reserve-expired"});
    let (status, reply) = lab.call("POST", &path, Some(&alpha), Some(released.clone()));
    assert_eq!(
        (status, reply["claim"]["reason"].as_str()),
        (200, Some("reserve-expired")),
        "{reply}"
    );
    let (status, again) = lab.call("POST", &path, Some(&alpha), Some(released));
    assert_eq!((status, again["replayed"].as_bool()), (200, Some(true)));
    assert_eq!(audit_count(&lab, "kits.cancelled", Some(&stuck)), 1);
    assert!(
        reconcile().is_empty(),
        "settled claims are not listed again"
    );
    authorize(0xa03);
    let (status, fresh) = lab.call(
        "POST",
        "/v1/kits/claims",
        Some(&alpha),
        Some(reserve_body(0xa03)),
    );
    assert_eq!(
        (status, fresh["state"].as_str()),
        (201, Some("reserved")),
        "{fresh}"
    );

    // 5. A stale claim whose marker exists (it was applied, its outcome lost):
    // delivered, once, and the cooldown counts it.
    let applied = format!("{:032x}", 0xa03);
    age(&applied, 11);
    assert_eq!(reconcile()[0]["claimId"], applied.as_str());
    let delivered_path = format!("/v1/kits/claims/{applied}/outcome");
    let (status, delivered) = lab.call(
        "POST",
        &delivered_path,
        Some(&alpha),
        Some(json!({"state": "delivered"})),
    );
    assert_eq!(
        (status, delivered["claim"]["state"].as_str()),
        (200, Some("delivered")),
        "{delivered}"
    );
    assert_eq!(audit_count(&lab, "kits.delivered", Some(&applied)), 1);
    authorize(0xa04);
    let (_, cooldown) = lab.call(
        "POST",
        "/v1/kits/claims",
        Some(&alpha),
        Some(reserve_body(0xa04)),
    );
    assert_eq!(cooldown["reason"], "cooldown", "{cooldown}");

    // 6. A command outcome past the deadline that the node kept in its outbox:
    // re-sent later with the same bytes, it records once.
    let (_, motd) = lab.call(
        "POST",
        "/v1/commands/authorize",
        Some(&alpha),
        Some(authorize_body(0xa05, PLAYER, "motd", None, &[])),
    );
    assert_eq!(motd["allowed"], true, "{motd}");
    let outcome = json!({"schema": "heimdall.command-outcome-report.v1", "requestId": format!("{:032x}", 0xa05),
                         "outcome": "succeeded", "detail": "shown"});
    let forced = force_past_deadline(&lab, "POST", "/v1/commands/outcome", &alpha, &outcome);
    let (status, resent) = lab.call("POST", "/v1/commands/outcome", Some(&alpha), Some(outcome));
    assert_eq!(status, 200, "{resent}");
    let (_, audit) = lab.call(
        "GET",
        "/v1/commands/audit?after=0&limit=500",
        Some(OPERATOR),
        None,
    );
    let rows: Vec<&Value> = audit["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["requestId"] == format!("{:032x}", 0xa05).as_str())
        .collect();
    assert_eq!(rows.len(), 1, "{audit}");
    assert_eq!(
        (rows[0]["outcome"].as_str(), rows[0]["detail"].as_str()),
        (Some("succeeded"), Some("shown"))
    );

    eprintln!("l5-14: first attempts reserve={first} outcome={forced}");
}

/// L5-16 (L9-05): a node reports that its world runs in OFFLINE mode. It is
/// audited once per node, session and code (`node.warning`); a resend replays;
/// unknown codes, oversized or control-character details, and operator
/// callers are refused.
#[test]
fn l5_16_node_warning_is_audited_once() {
    let lab = start("l5-16");
    let alpha = lab.enroll("alpha", 0xa1);
    let body = json!({"code": "world-offline-mode", "detail": "onlineMode=OFFLINE world=lab"});
    let (status, first) = lab.call(
        "POST",
        "/v1/commands/node-warning",
        Some(&alpha),
        Some(body.clone()),
    );
    assert_eq!(
        (status, first["recorded"].as_bool()),
        (200, Some(true)),
        "{first}"
    );
    let (status, again) = lab.call(
        "POST",
        "/v1/commands/node-warning",
        Some(&alpha),
        Some(body.clone()),
    );
    assert_eq!(
        (status, again["replayed"].as_bool()),
        (200, Some(true)),
        "{again}"
    );
    assert_eq!(
        audit_count(&lab, "node.warning", Some("onlineMode=OFFLINE world=lab")),
        1
    );

    for bad in [
        json!({"code": "anything-else"}),
        json!({"code": "world-offline-mode", "detail": "a\nforged=line"}),
        json!({"code": "world-offline-mode", "detail": "x".repeat(513)}),
        json!({"code": "world-offline-mode", "extra": 1}),
    ] {
        let (status, refused) =
            lab.call("POST", "/v1/commands/node-warning", Some(&alpha), Some(bad));
        assert_eq!(status, 400, "{refused}");
    }
    let (status, _) = lab.call(
        "POST",
        "/v1/commands/node-warning",
        Some(OPERATOR),
        Some(body),
    );
    assert!(
        status == 401 || status == 403,
        "operator is not a node: {status}"
    );
    assert_eq!(audit_count(&lab, "node.warning", None), 1);
}

/// L5-19 (COMMANDS.md §24.1): the staff page's capabilities follow `decide`,
/// `staff.giveItems` is served and checked, and a plugin command that names
/// a player gets target protection.
#[test]
fn l5_19_capabilities_follow_decide_and_plugin_targets_are_protected() {
    let lab = start("l5-19");
    let alpha = lab.enroll("alpha", 0x40);
    let beta = lab.enroll("beta", 0x41);
    const HELPER: &str = "76561198000000077";
    let caps = |token: &str, subject: &str| {
        lab.call(
            "GET",
            &format!("/v1/commands/capabilities/{subject}"),
            Some(token),
            None,
        )
    };
    let names = |reply: &Value| -> Vec<String> {
        reply["commands"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["name"].as_str().unwrap().to_string())
            .collect()
    };

    // Node only, and only a Steam ID.
    assert_eq!(caps(OPERATOR, PLAYER).0, 403);
    for bad in ["console", "scheduler", "0", "0765", "abc"] {
        let (status, reply) = caps(&alpha, bad);
        assert_eq!(
            (status, reply["error"].as_str()),
            (400, Some("invalid-subject")),
            "{bad}"
        );
    }

    // A player: the player commands, no page, no ranks.
    let (status, player) = caps(&alpha, PLAYER);
    assert_eq!(status, 200, "{player}");
    assert_eq!(player["schema"], "heimdall.command-capabilities.v1");
    assert_eq!(
        (player["rank"].as_str(), player["base"].as_str()),
        (Some("player"), Some("player"))
    );
    assert_eq!(player["staff"], false);
    assert_eq!(player["ranks"], json!([]));
    assert_eq!(
        names(&player),
        [
            "help",
            "motd",
            "players",
            "vote",
            "backup.list",
            "backup.restore",
            "kits.list",
            "kits.claim"
        ]
    );

    // A custom player-based rank granting kick sees the page with that tool.
    let (status, _) = lab.call(
        "PUT",
        "/v1/commands/ranks/helper",
        Some(OPERATOR),
        Some(
            json!({"base": "player", "grants": ["kick", "ext.sample.events"], "denies": ["vote"]}),
        ),
    );
    assert_eq!(status, 201);
    let (status, _) = lab.call(
        "PUT",
        &format!("/v1/commands/subjects/{HELPER}/rank"),
        Some(OPERATOR),
        Some(json!({"rank": "helper"})),
    );
    assert_eq!(status, 200);
    let (_, helper) = caps(&alpha, HELPER);
    assert_eq!(helper["staff"], true, "{helper}");
    let kick = helper["commands"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "kick")
        .unwrap()
        .clone();
    assert_eq!(
        kick,
        json!({"name": "kick", "level": "moderator", "targetsPlayer": true, "reason": "granted"})
    );
    assert!(!names(&helper).contains(&"vote".to_string()));

    // Extension commands are the calling node's own, with the operator's overrides.
    let registration = json!({"schema": "heimdall.command-extensions.v1", "commands": [
        {"name": "ext.sample.hello", "level": "player"},
        {"name": "ext.sample.events", "level": "moderator"},
        {"name": "ext.sample.wipe", "level": "admin"},
        {"name": "ext.sample.off", "level": "player"}]});
    let (status, _) = lab.call(
        "POST",
        "/v1/commands/extensions",
        Some(&alpha),
        Some(registration),
    );
    assert_eq!(status, 200);
    let (status, _) = lab.call(
        "PUT",
        "/v1/commands/settings/extensions",
        Some(OPERATOR),
        Some(json!({"levels": {"ext.sample.hello": "moderator"}, "disabled": ["ext.sample.off"]})),
    );
    assert_eq!(status, 200);
    let (_, helper) = caps(&alpha, HELPER);
    assert!(
        names(&helper).contains(&"ext.sample.events".to_string()),
        "{helper}"
    );
    assert!(
        !names(&helper).contains(&"ext.sample.hello".to_string()),
        "raised to moderator"
    );
    let (_, on_beta) = caps(&beta, HELPER);
    assert!(
        !names(&on_beta).iter().any(|n| n.starts_with("ext.")),
        "{on_beta}"
    );
    let (status, _) = lab.call(
        "PUT",
        &format!("/v1/commands/subjects/{ADMIN}/rank"),
        Some(OPERATOR),
        Some(json!({"rank": "admin"})),
    );
    assert_eq!(status, 200);
    let (_, admin) = caps(&alpha, ADMIN);
    let admin_names = names(&admin);
    assert_eq!(
        &admin_names[admin_names.len() - 3..],
        ["ext.sample.events", "ext.sample.hello", "ext.sample.wipe"]
    );
    assert_eq!(
        admin["ranks"],
        json!(["player", "moderator"]),
        "helper grants an extension the admin lacks"
    );
    assert_eq!(admin["staff"], true);

    // A banned actor gets nothing.
    let (status, _) = lab.call(
        "PUT",
        &format!("/v1/commands/bans/{HELPER}"),
        Some(OPERATOR),
        Some(json!({"reason": "test"})),
    );
    assert_eq!(status, 200);
    let (_, banned) = caps(&alpha, HELPER);
    assert_eq!(
        (banned["banned"].as_bool(), banned["staff"].as_bool()),
        (Some(true), Some(false))
    );
    assert_eq!(banned["commands"], json!([]));

    // L5-19: a plugin command that names a player is target-protected.
    let (status, _) = lab.call(
        "PUT",
        &format!("/v1/commands/subjects/{PLAYER}/rank"),
        Some(OPERATOR),
        Some(json!({"rank": "moderator"})),
    );
    assert_eq!(status, 200);
    let (_, outranked) = lab.call(
        "POST",
        "/v1/commands/authorize",
        Some(&alpha),
        Some(authorize_body(
            0x1901,
            PLAYER,
            "ext.sample.events",
            Some(ADMIN),
            &[ADMIN],
        )),
    );
    assert_eq!(
        (outranked["allowed"].as_bool(), outranked["reason"].as_str()),
        (Some(false), Some("target-outranks")),
        "{outranked}"
    );
    let (_, untargeted) = lab.call(
        "POST",
        "/v1/commands/authorize",
        Some(&alpha),
        Some(authorize_body(
            0x1902,
            PLAYER,
            "ext.sample.events",
            None,
            &[],
        )),
    );
    assert_eq!(untargeted["allowed"], true, "{untargeted}");

    // staff.giveItems: a default, served to nodes, checked on PUT.
    let (_, settings) = lab.call("GET", "/v1/commands/settings", Some(&alpha), None);
    assert_eq!(
        settings["staff"]["giveItems"][0], "Component/SteelPlate",
        "{settings}"
    );
    let (status, reply) = lab.call(
        "PUT",
        "/v1/commands/settings/staff",
        Some(OPERATOR),
        Some(json!({"giveItems": ["Ore/Ice", "Ore/Ice", "Component/SteelPlate"]})),
    );
    assert_eq!(
        (status, reply["value"]["giveItems"].clone()),
        (200, json!(["Ore/Ice", "Component/SteelPlate"]))
    );
    let (status, _) = lab.call(
        "PUT",
        "/v1/commands/settings/staff",
        Some(OPERATOR),
        Some(json!({"giveItems": ["Component/Steel Plate"]})),
    );
    assert_eq!(status, 400);
    let (status, _) = lab.call(
        "PUT",
        "/v1/commands/settings/staff",
        Some(&alpha),
        Some(json!({"giveItems": []})),
    );
    assert_eq!(status, 403);
    let (_, settings) = lab.call("GET", "/v1/commands/settings", Some(&alpha), None);
    assert_eq!(
        settings["staff"]["giveItems"],
        json!(["Ore/Ice", "Component/SteelPlate"])
    );
}

#[test]
fn l5_22_a_player_based_rank_with_a_staff_grant_reaches_plain_players_only() {
    // L5-22 (L2-30 #3): "helper" is based on player and granted mute and kick.
    let lab = start("l5-22");
    let alpha = lab.enroll("alpha", 0x42);
    const HELPER: &str = "76561198000000081";
    const HELPER_TWO: &str = "76561198000000082";
    const MODERATOR: &str = "76561198000000083";
    let (status, _) = lab.call(
        "PUT",
        "/v1/commands/ranks/helper",
        Some(OPERATOR),
        Some(json!({"base": "player", "grants": ["mute", "kick"]})),
    );
    assert_eq!(status, 201);
    for (subject, rank) in [
        (HELPER, "helper"),
        (HELPER_TWO, "helper"),
        (MODERATOR, "moderator"),
    ] {
        let (status, _) = lab.call(
            "PUT",
            &format!("/v1/commands/subjects/{subject}/rank"),
            Some(OPERATOR),
            Some(json!({"rank": rank})),
        );
        assert_eq!(status, 200, "{subject}");
    }
    let mut request = 0x2200u128;
    let mut ask = |actor: &str, command: &str, target: &str| -> (Option<bool>, String) {
        request += 1;
        let (_, reply) = lab.call(
            "POST",
            "/v1/commands/authorize",
            Some(&alpha),
            Some(authorize_body(
                request,
                actor,
                command,
                Some(target),
                &[target],
            )),
        );
        (
            reply["allowed"].as_bool(),
            reply["reason"].as_str().unwrap_or_default().to_string(),
        )
    };
    for command in ["mute", "kick"] {
        assert_eq!(
            ask(HELPER, command, PLAYER),
            (Some(true), "granted".to_string()),
            "{command} helper to player"
        );
        assert_eq!(
            ask(HELPER, command, HELPER_TWO),
            (Some(false), "target-outranks".to_string()),
            "{command} helper to helper"
        );
        assert_eq!(
            ask(HELPER, command, MODERATOR),
            (Some(false), "target-outranks".to_string()),
            "{command} helper to moderator"
        );
        assert_eq!(
            ask(MODERATOR, command, HELPER),
            (Some(true), "rank-level".to_string()),
            "{command} moderator to helper"
        );
    }
}
