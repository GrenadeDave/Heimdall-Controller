use heimdall_authority::ClusterId;
use heimdall_controller::AuthorityStore;
use heimdall_controller::cleanup_jobs::CleanupJobSet;
use heimdall_controller::cleanup_observation::CleanupObservation;
use serde_json::Value;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::num::NonZeroU128;
use std::path::{Path, PathBuf};
use std::process::{Child, Command as Process, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const T0: u64 = 1_760_200_000_000;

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

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../verification/fixtures")
        .join(name)
        .canonicalize()
        .expect("fixture exists")
}

const OPERATOR: &str = "cleanup-jobs-operator-token-0123456789abcdef";

fn request(address: SocketAddr, path: &str) -> (u16, String) {
    let deadline = Duration::from_secs(4);
    let mut socket = TcpStream::connect_timeout(&address, deadline).unwrap();
    socket.set_read_timeout(Some(deadline)).unwrap();
    socket.set_write_timeout(Some(deadline)).unwrap();
    write!(
        socket,
        "GET {path} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {OPERATOR}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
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

#[test]
fn jobs_contract_is_read_only_and_exposes_next_run_last_outcome_and_reason_counts() {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "heimdall-cleanup-jobs-http-{}-{stamp}",
        std::process::id()
    ));
    std::fs::create_dir(&path).unwrap();
    let scratch = Scratch(path);
    let database = scratch.0.join("authority.db");
    let cluster = ClusterId(NonZeroU128::new(1).unwrap());
    let set: CleanupJobSet = serde_json::from_str(
        &std::fs::read_to_string(fixture("cleanup-jobs.f20.v1.json")).unwrap(),
    )
    .unwrap();
    let observation: CleanupObservation = serde_json::from_str(
        &std::fs::read_to_string(fixture("cleanup-observation.f20.v1.json")).unwrap(),
    )
    .unwrap();
    {
        let mut store = AuthorityStore::open(&database, cluster).unwrap();
        store.cleanup_apply_job_set(&set, T0).unwrap();
        store.cleanup_run_tick(&observation, T0, 10).unwrap();
    }

    // L5-07: the jobs route is operator only.
    let token = scratch.0.join("operator.token");
    std::fs::write(&token, OPERATOR).unwrap();
    let mut child = Running(
        Process::new(env!("CARGO_BIN_EXE_heimdall-controller"))
            .args(["serve", "127.0.0.1:0"])
            .arg(&database)
            .arg("00000000000000000000000000000001")
            .arg("--cleanup-jobs")
            .arg(fixture("cleanup-jobs.f20.v1.json"))
            .arg("--operator-token-file")
            .arg(&token)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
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

    let (status, body) = request(address, "/v1/cleanup/jobs");
    assert_eq!(status, 200, "{body}");
    let response: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(response["contract"], "heimdall.cleanup.jobs");
    assert_eq!(response["schemaVersion"], 1);
    assert_eq!(response["dryRun"], true);
    assert_eq!(response["catchUp"]["mode"], "latest-slot-only");
    assert_eq!(response["catchUp"]["backfill"], false);
    let jobs = response["jobs"].as_array().unwrap();
    assert_eq!(jobs.len(), 3);
    for job in jobs {
        assert!(job["schedule"]["nextRunAtUnixMs"].as_u64().is_some());
        assert!(job["lastOutcome"]["counts"].is_object());
        assert!(job["lastOutcome"]["reasonCounts"].is_object());
        assert!(job["activeRun"].is_null());
    }
    let grids = jobs
        .iter()
        .find(|job| job["jobId"] == "job-f20-grids")
        .unwrap();
    assert_eq!(
        grids["lastOutcome"]["reasonCounts"]["deferred-overlapping-run"],
        6
    );
    assert_eq!(grids["lastOutcome"]["counts"]["deferred"], 6);
}
