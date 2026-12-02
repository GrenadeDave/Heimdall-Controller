//! L1-11: the restart lobby on the real Controller binary.
//!
//! - Without `--player-transfer` every lobby route answers 404.
//! - Settings are operator only, checked, and survive a Controller restart.
//! - A planned restart: `draining` makes move-to-lobby orders for the home
//!   node's players, the drain finishes when they are acknowledged, the lobby
//!   shows notices, `ready` makes move-home orders, and the holds close when
//!   the players are back home.
//! - Not one row of the database changes during the whole flow: only
//!   connections move, never characters.

use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command as Process, Stdio};
use std::time::{Duration, Instant, SystemTime};

const OPERATOR: &str = "l1-lobby-operator-token-0123456789abcdef";
const CLUSTER: &str = "00000000000000000000000000000001";
const A: &str = "76561198000000101";
const B: &str = "76561198000000102";
const HOME_ADDRESS: &str = "127.0.0.1:27116";
const LOBBY_ADDRESS: &str = "127.0.0.1:27118";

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
    transfer: bool,
}

fn launch(scratch: &Path, transfer: bool) -> (Running, SocketAddr) {
    let mut command = Process::new(env!("CARGO_BIN_EXE_heimdall-controller"));
    command
        .args(["serve", "127.0.0.1:0"])
        .arg(scratch.join("authority.db"))
        .arg(CLUSTER)
        .arg("--operator-token-file")
        .arg(scratch.join("operator.token"))
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if transfer {
        command.arg("--player-transfer");
    }
    let mut child = Running(command.spawn().unwrap());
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

fn start(label: &str, transfer: bool) -> Lab {
    let stamp = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "heimdall-l1-lobby-{label}-{}-{stamp}",
        std::process::id()
    ));
    std::fs::create_dir(&path).unwrap();
    let scratch = Scratch(path);
    std::fs::write(scratch.0.join("operator.token"), OPERATOR).unwrap();
    let (child, address) = launch(&scratch.0, transfer);
    Lab {
        child,
        address,
        scratch,
        transfer,
    }
}

impl Lab {
    fn restart(&mut self) {
        let _ = self.child.0.kill();
        let _ = self.child.0.wait();
        let (child, address) = launch(&self.scratch.0, self.transfer);
        self.child = child;
        self.address = address;
    }

    fn call(&self, method: &str, path: &str, token: &str, body: Option<Value>) -> (u16, Value) {
        let body = body.map(|body| body.to_string()).unwrap_or_default();
        let mut reply = send(self.address, method, path, token, &body);
        for _ in 0..3 {
            if reply.0 != 503 && reply.0 != 504 {
                break;
            }
            std::thread::sleep(Duration::from_millis(500));
            reply = send(self.address, method, path, token, &body);
        }
        reply
    }

    fn enroll(&self, node: &str, session: u128) -> String {
        let (status, body) = self.call(
            "POST",
            "/v1/nodes/enroll",
            OPERATOR,
            Some(json!({
                "node": node,
                "world": format!("{:032x}", 6),
                "session": format!("{session:032x}"),
            })),
        );
        assert_eq!(status, 200, "{body}");
        body["credential"].as_str().unwrap().to_string()
    }

    fn presence(&self, token: &str, players: &[&str]) {
        let players: Vec<Value> = players
            .iter()
            .map(
                |steam| json!({"steamId": steam, "name": "p", "factionTag": "", "joinedUnixMs": 1}),
            )
            .collect();
        let (status, body) = self.call(
            "POST",
            "/v1/presence",
            token,
            Some(json!({"schema": "heimdall.presence-report.v1", "reason": "refresh", "players": players})),
        );
        assert_eq!(status, 200, "{body}");
    }

    fn lifecycle(&self, node: &str, event: &str) -> Value {
        let (status, body) = self.call(
            "POST",
            &format!("/v1/lobby/nodes/{node}/lifecycle"),
            OPERATOR,
            Some(json!({"event": event, "boot": "test"})),
        );
        assert_eq!(status, 200, "{body}");
        body
    }

    fn orders(&self, token: &str) -> Value {
        let (status, body) = self.call("GET", "/v1/lobby/orders", token, None);
        assert_eq!(status, 200, "{body}");
        body
    }

    fn ack_all(&self, token: &str, orders: &Value) {
        let acks: Vec<Value> = orders["moves"]
            .as_array()
            .unwrap()
            .iter()
            .map(|order| json!({"order": order["order"], "sent": true}))
            .collect();
        let (status, body) = self.call(
            "POST",
            "/v1/lobby/orders/ack",
            token,
            Some(json!({"schema": "heimdall.lobby-ack.v1", "orders": acks})),
        );
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["applied"], acks.len(), "{body}");
    }
}

fn send(address: SocketAddr, method: &str, path: &str, token: &str, body: &str) -> (u16, Value) {
    let deadline = Duration::from_secs(10);
    let mut socket = TcpStream::connect_timeout(&address, deadline).unwrap();
    socket.set_read_timeout(Some(deadline)).unwrap();
    let auth = if token.is_empty() {
        String::new()
    } else {
        format!("Authorization: Bearer {token}\r\n")
    };
    write!(
        socket,
        "{method} {path} HTTP/1.1\r\nHost: {address}\r\n{auth}Content-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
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

/// Every row of every table, as text.
fn every_row(path: &Path) -> BTreeMap<String, Vec<String>> {
    let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let tables: Vec<String> = connection
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let mut out = BTreeMap::new();
    for table in tables {
        let mut statement = connection
            .prepare(&format!("SELECT * FROM \"{table}\""))
            .unwrap();
        let columns = statement.column_count();
        let rows: Vec<String> = statement
            .query_map([], |row| {
                let mut text = String::new();
                for column in 0..columns {
                    let value: rusqlite::types::Value = row.get(column)?;
                    text.push_str(&format!("{value:?}|"));
                }
                Ok(text)
            })
            .unwrap()
            .map(Result::unwrap)
            .collect();
        out.insert(table, rows);
    }
    out
}

fn settings() -> Value {
    json!({
        "schema": "heimdall.lobby-settings.v1",
        "enabled": true,
        "lobbyNode": "lobby",
        "timeoutSeconds": 900,
        "addresses": {"home": HOME_ADDRESS, "lobby": LOBBY_ADDRESS},
    })
}

#[test]
fn lobby_routes_are_off_without_player_transfer() {
    let lab = start("off", false);
    for (method, path) in [
        ("GET", "/v1/lobby"),
        ("GET", "/v1/lobby/settings"),
        ("GET", "/v1/lobby/orders"),
        ("GET", "/v1/lobby/nodes/home/drain"),
    ] {
        let (status, body) = lab.call(method, path, OPERATOR, None);
        assert_eq!(status, 404, "{path}: {body}");
        assert_eq!(body["error"], "player-transfer-disabled", "{path}");
    }
    let (status, _) = lab.call("PUT", "/v1/lobby/settings", OPERATOR, Some(settings()));
    assert_eq!(status, 404);
}

#[test]
fn settings_are_operator_only_checked_and_kept() {
    let mut lab = start("settings", true);
    let node = lab.enroll("home", 0x51);
    let (status, body) = lab.call("GET", "/v1/lobby/settings", OPERATOR, None);
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["enabled"], false);
    assert_eq!(body["timeoutSeconds"], 900);
    let (status, body) = lab.call("PUT", "/v1/lobby/settings", &node, Some(settings()));
    assert_eq!(status, 403, "{body}");
    let (status, _) = lab.call("PUT", "/v1/lobby/settings", "", Some(settings()));
    assert_eq!(status, 401);
    let mut bad = settings();
    bad["timeoutSeconds"] = json!(5);
    let (status, body) = lab.call("PUT", "/v1/lobby/settings", OPERATOR, Some(bad));
    assert_eq!(
        (status, body["error"].as_str()),
        (400, Some("timeout-out-of-range"))
    );
    let mut bad = settings();
    bad["addresses"] = json!({"home": HOME_ADDRESS});
    let (status, body) = lab.call("PUT", "/v1/lobby/settings", OPERATOR, Some(bad));
    assert_eq!(
        (status, body["error"].as_str()),
        (400, Some("lobby-node-unknown-address"))
    );
    let (status, body) = lab.call("PUT", "/v1/lobby/settings", OPERATOR, Some(settings()));
    assert_eq!(status, 200, "{body}");
    lab.restart();
    let (status, body) = lab.call("GET", "/v1/lobby/settings", OPERATOR, None);
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["enabled"], true);
    assert_eq!(body["addresses"]["lobby"], LOBBY_ADDRESS);
    // Node routes refuse the operator, and operator routes refuse a node.
    let (status, _) = lab.call("GET", "/v1/lobby/orders", OPERATOR, None);
    assert_eq!(status, 403);
    let node = lab.enroll("home", 0x52);
    let (status, _) = lab.call("GET", "/v1/lobby", &node, None);
    assert_eq!(status, 403);
}

#[test]
fn a_planned_restart_round_trip_moves_connections_and_never_a_row() {
    let lab = start("flow", true);
    let home = lab.enroll("home", 0x61);
    let lobby = lab.enroll("lobby", 0x62);
    let (status, body) = lab.call("PUT", "/v1/lobby/settings", OPERATOR, Some(settings()));
    assert_eq!(status, 200, "{body}");
    lab.presence(&home, &[A, B]);
    lab.presence(&lobby, &[]);
    let before = every_row(&lab.scratch.0.join("authority.db"));

    // Countdown over: the supervisor reports draining.
    let reply = lab.lifecycle("home", "draining");
    assert_eq!(reply["players"], 2, "{reply}");
    assert_eq!(reply["waitSeconds"], 20);
    let (_, drain) = lab.call("GET", "/v1/lobby/nodes/home/drain", OPERATOR, None);
    assert_eq!(drain["done"], false, "{drain}");
    // Only home's plugin is asked to send, and to the lobby's address.
    assert!(lab.orders(&lobby)["moves"].as_array().unwrap().is_empty());
    let orders = lab.orders(&home);
    let moves = orders["moves"].as_array().unwrap();
    assert_eq!(moves.len(), 2, "{orders}");
    assert!(
        moves
            .iter()
            .all(|m| m["address"] == LOBBY_ADDRESS && m["kind"] == "to-lobby")
    );
    // The lobby node cannot acknowledge home's orders.
    let (_, wrong) = lab.call(
        "POST",
        "/v1/lobby/orders/ack",
        &lobby,
        Some(json!({"schema": "heimdall.lobby-ack.v1", "orders": [{"order": moves[0]["order"], "sent": true}]})),
    );
    assert_eq!(wrong["applied"], 0, "{wrong}");
    lab.ack_all(&home, &orders);
    let (_, drain) = lab.call("GET", "/v1/lobby/nodes/home/drain", OPERATOR, None);
    assert_eq!(drain["done"], true, "{drain}");
    assert_eq!(drain["sent"], 2);

    // Home is down; the players are on the lobby and see the notice.
    lab.lifecycle("home", "restarting");
    lab.presence(&home, &[]);
    lab.presence(&lobby, &[A, B]);
    let orders = lab.orders(&lobby);
    let notices = orders["notices"].as_array().unwrap();
    assert_eq!(notices.len(), 2, "{orders}");
    assert!(notices[0]["text"].as_str().unwrap().contains("restarting"));
    assert!(orders["moves"].as_array().unwrap().is_empty());

    // Ready: the lobby's plugin sends them home.
    lab.lifecycle("home", "ready");
    let orders = lab.orders(&lobby);
    let moves = orders["moves"].as_array().unwrap();
    assert_eq!(moves.len(), 2, "{orders}");
    assert!(
        moves
            .iter()
            .all(|m| m["address"] == HOME_ADDRESS && m["kind"] == "home")
    );
    lab.ack_all(&lobby, &orders);

    // Back home: within a few ticks every hold closes as returned.
    lab.presence(&lobby, &[]);
    lab.presence(&home, &[A, B]);
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let (status, state) = lab.call("GET", "/v1/lobby", OPERATOR, None);
        assert_eq!(status, 200, "{state}");
        if state["held"].as_array().unwrap().is_empty() {
            let recent = state["recent"].as_array().unwrap();
            assert_eq!(recent.len(), 2, "{state}");
            assert!(recent.iter().all(|r| r["outcome"] == "returned"), "{state}");
            assert!(state["alerts"].as_array().unwrap().is_empty(), "{state}");
            break;
        }
        assert!(Instant::now() < deadline, "holds never closed: {state}");
        std::thread::sleep(Duration::from_millis(500));
    }

    // Nothing was written: no character, no authority row, no audit row.
    assert_eq!(before, every_row(&lab.scratch.0.join("authority.db")));
}
