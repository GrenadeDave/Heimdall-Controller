use heimdall_authority::{ClusterId, GridKey, LogicalGridId, NodeId, Owner, OwnerEpoch};
use heimdall_controller::{AuthorityStore, Command};
use heimdall_sector::{ArrivalReservation, RESERVATION_SCHEMA_VERSION, ReservationSnapshot};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::num::NonZeroU128;
use std::path::PathBuf;
use std::process::{Child, Command as Process, Stdio};
use std::time::{Duration, SystemTime};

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

const OPERATOR_TOKEN: &str = "test-operator-token-0123456789abcdef";

fn request(address: SocketAddr, method: &str, path: &str) -> (u16, String) {
    request_as(address, method, path, Some(OPERATOR_TOKEN))
}

/// A busy Controller answers 503 (queue full) or 504 (store deadline). The
/// plugins' contract is to resend the same bytes, which replays: request IDs
/// make writes idempotent, a lost enroll reply re-issues, and reads have no
/// effect. Tests do the same, so a loaded machine slows them, never fails them.
fn request_as(address: SocketAddr, method: &str, path: &str, token: Option<&str>) -> (u16, String) {
    let mut reply = request_as_once(address, method, path, token);
    for backoff in [500, 1000, 2000, 4000] {
        if reply.0 != 503 && reply.0 != 504 {
            break;
        }
        std::thread::sleep(Duration::from_millis(backoff));
        reply = request_as_once(address, method, path, token);
    }
    reply
}

fn request_as_once(
    address: SocketAddr,
    method: &str,
    path: &str,
    token: Option<&str>,
) -> (u16, String) {
    let authorization = token
        .map(|token| format!("Authorization: Bearer {token}\r\n"))
        .unwrap_or_default();
    // Longer than the Controller's 15 s read deadline.
    let deadline = Duration::from_secs(40);
    let mut socket = TcpStream::connect_timeout(&address, deadline).unwrap();
    socket.set_read_timeout(Some(deadline)).unwrap();
    socket.set_write_timeout(Some(deadline)).unwrap();
    write!(socket, "{method} {path} HTTP/1.1\r\nHost: {address}\r\n{authorization}Connection: close\r\nContent-Length: 0\r\n\r\n").unwrap();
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

#[test]
fn routes_read_the_authority_database_and_refuse_mutation() {
    let stamp = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "heimdall-diagnostics-{}-{stamp}",
        std::process::id()
    ));
    std::fs::create_dir(&path).unwrap();
    let scratch = Scratch(path);
    let database = scratch.0.join("authority.db");
    let id = |value| NonZeroU128::new(value).unwrap();
    let cluster = ClusterId(id(1));
    let grid = GridKey {
        cluster,
        logical_id: LogicalGridId(id(17)),
    };
    let owner = Owner {
        node: NodeId::new("alpha").unwrap(),
        epoch: OwnerEpoch(u64::MAX),
    };
    {
        let mut store = AuthorityStore::open(&database, cluster).unwrap();
        store
            .apply(grid, 0, id(21), Command::Register(&owner))
            .unwrap();
        store
            .save_reservations(
                "node-a",
                0,
                &ReservationSnapshot {
                    schema_version: RESERVATION_SCHEMA_VERSION,
                    max_reservations: 4,
                    reservations: vec![ArrivalReservation {
                        request_id: 9,
                        gate_id: "gate-1".into(),
                        principal: "player-1".into(),
                        arrival: [100_000.0, 0.0, 0.0],
                        radius: 100.0,
                        expires_at: 120,
                    }],
                },
            )
            .unwrap();
    }

    let plan_path = scratch.0.join("sector-plan.json");
    std::fs::write(
        &plan_path,
        json!({
            "schemaVersion": 1,
            "units": "km",
            "host": { "nodeId": "node-a" },
            "universe": {
                "bodies": [{
                    "id": "earth",
                    "kind": "planet",
                    "name": "earth",
                    "position": [0.0, 0.0, 0.0],
                    "radius": 5.0
                }],
                "sectors": [
                    {
                        "id": "root",
                        "kind": "sphere",
                        "name": "root",
                        "owner": "node-a",
                        "position": [0.0, 0.0, 0.0],
                        "radius": 20.0
                    },
                    {
                        "id": "far",
                        "kind": "box",
                        "name": "far",
                        "owner": "node-b",
                        "position": [100.0, 0.0, 0.0],
                        "size": [20.0, 20.0, 20.0]
                    }
                ]
            }
        })
        .to_string(),
    )
    .unwrap();

    let executable = env!("CARGO_BIN_EXE_heimdall-controller");
    let cluster_hex = format!("{:032x}", cluster.0);
    let refused = Process::new(executable)
        .args(["serve", "0.0.0.0:0"])
        .arg(scratch.0.join("refused.db"))
        .arg(&cluster_hex)
        .output()
        .unwrap();
    assert!(!refused.status.success());
    assert!(!scratch.0.join("refused.db").exists());

    let token_path = scratch.0.join("operator.token");
    std::fs::write(&token_path, OPERATOR_TOKEN).unwrap();
    let mut child = Running(
        Process::new(executable)
            .args(["serve", "127.0.0.1:0"])
            .arg(&database)
            .arg(&cluster_hex)
            .arg("--operator-token-file")
            .arg(&token_path)
            .arg("--sector-plan")
            .arg(&plan_path)
            .arg("--sector-revision")
            .arg("7")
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
    let (status, response) = request(address, "GET", "/health");
    let health: Value = serde_json::from_str(&response).unwrap();
    assert_eq!(status, 200);
    assert_eq!(health["authority_database"], "ready");
    assert_eq!(health["game_writes_enabled"], false);

    let (status, response) = request(address, "GET", "/v1/sector");
    let sector: Value = serde_json::from_str(&response).unwrap();
    assert_eq!(status, 200);
    assert_eq!(sector["revision"], 7);
    assert_eq!(sector["rootNode"], "node-a");
    assert_eq!(sector["rootSector"], "root");
    assert_eq!(sector["sectors"].as_array().unwrap().len(), 2);

    let (status, response) = request(address, "GET", "/v1/atlas");
    let atlas: Value = serde_json::from_str(&response).unwrap();
    assert_eq!(status, 200);
    assert_eq!(atlas["schemaVersion"], 1);
    assert_eq!(atlas["topology"]["revision"], 7);
    assert_eq!(atlas["topology"]["world"]["identity"], "unknown");
    assert_eq!(atlas["topology"]["sectors"].as_array().unwrap().len(), 2);
    assert!(atlas["topology"]["sectors"][0].get("players").is_none());
    assert_eq!(
        atlas["presence"]["reason"],
        "players-not-attributed-to-sector"
    );
    assert_eq!(atlas["relayHealth"]["state"], "unavailable");
    assert_eq!(atlas["relayHealth"]["extension"]["status"], "reserved");
    assert_eq!(request(address, "POST", "/v1/atlas").0, 405);

    let (status, response) = request(address, "GET", "/v1/route?x=100000&y=0&z=0");
    let routed: Value = serde_json::from_str(&response).unwrap();
    assert_eq!(status, 200);
    assert_eq!(routed["sectorId"], "far");
    assert_eq!(routed["owner"], "node-b");
    assert_eq!(request(address, "GET", "/v1/route?x=500000&y=0&z=0").0, 404);
    assert_eq!(request(address, "GET", "/v1/route?x=bad&y=0&z=0").0, 400);

    let route = format!("/v1/authority/{:032x}", grid.logical_id.0);
    let (status, response) = request(address, "GET", &route);
    let authority: Value = serde_json::from_str(&response).unwrap();
    assert_eq!(status, 200);
    assert_eq!(authority["owner_node"], "alpha");
    assert_eq!(authority["owner_epoch"], u64::MAX.to_string());
    assert_eq!(authority["revision"], "1");
    assert_eq!(request(address, "GET", "/v1/authority/invalid").0, 400);
    assert_eq!(request_as(address, "GET", &route, None).0, 401);
    assert_eq!(
        request_as(
            address,
            "GET",
            &route,
            Some("wrong-token-wrong-token-wrong-token")
        )
        .0,
        401
    );
    assert_eq!(
        request_as(address, "GET", "/v1/reservations/node-a", None).0,
        401
    );
    assert_eq!(
        request(
            address,
            "GET",
            "/v1/authority/00000000000000000000000000000099"
        )
        .0,
        404
    );
    assert_eq!(request(address, "POST", &route).0, 405);

    let (status, response) = request(address, "GET", "/v1/reservations/node-a");
    let reservations: Value = serde_json::from_str(&response).unwrap();
    assert_eq!(status, 200);
    assert_eq!(reservations["node"], "node-a");
    assert_eq!(reservations["revision"], "1");
    assert_eq!(reservations["snapshot"]["reservations"][0]["requestId"], 9);
    assert_eq!(request(address, "GET", "/v1/reservations/node-b").0, 404);
    assert_eq!(request(address, "GET", "/v1/reservations/%20").0, 400);
    assert_eq!(request(address, "POST", "/v1/reservations/node-a").0, 405);
}

#[test]
fn atlas_without_a_plan_is_an_empty_read_only_topology() {
    let stamp = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "heimdall-atlas-empty-{}-{stamp}",
        std::process::id()
    ));
    std::fs::create_dir(&path).unwrap();
    let scratch = Scratch(path);
    let executable = env!("CARGO_BIN_EXE_heimdall-controller");
    let mut child = Running(
        Process::new(executable)
            .args(["serve", "127.0.0.1:0"])
            .arg(scratch.0.join("authority.db"))
            .arg("00000000000000000000000000000001")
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

    let (status, response) = request(address, "GET", "/v1/atlas");
    let atlas: Value = serde_json::from_str(&response).unwrap();
    assert_eq!(status, 200);
    assert_eq!(atlas["topology"]["freshness"]["state"], "empty");
    assert_eq!(atlas["topology"]["revision"], Value::Null);
    assert_eq!(atlas["topology"]["sectors"], json!([]));
    assert_eq!(atlas["hosts"], json!([]));
    assert_eq!(
        atlas["presence"]["reason"],
        "players-not-attributed-to-sector"
    );
    assert_eq!(request(address, "POST", "/v1/atlas").0, 405);
}
