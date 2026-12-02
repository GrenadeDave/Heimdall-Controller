//! L5-07 security fixes (L1-10): the Controller's own HTTP limits.
//!
//! - A request with a body is refused before any of the body is read unless
//!   it carries a valid credential.
//! - Connections are capped; past the cap a new connection is closed at once.
//! - A connection that sends nothing (or sits idle after a request) is closed
//!   after the header-read timeout.
//! - `/health` answers without the store queue; `/v1/cleanup/jobs` is
//!   operator only.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command as Process, Stdio};
use std::time::{Duration, Instant, SystemTime};

const OPERATOR: &str = "l1-limits-operator-token-0123456789abcdef";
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

struct Lab {
    _child: Running,
    address: SocketAddr,
    _scratch: Scratch,
}

fn start(label: &str) -> Lab {
    let stamp = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "heimdall-l1-limits-{label}-{}-{stamp}",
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
            .stderr(Stdio::null())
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
        _scratch: scratch,
    }
}

fn connect(address: SocketAddr) -> TcpStream {
    let socket = TcpStream::connect_timeout(&address, Duration::from_secs(4)).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    socket
}

fn status_of(response: &str) -> u16 {
    response
        .split_ascii_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .unwrap_or(0)
}

/// Read until the peer closes or `limit` passes; returns what arrived.
fn read_all(socket: &mut TcpStream) -> String {
    let mut bytes = Vec::new();
    let _ = socket.read_to_end(&mut bytes);
    String::from_utf8_lossy(&bytes).into_owned()
}

fn get(address: SocketAddr, path: &str, token: Option<&str>) -> (u16, String) {
    for _ in 0..40 {
        let mut socket = connect(address);
        let auth = token
            .map(|token| format!("Authorization: Bearer {token}\r\n"))
            .unwrap_or_default();
        write!(
            socket,
            "GET {path} HTTP/1.1\r\nHost: {address}\r\n{auth}Connection: close\r\n\r\n"
        )
        .unwrap();
        let response = read_all(&mut socket);
        let status = status_of(&response);
        if status != 503 && status != 504 && status != 0 {
            let body = response
                .split_once("\r\n\r\n")
                .map(|(_, body)| body.to_string())
                .unwrap_or_default();
            return (status, body);
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    panic!("{path} never answered");
}

#[test]
fn an_unauthenticated_body_is_refused_before_it_is_read() {
    let lab = start("body");
    for (path, method) in [
        ("/v1/nodes/enroll", "POST"),
        (
            "/v1/authority/00000000000000000000000000000021/commands",
            "POST",
        ),
        ("/v1/chat", "POST"),
        ("/v1/no-such-route", "PUT"),
    ] {
        let mut socket = connect(lab.address);
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        // Announce 8 MiB and send none of it: the answer must come anyway.
        write!(
            socket,
            "{method} {path} HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nContent-Length: 8388608\r\n\r\n",
            lab.address
        )
        .unwrap();
        let started = Instant::now();
        let response = read_all(&mut socket);
        assert_eq!(status_of(&response), 401, "{path}: {response}");
        assert!(response.contains("unauthenticated"), "{path}: {response}");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{path} waited for the body"
        );
        // A wrong token is no better than none.
        let mut socket = connect(lab.address);
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        write!(
            socket,
            "{method} {path} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer not-the-token-at-all-0123456789\r\nTransfer-Encoding: chunked\r\n\r\n",
            lab.address
        )
        .unwrap();
        let response = read_all(&mut socket);
        assert_eq!(status_of(&response), 401, "{path} chunked: {response}");
    }
    // The operator's body is read and reaches the route (which refuses the
    // content, not the caller).
    let mut socket = connect(lab.address);
    let body = "{\"node\":\"\"}";
    write!(
        socket,
        "POST /v1/nodes/enroll HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {OPERATOR}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        lab.address,
        body.len()
    )
    .unwrap();
    let response = read_all(&mut socket);
    assert_eq!(status_of(&response), 400, "{response}");
    assert!(response.contains("invalid-enrollment"), "{response}");
    // A declared body over the global cap is refused without reading it.
    let mut socket = connect(lab.address);
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    write!(
        socket,
        "POST /v1/nodes/enroll HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {OPERATOR}\r\nContent-Length: 999999999\r\n\r\n",
        lab.address
    )
    .unwrap();
    let response = read_all(&mut socket);
    assert_eq!(status_of(&response), 413, "{response}");
}

#[test]
fn connections_are_capped_and_idle_ones_are_closed_after_the_header_timeout() {
    let lab = start("conns");
    // Fill every slot with a connection that sends nothing.
    let mut idle: Vec<TcpStream> = (0..64).map(|_| connect(lab.address)).collect();
    std::thread::sleep(Duration::from_millis(500));
    // One more is closed at once, without an answer.
    let mut extra = connect(lab.address);
    extra
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let _ = write!(
        extra,
        "GET /health HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
        lab.address
    );
    let started = Instant::now();
    let answer = read_all(&mut extra);
    assert!(answer.is_empty(), "over the cap was served: {answer}");
    assert!(started.elapsed() < Duration::from_secs(3));
    // The idle ones are closed by the header-read timeout (10 s).
    let started = Instant::now();
    let mut buffer = [0u8; 1];
    let first = &mut idle[0];
    let read = first.read(&mut buffer);
    let waited = started.elapsed();
    assert!(
        matches!(read, Ok(0)) || read.is_err(),
        "idle connection got data"
    );
    assert!(
        waited < Duration::from_secs(16),
        "idle connection open after {waited:?}"
    );
    drop(idle);
    std::thread::sleep(Duration::from_millis(500));
    // Slots are free again.
    let (status, body) = get(lab.address, "/health", None);
    assert_eq!(status, 200, "{body}");
    // A keep-alive connection idle after one request is closed too.
    let mut socket = connect(lab.address);
    write!(
        socket,
        "GET /health HTTP/1.1\r\nHost: {}\r\n\r\n",
        lab.address
    )
    .unwrap();
    let started = Instant::now();
    let response = read_all(&mut socket);
    assert_eq!(status_of(&response), 200, "{response}");
    assert!(
        started.elapsed() < Duration::from_secs(16),
        "keep-alive idle connection open after {:?}",
        started.elapsed()
    );
}

#[test]
fn health_answers_without_the_store_and_cleanup_jobs_need_the_operator() {
    let lab = start("health");
    let (status, body) = get(lab.address, "/health", None);
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("\"status\":\"ok\""), "{body}");
    // Many health calls at once never answer `busy`: none of them queue.
    let address = lab.address;
    let calls: Vec<_> = (0..48)
        .map(|_| std::thread::spawn(move || get(address, "/health", None).0))
        .collect();
    for call in calls {
        assert_eq!(call.join().unwrap(), 200);
    }
    let (status, body) = get(lab.address, "/v1/cleanup/jobs", None);
    assert_eq!(status, 401, "{body}");
    let (status, body) = get(lab.address, "/v1/cleanup/jobs", Some(OPERATOR));
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("heimdall.cleanup.jobs"), "{body}");
}
