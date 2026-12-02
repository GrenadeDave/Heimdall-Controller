//! L2-15: `POST /v1/backup/node/claim` with a claim key is single-effect.
//!
//! The forced case from L5's retry audit: the claim's store work passes the
//! route's deadline (504 `store-timeout`) and then commits. Without a key the
//! node's retry leases a second job and the first sits stranded for its
//! 10-minute lease. With the same key the retry answers the same job.
//!
//! `HEIMDALL_BACKUP_STORE_LIMIT_MS` gives the Controller a 300 ms deadline;
//! another connection holds the database's write lock for about a second
//! (under the store's 2 s busy timeout), so the claim commits after its 504.

use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command as Process, Stdio};
use std::time::{Duration, Instant, SystemTime};

const OPERATOR: &str = "l2-15-operator-token-0123456789abcdef01";
const CLUSTER: &str = "00000000000000000000000000000001";
const LIMIT_MS: u64 = 300;
const HOLD: Duration = Duration::from_millis(1000);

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
    _child: Running,
    address: SocketAddr,
    scratch: Scratch,
}

fn start(label: &str) -> Lab {
    let stamp = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "heimdall-l2-15-{label}-{}-{stamp}",
        std::process::id()
    ));
    std::fs::create_dir(&path).unwrap();
    let scratch = Scratch(path);
    std::fs::write(scratch.0.join("operator.token"), OPERATOR).unwrap();
    let mut child = Running(
        Process::new(env!("CARGO_BIN_EXE_heimdall-controller"))
            .env("HEIMDALL_BACKUP_STORE_LIMIT_MS", LIMIT_MS.to_string())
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
    let address = line
        .trim()
        .strip_prefix("listening=")
        .unwrap()
        .parse()
        .unwrap();
    Lab {
        _child: child,
        address,
        scratch,
    }
}

fn send(address: SocketAddr, path: &str, token: &str, body: &str) -> (u16, Value) {
    send_keyed(address, path, token, None, body)
}

fn send_keyed(
    address: SocketAddr,
    path: &str,
    token: &str,
    idempotency: Option<&str>,
    body: &str,
) -> (u16, Value) {
    let deadline = Duration::from_secs(30);
    let mut socket = TcpStream::connect_timeout(&address, deadline).unwrap();
    socket.set_read_timeout(Some(deadline)).unwrap();
    socket.set_write_timeout(Some(deadline)).unwrap();
    let key = idempotency
        .map(|key| format!("Idempotency-Key: {key}\r\n"))
        .unwrap_or_default();
    let head = format!(
        "POST {path} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {token}\r\n{key}\
         Content-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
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

impl Lab {
    fn database(&self) -> PathBuf {
        self.scratch.0.join("authority.db")
    }

    fn enroll(&self, node: &str, session: u128) -> String {
        let body = json!({
            "node": node,
            "world": format!("{:032x}", 6),
            "session": format!("{session:032x}"),
        });
        let (status, reply) = send(
            self.address,
            "/v1/nodes/enroll",
            OPERATOR,
            &body.to_string(),
        );
        assert_eq!(status, 200, "{reply}");
        reply["credential"].as_str().unwrap().to_string()
    }

    fn queue(&self, node: &str, entity: u64) -> String {
        let body = json!({"kind": "capture", "node": node, "entityId": entity.to_string()});
        // The first store open runs the job table's migrations and can pass
        // the short test deadline; the key makes a retry a replay.
        let key = format!("l2-15-{node}-{entity}");
        let post = || {
            send_keyed(
                self.address,
                "/v1/backup/jobs",
                OPERATOR,
                Some(&key),
                &body.to_string(),
            )
        };
        let mut reply = post();
        for _ in 0..20 {
            if reply.0 != 504 {
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
            reply = post();
        }
        let (status, reply) = reply;
        assert!(status == 200 || status == 201, "{status} {reply}");
        reply["job"]["jobId"].as_str().unwrap().to_string()
    }

    /// A claim as the node's BridgeClient sends it: a 504 is retried with the
    /// same bytes (so a slow machine cannot flake the checks below).
    fn claim(&self, token: &str, body: &str) -> (u16, Value) {
        let mut reply = send(self.address, "/v1/backup/node/claim", token, body);
        for _ in 0..20 {
            if reply.0 != 504 {
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
            reply = send(self.address, "/v1/backup/node/claim", token, body);
        }
        reply
    }

    /// The forced case: hold the write lock, send the claim (it passes the
    /// 300 ms deadline and answers 504), release the lock after `HOLD` so the
    /// first attempt commits behind its 504, and retry with the same body as
    /// the node's BridgeClient does. `concurrent`: the retry is sent at once
    /// and is in flight while the first attempt commits; otherwise it is sent
    /// after the first attempt committed (a node whose own 15 s timeout ran
    /// out). Returns (first status, retry reply).
    fn claim_past_deadline(
        &self,
        token: &str,
        body: &str,
        concurrent: bool,
    ) -> (u16, (u16, Value)) {
        let blocker = Connection::open(self.database()).unwrap();
        blocker.execute_batch("BEGIN IMMEDIATE").unwrap();
        let held = Instant::now();
        let first = send(self.address, "/v1/backup/node/claim", token, body);
        assert!(
            held.elapsed() < HOLD,
            "the 504 came back before the lock was released"
        );
        if !concurrent {
            std::thread::sleep(HOLD.saturating_sub(held.elapsed()));
            blocker.execute_batch("COMMIT").unwrap();
            // The first attempt is the only waiter: it commits right away.
            std::thread::sleep(Duration::from_millis(800));
            return (first.0, self.claim(token, body));
        }
        let address = self.address;
        let retry_token = token.to_string();
        let retry_body = body.to_string();
        // The retries queue behind the lock too and may answer 504 themselves;
        // like the node, keep resending the same bytes until a real answer.
        let retry = std::thread::spawn(move || {
            let mut reply = send(address, "/v1/backup/node/claim", &retry_token, &retry_body);
            for _ in 0..20 {
                if reply.0 != 504 {
                    break;
                }
                std::thread::sleep(Duration::from_millis(250));
                reply = send(address, "/v1/backup/node/claim", &retry_token, &retry_body);
            }
            reply
        });
        std::thread::sleep(HOLD.saturating_sub(held.elapsed()));
        blocker.execute_batch("COMMIT").unwrap();
        (first.0, retry.join().unwrap())
    }

    /// (job id, state, attempts) of every job of `node`, oldest first.
    fn jobs(&self, node: &str) -> Vec<(String, String, i64)> {
        let connection =
            Connection::open_with_flags(self.database(), OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let mut statement = connection
            .prepare(
                "SELECT job_id, state, attempts FROM backup_jobs WHERE node = ?1
                 ORDER BY created_unix_ms, job_id",
            )
            .unwrap();
        statement
            .query_map([node], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }
}

fn leased(jobs: &[(String, String, i64)]) -> Vec<String> {
    let mut ids: Vec<String> = jobs
        .iter()
        .filter(|(_, state, _)| state == "claimed")
        .map(|(id, _, _)| id.clone())
        .collect();
    ids.sort();
    ids
}

fn sorted(mut ids: Vec<String>) -> Vec<String> {
    ids.sort();
    ids
}

#[test]
fn a_claim_retried_after_a_504_that_committed_leases_exactly_one_job() {
    let lab = start("claim");
    let alpha = lab.enroll("alpha", 0x10);
    let beta = lab.enroll("beta", 0x20);
    let a1 = lab.queue("alpha", 1);
    let a2 = lab.queue("alpha", 2);
    let b1 = lab.queue("beta", 1);
    let b2 = lab.queue("beta", 2);

    // Control, no key (the pre-L2-15 plugin): the harness reproduces the bug.
    let (first, (status, reply)) = lab.claim_past_deadline(&beta, "{}", false);
    assert_eq!(first, 504, "the deadline passed");
    assert_eq!(status, 200, "{reply}");
    assert_eq!(
        leased(&lab.jobs("beta")),
        sorted(vec![b1, b2]),
        "without a key the retry leased a second job; one is stranded"
    );

    // With a claim key, the same retry after the commit answers that job.
    let gamma = lab.enroll("gamma", 0x30);
    let g1 = lab.queue("gamma", 1);
    let g2 = lab.queue("gamma", 2);
    let key = r#"{"claimKey":"abcdefabcdefabcdefabcdefabcdef01"}"#;
    let (first, (status, reply)) = lab.claim_past_deadline(&gamma, key, false);
    assert_eq!(first, 504, "the deadline passed");
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply["job"]["jobId"].as_str(), Some(g1.as_str()));
    let jobs = lab.jobs("gamma");
    assert_eq!(leased(&jobs), vec![g1.clone()], "exactly one job leased");
    assert_eq!(
        (jobs[0].2, jobs[1].0.as_str(), jobs[1].1.as_str()),
        (1, g2.as_str(), "queued")
    );

    // And a retry in flight while the first attempt commits (it waits for
    // the first attempt, then sees its record) answers the same job too.
    let key = r#"{"claimKey":"0123456789abcdef0123456789abcdef"}"#;
    let (first, (status, reply)) = lab.claim_past_deadline(&alpha, key, true);
    assert_eq!(first, 504, "the deadline passed");
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply["job"]["jobId"].as_str(), Some(a1.as_str()));
    let jobs = lab.jobs("alpha");
    assert_eq!(leased(&jobs), vec![a1.clone()], "exactly one job leased");
    assert_eq!(jobs[0].2, 1, "one attempt");
    assert_eq!(jobs[1].1, "queued", "the next job is untouched");

    // A late duplicate with the same key replays again; nothing more leased.
    let (status, reply) = lab.claim(&alpha, key);
    assert_eq!(status, 200);
    assert_eq!(reply["job"]["jobId"].as_str(), Some(a1.as_str()));
    let jobs = lab.jobs("alpha");
    assert_eq!(leased(&jobs), vec![a1.clone()]);
    assert_eq!(jobs[0].2, 1, "a replay is not another attempt");

    // A new key is a new claim: the node takes its next job as before.
    let (status, reply) = lab.claim(&alpha, r#"{"claimKey":"fedcba9876543210fedcba9876543210"}"#);
    assert_eq!(status, 200);
    assert_eq!(reply["job"]["jobId"].as_str(), Some(a2.as_str()));

    // No job queued: null, and that answer is not replayed.
    let empty = r#"{"claimKey":"00000000000000000000000000000001"}"#;
    let (status, reply) = lab.claim(&alpha, empty);
    assert_eq!(status, 200);
    assert!(reply["job"].is_null(), "{reply}");
    let a3 = lab.queue("alpha", 3);
    let (status, reply) = lab.claim(&alpha, empty);
    assert_eq!(status, 200);
    assert_eq!(reply["job"]["jobId"].as_str(), Some(a3.as_str()));

    // Older plugins (empty body or `{}`) still claim; a bad key is refused.
    for old in ["", "{}"] {
        let (status, _) = lab.claim(&alpha, old);
        assert_eq!(status, 200, "{old:?}");
    }
    for bad in [
        r#"{"claimKey":""}"#,
        r#"{"claimKey":"has space"}"#,
        r#"{"claimKey":7}"#,
        "not json",
    ] {
        let (status, reply) = lab.claim(&alpha, bad);
        assert_eq!(status, 400, "{bad}: {reply}");
    }
}
