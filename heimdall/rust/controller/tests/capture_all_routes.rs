//! L1-21: `POST/GET /v1/backup/capture-all[?node=]` on the real Controller
//! binary (BACKUP-SCHEDULES.md §2 and §4), over L2's `capture-all` job kind.
//!
//! - Operator only and `no-store`; a bad `node`, `trigger`, `wait` or a body
//!   names its field (`400 capture-all-invalid`).
//! - A server without a backup vault (so without the Backup plugin) answers
//!   `409 backup-plugin-absent`.
//! - Back up now answers `201 {job}`; a second one while it runs answers
//!   `409 capture-all-running` with its `jobId`; an `Idempotency-Key` replays.
//! - `wait` (§4) answers `200 {job, state}` when the job ends, or `running`
//!   when the wait runs out.
//! - The status shows `running` and `last` with `scope` and `trigger`, the
//!   counters from `result.captureAll`, `next` and `capBlocked`.
//! - No `node` queues one job per server with the plugin.

use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command as Process, Stdio};
use std::time::{Duration, Instant, SystemTime};

const OPERATOR: &str = "l1-operator-token-0123456789abcdef0123";
const CLUSTER: &str = "00000000000000000000000000000001";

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

fn launch(scratch: &Path) -> (Running, SocketAddr) {
    let vaults = format!(
        "alpha={};beta={}",
        scratch.join("vault-alpha").display(),
        scratch.join("vault-beta").display()
    );
    let mut child = Running(
        Process::new(env!("CARGO_BIN_EXE_heimdall-controller"))
            .args(["serve", "127.0.0.1:0"])
            .arg(scratch.join("authority.db"))
            .arg(CLUSTER)
            .arg("--operator-token-file")
            .arg(scratch.join("operator.token"))
            .env_remove("HEIMDALL_BACKUP_VAULT")
            .env("HEIMDALL_BACKUP_VAULTS", vaults)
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

/// Status, whether the answer said `no-store`, and the JSON body.
fn send(
    address: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (u16, bool, Value) {
    let deadline = Duration::from_secs(30);
    let mut socket = TcpStream::connect_timeout(&address, deadline).unwrap();
    socket.set_read_timeout(Some(deadline)).unwrap();
    let mut head = format!("{method} {path} HTTP/1.1\r\nHost: {address}\r\n");
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str(&format!(
        "Connection: close\r\nContent-Length: {}\r\n\r\n",
        body.len()
    ));
    socket.write_all(head.as_bytes()).unwrap();
    socket.write_all(body.as_bytes()).unwrap();
    let mut response = String::new();
    socket.read_to_string(&mut response).unwrap();
    let (header, body) = response.split_once("\r\n\r\n").unwrap();
    let status = header.split_whitespace().nth(1).unwrap().parse().unwrap();
    let no_store = header
        .to_ascii_lowercase()
        .contains("cache-control: no-store");
    let json = body
        .find('{')
        .and_then(|start| body.rfind('}').map(|end| &body[start..=end]))
        .and_then(|text| serde_json::from_str(text).ok())
        .unwrap_or(Value::Null);
    (status, no_store, json)
}

const AUTH: (&str, &str) = (
    "Authorization",
    "Bearer l1-operator-token-0123456789abcdef0123",
);

fn post(address: SocketAddr, path: &str, extra: &[(&str, &str)]) -> (u16, Value) {
    let mut headers = vec![AUTH];
    headers.extend_from_slice(extra);
    let (status, no_store, json) = send(address, "POST", path, &headers, "");
    assert!(no_store, "{path}: {json}");
    (status, json)
}

fn status(address: SocketAddr, node: &str) -> Value {
    let path = format!("/v1/backup/capture-all?node={node}");
    let (code, no_store, json) = send(address, "GET", &path, &[AUTH], "");
    assert_eq!(code, 200, "{path}: {json}");
    assert!(no_store);
    json
}

/// What the Backup plugin's result report does to the row, without a plugin.
fn finish(database: &Path, job: &str, state: &str, result: Value) {
    let connection = Connection::open(database).unwrap();
    connection.busy_timeout(Duration::from_secs(5)).unwrap();
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let changed = connection
        .execute(
            "UPDATE backup_jobs SET state = ?2, claimed_unix_ms = ?3, finished_unix_ms = ?3,
             outcome = 'captured-all', result = ?4 WHERE job_id = ?1",
            params![job, state, now, result.to_string()],
        )
        .unwrap();
    assert_eq!(changed, 1);
}

#[test]
fn capture_all_routes_queue_wait_and_report() {
    let stamp = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let scratch = Scratch(std::env::temp_dir().join(format!(
        "heimdall-l1-capture-{}-{stamp}",
        std::process::id()
    )));
    std::fs::create_dir(&scratch.0).unwrap();
    for vault in ["vault-alpha", "vault-beta"] {
        std::fs::create_dir(scratch.0.join(vault)).unwrap();
    }
    std::fs::write(scratch.0.join("operator.token"), OPERATOR).unwrap();
    let database = scratch.0.join("authority.db");
    let (_controller, address) = launch(&scratch.0);

    // Operator only.
    for method in ["GET", "POST"] {
        let (code, no_store, json) = send(
            address,
            method,
            "/v1/backup/capture-all?node=alpha",
            &[],
            "",
        );
        assert_eq!(code, 401, "{method}");
        assert!(no_store);
        assert!(json["error"].is_string());
    }

    // Refusals name the field and queue nothing.
    for (path, field) in [
        ("/v1/backup/capture-all?node=..%2Fx", "node"),
        (
            "/v1/backup/capture-all?node=alpha&trigger=schedule",
            "trigger",
        ),
        ("/v1/backup/capture-all?node=alpha&wait=301", "wait"),
        ("/v1/backup/capture-all?node=alpha&wait=soon", "wait"),
        ("/v1/backup/capture-all?wait=5", "wait"),
    ] {
        let (code, json) = post(address, path, &[]);
        assert_eq!(
            (code, json["error"].clone()),
            (400, json!("capture-all-invalid")),
            "{path}"
        );
        assert_eq!(json["field"], field, "{path}");
    }
    let (code, _, json) = send(
        address,
        "POST",
        "/v1/backup/capture-all?node=alpha",
        &[AUTH],
        "{}",
    );
    assert_eq!((code, json["field"].clone()), (400, json!("body")));
    let (code, _, json) = send(address, "GET", "/v1/backup/capture-all", &[AUTH], "");
    assert_eq!((code, json["field"].clone()), (400, json!("node")));

    // A server without the Backup plugin.
    let (code, json) = post(address, "/v1/backup/capture-all?node=gamma", &[]);
    assert_eq!(
        (code, json["error"].clone()),
        (409, json!("backup-plugin-absent"))
    );
    assert_eq!(status(address, "gamma")["backupPlugin"], false);

    // Nothing has run yet.
    let fresh = status(address, "alpha");
    assert_eq!(fresh["node"], "alpha");
    assert_eq!(fresh["backupPlugin"], true);
    assert_eq!(
        (
            fresh["running"].clone(),
            fresh["last"].clone(),
            fresh["next"].clone()
        ),
        (Value::Null, Value::Null, Value::Null)
    );
    assert_eq!(fresh["capBlocked"], false);

    // Back up now.
    let key = ("Idempotency-Key", "l1-21-now-1");
    let (code, queued) = post(address, "/v1/backup/capture-all?node=alpha", &[key]);
    assert_eq!(code, 201, "{queued}");
    assert_eq!(queued["replayed"], false);
    let job = queued["job"]["jobId"].as_str().unwrap().to_owned();
    assert_eq!(queued["job"]["kind"], "capture-all");
    assert_eq!(queued["job"]["request"]["trigger"], "manual");
    assert_eq!(queued["job"]["request"]["scope"], "players");
    assert_eq!(queued["job"]["request"]["retention"]["keepCount"], 5);
    // One at a time per server.
    let (code, busy) = post(address, "/v1/backup/capture-all?node=alpha", &[]);
    assert_eq!(
        (code, busy["error"].clone(), busy["jobId"].clone()),
        (409, json!("capture-all-running"), json!(job))
    );
    // The same key replays the same job.
    let (code, replay) = post(address, "/v1/backup/capture-all?node=alpha", &[key]);
    assert_eq!((code, replay["replayed"].clone()), (200, json!(true)));
    assert_eq!(replay["job"]["jobId"], job);
    let running = status(address, "alpha");
    assert_eq!(running["running"]["jobId"], job);
    assert_eq!(running["running"]["scope"], "players");
    assert_eq!(running["running"]["trigger"], "manual");
    assert_eq!(running["running"]["state"], "queued");
    assert_eq!(running["last"], Value::Null);

    // §4's wait: the job ends while the call waits.
    let finisher = {
        let database = database.clone();
        let job = job.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(1500));
            finish(
                &database,
                &job,
                "succeeded",
                json!({"captureAll": {"runId": "0".repeat(32), "trigger": "manual", "scope": "players",
                    "groups": 12, "captured": 11, "alreadyInRun": 0,
                    "skipped": {"occupied": 1, "unchanged": 0, "hologram": 0, "notPlayer": 4},
                    "failed": 0, "pruned": 3, "vaultBytes": 123456789, "capBlocked": true}}),
            );
        })
    };
    let started = Instant::now();
    let (code, waited) = post(address, "/v1/backup/capture-all?node=alpha&wait=20", &[key]);
    finisher.join().unwrap();
    assert_eq!(code, 200, "{waited}");
    assert_eq!(waited["state"], "succeeded", "{waited}");
    assert_eq!(waited["job"]["jobId"], job);
    assert!(started.elapsed() < Duration::from_secs(15));

    let done = status(address, "alpha");
    assert_eq!(done["running"], Value::Null);
    let last = &done["last"];
    assert_eq!(
        (
            last["jobId"].clone(),
            last["state"].clone(),
            last["scope"].clone(),
            last["trigger"].clone()
        ),
        (
            json!(job),
            json!("succeeded"),
            json!("players"),
            json!("manual")
        )
    );
    assert_eq!(
        (last["groups"].clone(), last["captured"].clone()),
        (json!(12), json!(11))
    );
    assert_eq!(last["skipped"]["notPlayer"], 4);
    assert_eq!(
        (last["pruned"].clone(), last["vaultBytes"].clone()),
        (json!(3), json!(123456789))
    );
    assert!(last["finishedUnixMs"].is_u64());
    assert_eq!(done["capBlocked"], true);

    // Before a restart, with a wait that runs out: still `running`.
    let started = Instant::now();
    let (code, short) = post(
        address,
        "/v1/backup/capture-all?node=alpha&trigger=before-restart&wait=1",
        &[],
    );
    assert_eq!(
        (code, short["state"].clone()),
        (200, json!("running")),
        "{short}"
    );
    assert_eq!(short["job"]["request"]["trigger"], "before-restart");
    assert!(started.elapsed() >= Duration::from_millis(900));
    let before = short["job"]["jobId"].as_str().unwrap().to_owned();

    // Every server: alpha is busy, beta queues.
    let (code, every) = post(address, "/v1/backup/capture-all", &[]);
    assert_eq!(code, 201, "{every}");
    let jobs = every["jobs"].as_array().unwrap();
    assert_eq!(jobs.len(), 2, "{every}");
    assert_eq!(jobs[0]["node"], "alpha");
    assert_eq!(
        (jobs[0]["error"].clone(), jobs[0]["jobId"].clone()),
        (json!("capture-all-running"), json!(before))
    );
    assert_eq!(jobs[1]["node"], "beta");
    assert_eq!(jobs[1]["job"]["request"]["trigger"], "manual");
    let beta = status(address, "beta");
    assert_eq!(beta["running"]["jobId"], jobs[1]["job"]["jobId"]);

    // A failed job is `last` too, and the jobs list shows the kind.
    finish(
        &database,
        &before,
        "failed",
        json!({"error": "capture-all-vault-unavailable"}),
    );
    let after = status(address, "alpha");
    assert_eq!(
        (
            after["last"]["jobId"].clone(),
            after["last"]["state"].clone()
        ),
        (json!(before), json!("failed"))
    );
    assert_eq!(after["last"]["trigger"], "before-restart");
    assert_eq!(after["capBlocked"], false);
    let (code, _, list) = send(address, "GET", "/v1/backup/jobs?node=alpha", &[AUTH], "");
    assert_eq!(code, 200, "{list}");
    assert!(
        list["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["kind"] == "capture-all"),
        "{list}"
    );
}
