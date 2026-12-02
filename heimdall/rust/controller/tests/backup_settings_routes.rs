//! L1-18: `GET/PUT /v1/backup/settings[?node=]` and the scheduler loop on the
//! real Controller binary (BACKUP-SCHEDULES.md §1, §6).
//!
//! - Operator only and `Cache-Control: no-store`; a refusal changes nothing.
//! - Defaults, then the cluster row, then a server's own row; each row has its
//!   own revision; a stale revision is `409 revision-conflict`; the same body
//!   again is `unchanged: true`; `settings: null` clears a server's row.
//! - A bad value names its field (`400 backup-settings-invalid`).
//! - Every change is audited, and everything survives a restart.
//! - The scheduler loop runs in the binary: after a restart, its first tick
//!   arms the server whose schedule is on (and runs nothing by itself).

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
    let mut child = Running(
        Process::new(env!("CARGO_BIN_EXE_heimdall-controller"))
            .args(["serve", "127.0.0.1:0"])
            .arg(scratch.join("authority.db"))
            .arg(CLUSTER)
            .arg("--operator-token-file")
            .arg(scratch.join("operator.token"))
            .env_remove("HEIMDALL_BACKUP_VAULT")
            .env_remove("HEIMDALL_BACKUP_VAULTS")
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
    token: Option<&str>,
    body: &str,
) -> (u16, bool, Value) {
    let deadline = Duration::from_secs(10);
    let mut socket = TcpStream::connect_timeout(&address, deadline).unwrap();
    socket.set_read_timeout(Some(deadline)).unwrap();
    let mut head = format!("{method} {path} HTTP/1.1\r\nHost: {address}\r\n");
    if let Some(token) = token {
        head.push_str(&format!("Authorization: Bearer {token}\r\n"));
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

fn put(address: SocketAddr, path: &str, body: Value) -> (u16, Value) {
    let (status, no_store, json) = send(address, "PUT", path, Some(OPERATOR), &body.to_string());
    assert!(no_store, "{path}");
    (status, json)
}

fn get(address: SocketAddr, path: &str) -> Value {
    let (status, no_store, json) = send(address, "GET", path, Some(OPERATOR), "");
    assert_eq!(status, 200, "{path}: {json}");
    assert!(no_store, "{path}");
    json
}

#[test]
fn backup_settings_routes_and_scheduler() {
    let stamp = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let scratch = Scratch(
        std::env::temp_dir().join(format!("heimdall-l1-backup-{}-{stamp}", std::process::id())),
    );
    std::fs::create_dir(&scratch.0).unwrap();
    std::fs::write(scratch.0.join("operator.token"), OPERATOR).unwrap();
    let (controller, address) = launch(&scratch.0);

    // Operator only.
    for (method, body) in [("GET", ""), ("PUT", r#"{"revision":0,"settings":{}}"#)] {
        let (status, no_store, json) = send(address, method, "/v1/backup/settings", None, body);
        assert_eq!(status, 401, "{method}");
        assert!(no_store);
        assert!(json["error"].is_string());
        let (status, _, _) = send(
            address,
            method,
            "/v1/backup/settings",
            Some("wrong-token-0123456789abcdef0123456789"),
            body,
        );
        assert_eq!(status, 401, "{method} wrong token");
    }

    // Defaults.
    let fresh = get(address, "/v1/backup/settings?node=alpha");
    assert_eq!(fresh["schema"], "heimdall.backup-settings.v1");
    assert_eq!(fresh["source"], "default");
    assert_eq!(fresh["revision"], 0);
    assert_eq!(
        fresh["settings"],
        json!({"schedule": {"mode": "off", "everyHours": 6, "dailyUtc": ["04:00"]},
               "beforeRestart": false, "withCleanup": true, "scope": "players",
               "keepCount": 5, "keepDays": 14, "vaultCapGiB": 0})
    );
    assert_eq!(fresh["scheduled"]["nextUnixMs"], Value::Null);

    // The cluster row: every 12 hours.
    let cluster = json!({"schedule": {"mode": "every", "everyHours": 12, "dailyUtc": ["04:00"]},
        "beforeRestart": true, "withCleanup": true, "scope": "players", "keepCount": 7, "keepDays": 30, "vaultCapGiB": 50});
    let (status, saved) = put(
        address,
        "/v1/backup/settings",
        json!({"revision": 0, "settings": cluster}),
    );
    assert_eq!(status, 200, "{saved}");
    assert_eq!(
        (saved["revision"].clone(), saved["unchanged"].clone()),
        (json!(1), json!(false))
    );
    assert_eq!(saved["key"], "backup");
    // Again: unchanged, no new revision (even with the old revision).
    let (status, again) = put(
        address,
        "/v1/backup/settings",
        json!({"revision": 0, "settings": cluster}),
    );
    assert_eq!(
        (
            status,
            again["revision"].clone(),
            again["unchanged"].clone()
        ),
        (200, json!(1), json!(true))
    );
    // A stale revision with a different body.
    let mut daily = cluster.clone();
    daily["schedule"] = json!({"mode": "daily", "everyHours": 6, "dailyUtc": ["16:30", "04:00"]});
    let (status, conflict) = put(
        address,
        "/v1/backup/settings",
        json!({"revision": 0, "settings": daily}),
    );
    assert_eq!(
        (
            status,
            conflict["error"].clone(),
            conflict["current"].clone()
        ),
        (409, json!("revision-conflict"), json!(1))
    );
    // L3's stub names it `revision`; both are sent.
    assert_eq!(conflict["revision"], 1);

    // Refusals name the field and change nothing.
    for (path, body, field) in [
        (
            "/v1/backup/settings",
            json!({"revision": 1, "settings": {"schedule": {"everyHours": 169}}}),
            "schedule.everyHours",
        ),
        (
            "/v1/backup/settings",
            json!({"revision": 1, "settings": {"schedule": {"dailyUtc": ["25:00"]}}}),
            "schedule.dailyUtc",
        ),
        (
            "/v1/backup/settings",
            json!({"revision": 1, "settings": {"keepCount": 0}}),
            "keepCount",
        ),
        (
            "/v1/backup/settings",
            json!({"revision": 1, "settings": {"vaultCapGiB": -1}}),
            "vaultCapGiB",
        ),
        (
            "/v1/backup/settings",
            json!({"revision": 1, "settings": {"scope": "all"}}),
            "scope",
        ),
        (
            "/v1/backup/settings",
            json!({"revision": 1, "settings": {"surprise": true}}),
            "surprise",
        ),
        ("/v1/backup/settings", json!({"revision": 1}), "settings"),
        ("/v1/backup/settings", json!({"settings": null}), "revision"),
        (
            "/v1/backup/settings?node=..%2Fx",
            json!({"revision": 0, "settings": null}),
            "node",
        ),
    ] {
        let (status, refused) = put(address, path, body.clone());
        assert_eq!(status, 400, "{body}");
        assert_eq!(refused["error"], "backup-settings-invalid");
        assert_eq!(refused["field"], field, "{body}");
        assert!(refused["message"].as_str().is_some_and(|m| !m.is_empty()));
    }
    assert_eq!(get(address, "/v1/backup/settings")["revision"], 1);

    // alpha's own row wins; beta keeps the cluster row.
    let (status, alpha) = put(
        address,
        "/v1/backup/settings?node=alpha",
        json!({"revision": 0, "settings": daily}),
    );
    assert_eq!(
        (status, alpha["revision"].clone(), alpha["source"].clone()),
        (200, json!(1), json!("node"))
    );
    assert_eq!(alpha["key"], "backup:alpha");
    assert_eq!(
        alpha["settings"]["schedule"]["dailyUtc"],
        json!(["04:00", "16:30"])
    );
    let beta = get(address, "/v1/backup/settings?node=beta");
    assert_eq!(
        (beta["source"].clone(), beta["revision"].clone()),
        (json!("cluster"), json!(0))
    );
    assert_eq!(beta["settings"]["keepCount"], 7);
    assert_eq!(get(address, "/v1/backup/settings")["source"], "cluster");

    // Clear alpha's row: back to the cluster row, at a new revision.
    let (status, cleared) = put(
        address,
        "/v1/backup/settings?node=alpha",
        json!({"revision": 1, "settings": null}),
    );
    assert_eq!(
        (
            status,
            cleared["revision"].clone(),
            cleared["source"].clone()
        ),
        (200, json!(2), json!("cluster"))
    );
    assert_eq!(cleared["nodeValue"], Value::Null);
    let (_, again) = put(
        address,
        "/v1/backup/settings?node=alpha",
        json!({"revision": 0, "settings": null}),
    );
    assert_eq!(again["unchanged"], true);
    // And set it again for the scheduler check below.
    let (status, _) = put(
        address,
        "/v1/backup/settings?node=alpha",
        json!({"revision": 2, "settings": daily}),
    );
    assert_eq!(status, 200);

    // Audited, newest first.
    let audit = get(address, "/v1/backup/settings/audit");
    let entries: Vec<(String, String)> = audit["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["action"].as_str().unwrap().to_owned(),
                e["node"].as_str().unwrap_or("-").to_owned(),
            )
        })
        .collect();
    let expected: Vec<(String, String)> = [
        ("saved", "alpha"),
        ("cleared", "alpha"),
        ("saved", "alpha"),
        ("saved", "-"),
    ]
    .iter()
    .map(|(a, n)| (a.to_string(), n.to_string()))
    .collect();
    assert_eq!(entries, expected);
    assert_eq!(audit["entries"][0]["actor"], "operator");

    // Restart: everything is still there, and the scheduler's first tick arms
    // alpha (daily) and beta (every 12 h from the cluster row), running nothing.
    drop(controller);
    let (_controller, address) = launch(&scratch.0);
    let deadline = Instant::now() + Duration::from_secs(20);
    let alpha = loop {
        let alpha = get(address, "/v1/backup/settings?node=alpha");
        if alpha["scheduled"]["armedUnixMs"].is_u64() || Instant::now() > deadline {
            break alpha;
        }
        std::thread::sleep(Duration::from_millis(250));
    };
    assert_eq!(
        (alpha["source"].clone(), alpha["revision"].clone()),
        (json!("node"), json!(3))
    );
    assert_eq!(alpha["settings"]["schedule"]["mode"], "daily");
    let armed = alpha["scheduled"]["armedUnixMs"]
        .as_u64()
        .expect("the scheduler armed alpha");
    assert_eq!(alpha["scheduled"]["lastStartUnixMs"], Value::Null);
    let next = alpha["scheduled"]["nextUnixMs"].as_u64().unwrap();
    assert!(next > armed && next <= armed + 24 * 60 * 60 * 1000);
    let minute_of_day = (next / 60_000) % (24 * 60);
    assert!(
        minute_of_day == 4 * 60 || minute_of_day == 16 * 60 + 30,
        "{next}"
    );
    // beta has no row of its own and no vault or presence: the loop does not know it.
    assert_eq!(
        get(address, "/v1/backup/settings?node=beta")["scheduled"]["armedUnixMs"],
        Value::Null
    );
    assert_eq!(get(address, "/v1/backup/settings")["revision"], 1);
}
