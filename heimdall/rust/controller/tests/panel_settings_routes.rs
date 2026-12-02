//! L7-07a: `GET/PUT /v1/panel/settings` on the real Controller binary.
//!
//! - Operator only: no credential is refused, and nothing is written.
//! - `PUT` with no node writes the cluster default (row `panel`); `?node=`
//!   writes that node's own value (row `panel:<node>`).
//! - `GET ?node=` gives the effective value and where it came from: node,
//!   cluster or default (Fix on, Games off).
//! - A bad node or body is refused and changes nothing.
//! - Every save is in the command audit (`settings.put`), and survives a restart.

use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command as Process, Stdio};
use std::time::{Duration, SystemTime};

const OPERATOR: &str = "l7-operator-token-0123456789abcdef0123";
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

fn send(
    address: SocketAddr,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: &str,
) -> (u16, Value) {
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
    // Chunked or plain: take the JSON object in the body.
    let json = body
        .find('{')
        .and_then(|start| body.rfind('}').map(|end| &body[start..=end]))
        .and_then(|text| serde_json::from_str(text).ok())
        .unwrap_or(Value::Null);
    (status, json)
}

fn rows(database: &Path) -> Vec<(String, String)> {
    let connection =
        Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let mut statement = connection
        .prepare("SELECT key, value FROM command_settings WHERE key = 'panel' OR key LIKE 'panel:%' ORDER BY key")
        .unwrap();
    statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

#[test]
fn panel_settings_routes() {
    let stamp = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let scratch = Scratch(
        std::env::temp_dir().join(format!("heimdall-l7-panel-{}-{stamp}", std::process::id())),
    );
    std::fs::create_dir(&scratch.0).unwrap();
    std::fs::write(scratch.0.join("operator.token"), OPERATOR).unwrap();
    let database = scratch.0.join("authority.db");
    let (mut child, mut address) = launch(&scratch.0);

    // Defaults before anything is saved.
    let (status, body) = send(
        address,
        "GET",
        "/v1/panel/settings?node=alpha",
        Some(OPERATOR),
        "",
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["source"], "default");
    assert_eq!(
        body["settings"],
        json!({"fixEnabled": true, "gamesEnabled": false})
    );
    assert_eq!(body["takesEffect"], "next-start");

    // Refusals change nothing.
    let good = r#"{"fixEnabled":false,"gamesEnabled":true}"#;
    assert_eq!(
        send(address, "PUT", "/v1/panel/settings?node=alpha", None, good).0,
        401
    );
    assert_eq!(send(address, "GET", "/v1/panel/settings", None, "").0, 401);
    assert_eq!(
        send(
            address,
            "PUT",
            "/v1/panel/settings?node=..%2Fx",
            Some(OPERATOR),
            good
        )
        .0,
        400
    );
    for bad in [
        r#"{"fixEnabled":false}"#,
        r#"{"fixEnabled":"no","gamesEnabled":true}"#,
        r#"{"fixEnabled":false,"gamesEnabled":true,"x":1}"#,
        "nope",
    ] {
        assert_eq!(
            send(
                address,
                "PUT",
                "/v1/panel/settings?node=alpha",
                Some(OPERATOR),
                bad
            )
            .0,
            400,
            "{bad}"
        );
    }
    assert!(rows(&database).is_empty());

    // The cluster default: Games on for every node.
    let (status, body) = send(
        address,
        "PUT",
        "/v1/panel/settings",
        Some(OPERATOR),
        r#"{"fixEnabled":true,"gamesEnabled":true}"#,
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["key"], "panel");
    assert_eq!(body["source"], "cluster");
    // One node's own value: Fix off there.
    let (status, body) = send(
        address,
        "PUT",
        "/v1/panel/settings?node=alpha",
        Some(OPERATOR),
        good,
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["key"], "panel:alpha");
    assert_eq!(body["source"], "node");
    assert_eq!(
        body["settings"],
        json!({"fixEnabled": false, "gamesEnabled": true})
    );
    assert_eq!(
        rows(&database),
        [
            (
                "panel".to_string(),
                r#"{"fixEnabled":true,"gamesEnabled":true}"#.to_string()
            ),
            (
                "panel:alpha".to_string(),
                r#"{"fixEnabled":false,"gamesEnabled":true}"#.to_string()
            ),
        ]
    );

    // Audited as operator settings writes.
    let (status, audit) = send(
        address,
        "GET",
        "/v1/commands/audit?after=0&limit=50",
        Some(OPERATOR),
        "",
    );
    assert_eq!(status, 200, "{audit}");
    let targets: Vec<String> = audit["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["command"] == "settings.put")
        .map(|entry| entry["target"].as_str().unwrap_or_default().to_string())
        .collect();
    assert_eq!(
        targets.iter().filter(|t| t.as_str() == "panel").count(),
        1,
        "{audit}"
    );
    assert_eq!(
        targets
            .iter()
            .filter(|t| t.as_str() == "panel:alpha")
            .count(),
        1,
        "{audit}"
    );

    // L7-07b: the optional spawn point and keep limit, checked and stored with the switches.
    let with_spawn = r#"{"fixEnabled":false,"gamesEnabled":true,"spawn":{"x":10000,"y":10000,"z":10000},"keepLimitHours":24}"#;
    for (bad, field) in [
        (
            r#"{"fixEnabled":true,"gamesEnabled":false,"spawn":{"x":2e9,"y":0,"z":0}}"#,
            "spawn",
        ),
        (
            r#"{"fixEnabled":true,"gamesEnabled":false,"keepLimitHours":500}"#,
            "keepLimitHours",
        ),
    ] {
        let (status, body) = send(
            address,
            "PUT",
            "/v1/panel/settings?node=alpha",
            Some(OPERATOR),
            bad,
        );
        assert_eq!(
            (status, body["field"].as_str()),
            (400, Some(field)),
            "{body}"
        );
    }
    let (status, body) = send(
        address,
        "PUT",
        "/v1/panel/settings?node=alpha",
        Some(OPERATOR),
        with_spawn,
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body["settings"]["spawn"],
        json!({"x": 10000.0, "y": 10000.0, "z": 10000.0})
    );
    assert_eq!(body["settings"]["keepLimitHours"], 24);

    // Survives a restart; another node falls back to the cluster default.
    drop(child);
    (child, address) = launch(&scratch.0);
    let (_, alpha) = send(
        address,
        "GET",
        "/v1/panel/settings?node=alpha",
        Some(OPERATOR),
        "",
    );
    assert_eq!(alpha["source"], "node");
    assert_eq!(alpha["settings"]["fixEnabled"], false);
    assert_eq!(alpha["settings"]["keepLimitHours"], 24);
    let (_, beta) = send(
        address,
        "GET",
        "/v1/panel/settings?node=beta",
        Some(OPERATOR),
        "",
    );
    assert_eq!(beta["source"], "cluster");
    assert_eq!(
        beta["settings"],
        json!({"fixEnabled": true, "gamesEnabled": true})
    );
    drop(child);
}
