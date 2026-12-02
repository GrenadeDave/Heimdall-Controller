use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command as Process, Stdio};
use std::time::{Duration, SystemTime};

const OBSERVATION: &str =
    include_str!("../../../../verification/fixtures/cleanup-observation.v1.json");
const CAPTURED: u64 = 1_760_000_000_000;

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

fn request(address: SocketAddr, path: &str) -> (u16, String) {
    let deadline = Duration::from_secs(4);
    let mut socket = TcpStream::connect_timeout(&address, deadline).unwrap();
    socket.set_read_timeout(Some(deadline)).unwrap();
    socket.set_write_timeout(Some(deadline)).unwrap();
    write!(
        socket,
        "GET {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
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
    (status, body.into())
}

fn fixture_policy() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../verification/fixtures/cleanup-policy.v1.json")
        .canonicalize()
        .expect("policy fixture exists")
}

#[test]
fn preview_reads_the_shared_fixture_and_sees_player_movement_between_requests() {
    let stamp = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "heimdall-cleanup-preview-{}-{stamp}",
        std::process::id()
    ));
    std::fs::create_dir(&path).unwrap();
    let scratch = Scratch(path);
    let observation_path = scratch.0.join("cleanup-observation.json");
    std::fs::write(&observation_path, OBSERVATION).unwrap();

    let mut child = Running(
        Process::new(env!("CARGO_BIN_EXE_heimdall-controller"))
            .args(["serve", "127.0.0.1:0"])
            .arg(scratch.0.join("authority.db"))
            .arg("00000000000000000000000000000001")
            .arg("--cleanup-observation")
            .arg(&observation_path)
            .arg("--cleanup-policy")
            .arg(fixture_policy())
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

    let route = format!("/v1/cleanup/preview?at={CAPTURED}");
    let (status, body) = request(address, &route);
    assert_eq!(status, 200, "{body}");
    let response: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(response["contract"], "heimdall.cleanup.preview");
    assert_eq!(response["schemaVersion"], 1);
    assert_eq!(response["snapshotAgeMs"], 0);
    assert_eq!(response["snapshotStale"], false);
    assert_eq!(response["source"]["nodeId"], "node-a");
    assert_eq!(response["source"]["sessionId"], "session-17");
    assert_eq!(response["preview"]["policyId"], "policy-fixture-grids");
    assert_eq!(response["preview"]["counts"]["matched"], 1);
    assert_eq!(response["preview"]["counts"]["excluded"], 2);
    let scrap = response["preview"]["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|candidate| candidate["subjectId"] == "group-scrap")
        .unwrap();
    assert_eq!(scrap["action"], "remove");

    let mut moved: Value = serde_json::from_str(OBSERVATION).unwrap();
    moved["snapshot"]["players"][0]["position"] = json!([1050.0, 0.0, 0.0]);
    std::fs::write(
        &observation_path,
        serde_json::to_string_pretty(&moved).unwrap(),
    )
    .unwrap();

    let (status, body) = request(address, &route);
    assert_eq!(status, 200, "{body}");
    let response: Value = serde_json::from_str(&body).unwrap();
    let scrap = response["preview"]["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|candidate| candidate["subjectId"] == "group-scrap")
        .unwrap();
    assert_eq!(scrap["action"], "excluded");
    assert_eq!(scrap["reasons"][0]["code"], "player-in-range");
    assert_eq!(response["preview"]["counts"]["matched"], 0);

    moved["clusterId"] = json!("00000000000000000000000000000002");
    moved["snapshot"]["clusterId"] = json!("00000000000000000000000000000002");
    std::fs::write(
        &observation_path,
        serde_json::to_string_pretty(&moved).unwrap(),
    )
    .unwrap();
    let (status, body) = request(address, &route);
    assert_eq!(status, 409, "{body}");
    assert!(body.contains("cleanup-cluster-mismatch"));
}
