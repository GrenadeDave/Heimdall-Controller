//! L3-13 follow-up: `PUT /v1/refresh/settings` with the stored settings is a
//! no-op through the real Controller: 200 with `unchanged: true`, the same
//! revision, no new audit row and no configure jobs.

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command as Process, Stdio};
use std::time::{Duration, SystemTime};

const OPERATOR: &str = "refresh-http-operator-token-0123456789ab";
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

fn send(address: SocketAddr, method: &str, path: &str, body: Option<&Value>) -> (u16, Value) {
    let deadline = Duration::from_secs(30);
    let mut socket = TcpStream::connect_timeout(&address, deadline).unwrap();
    socket.set_read_timeout(Some(deadline)).unwrap();
    socket.set_write_timeout(Some(deadline)).unwrap();
    let text = body.map(Value::to_string).unwrap_or_default();
    let head = format!(
        "{method} {path} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {OPERATOR}\r\n\
         Content-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
        text.len()
    );
    socket.write_all(head.as_bytes()).unwrap();
    socket.write_all(text.as_bytes()).unwrap();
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

#[test]
fn putting_the_stored_settings_again_is_unchanged() {
    let stamp = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "heimdall-refresh-http-{}-{stamp}",
        std::process::id()
    ));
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
    let mut line = String::new();
    BufReader::new(child.0.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let address: SocketAddr = line
        .trim()
        .strip_prefix("listening=")
        .unwrap()
        .parse()
        .unwrap();

    let (status, current) = send(address, "GET", "/v1/refresh/settings", None);
    assert_eq!(status, 200, "{current}");
    let mut settings = current["settings"].clone();
    settings["enabled"] = json!(true);
    let body = json!({"revision": current["revision"], "settings": settings});

    let (status, first) = send(address, "PUT", "/v1/refresh/settings", Some(&body));
    assert_eq!(status, 200, "{first}");
    assert_eq!(first["unchanged"], json!(false));
    let revision = first["revision"].as_u64().unwrap();
    let (_, audit) = send(address, "GET", "/v1/refresh/audit", None);
    let rows = audit["audit"].as_array().map_or(0, Vec::len);

    // The same body twice more (a double click, then a retry with the old revision).
    let (status, again) = send(
        address,
        "PUT",
        "/v1/refresh/settings",
        Some(&json!({"revision": revision, "settings": settings})),
    );
    assert_eq!(status, 200, "{again}");
    assert_eq!(again["unchanged"], json!(true));
    assert_eq!(again["revision"].as_u64(), Some(revision));
    assert_eq!(again["configureJobs"], json!([]));
    let (status, retry) = send(address, "PUT", "/v1/refresh/settings", Some(&body));
    assert_eq!(status, 200, "{retry}");
    assert_eq!(retry["unchanged"], json!(true));
    assert_eq!(retry["revision"].as_u64(), Some(revision));

    let (_, audit) = send(address, "GET", "/v1/refresh/audit", None);
    assert_eq!(
        audit["audit"].as_array().map_or(0, Vec::len),
        rows,
        "no audit row for a no-op: {audit}"
    );
    let (_, stored) = send(address, "GET", "/v1/refresh/settings", None);
    assert_eq!(stored["revision"].as_u64(), Some(revision));

    // A real change is saved as before.
    settings["enabled"] = json!(false);
    let (status, changed) = send(
        address,
        "PUT",
        "/v1/refresh/settings",
        Some(&json!({"revision": revision, "settings": settings})),
    );
    assert_eq!(status, 200, "{changed}");
    assert_eq!(changed["unchanged"], json!(false));
    assert_eq!(changed["revision"].as_u64(), Some(revision + 1));
}
