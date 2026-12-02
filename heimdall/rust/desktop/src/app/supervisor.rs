//! Talks to the L4 supervisor (`heimdall-host supervise`).
//!
//! Two transports, preferred in this order:
//! - the **operator API** (`[api] listen` in supervisor.toml, given to the
//!   desktop as `--supervisor-api PORT`): loopback HTTP with the operator
//!   bearer token; `GET /v1/status`, `POST /v1/nodes/{node}/{action}`;
//! - the **`ctl` endpoint** found through `<state_dir>/control.json`
//!   (`{port, pid, token}`): one JSON line `{"token", "op", "node"}` to
//!   `127.0.0.1:<port>`, one JSON line back (`{"ok": true, ...}` or
//!   `{"ok": false, "error": "..."}`). See host/src/multi.rs.
//!
//! Without either, the Servers page reads `status.json` and offers no actions.
//! Tokens are read fresh and are never logged or displayed.

use crate::app::client::Client;
use crate::app::nodes;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Status,
    Start,
    Stop,
    Restart,
    Kill,
}

impl Op {
    pub fn as_str(self) -> &'static str {
        match self {
            Op::Status => "status",
            Op::Start => "start",
            Op::Stop => "stop",
            Op::Restart => "restart",
            Op::Kill => "kill",
        }
    }

    pub fn parse(text: &str) -> Option<Op> {
        Some(match text {
            "start" => Op::Start,
            "stop" => Op::Stop,
            "restart" => Op::Restart,
            "kill" => Op::Kill,
            "status" => Op::Status,
            _ => return None,
        })
    }

    pub fn verb(self) -> &'static str {
        match self {
            Op::Status => "Refresh",
            Op::Start => "Start",
            Op::Stop => "Stop",
            Op::Restart => "Restart",
            Op::Kill => "Kill",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Controls {
    None,
    Ctl,
    Api,
}

/// What the desktop knows about reaching the supervisor.
pub struct Link {
    state_dir: Option<PathBuf>,
    api: Option<Client>,
}

impl Link {
    pub fn new(
        state_dir: Option<PathBuf>,
        api_port: Option<u16>,
        token_file: Option<PathBuf>,
    ) -> Self {
        Self {
            api: api_port
                .map(|port| Client::new(port, token_file).for_supervisor(state_dir.clone())),
            state_dir,
        }
    }

    /// Live status (API, then `ctl`), falling back to `status.json`.
    pub fn status(&mut self) -> nodes::Supervisor {
        if self.state_dir.as_deref().is_some_and(supervisor_down) {
            return nodes::read(self.state_dir.as_deref());
        }
        let ready = |how, v: serde_json::Value| {
            nodes::parse_value(&v).map(|instances| nodes::Supervisor::Ready {
                source: nodes::Source::Live(how),
                instances,
                cpu_warnings: nodes::cpu_warnings(&v),
                cpu_plan_reported: v["cpu_plan"].is_object(),
            })
        };
        if let Some(api) = &mut self.api
            && let Some(status) = api
                .get("/v1/status")
                .ok()
                .and_then(|v| ready("operator API", v))
        {
            return status;
        }
        if let Some(dir) = &self.state_dir
            && let Some(status) = call(dir, Op::Status, None)
                .ok()
                .and_then(|v| ready("ctl", v))
        {
            return status;
        }
        nodes::read(self.state_dir.as_deref())
    }

    /// Whether actions can be sent at all, and how.
    pub fn controls(&self) -> Controls {
        if self.api.is_some() {
            Controls::Api
        } else if self.state_dir.is_some() {
            Controls::Ctl
        } else {
            Controls::None
        }
    }

    /// Queues `op` for `node`. Returns the supervisor's acceptance in plain words.
    pub fn act(&mut self, op: Op, node: &str) -> Result<String, String> {
        if self.state_dir.as_deref().is_some_and(supervisor_down) {
            return Err("the supervisor is not running".into());
        }
        if let Some(api) = &mut self.api {
            let path = format!("/v1/nodes/{}/{}", path_segment(node), op.as_str());
            match api.post(&path, &json!({})) {
                Ok(_) => return Ok(accepted(op, node)),
                // Use ctl only when the API is not answering at all.
                Err(error) if self.state_dir.is_none() || !unreachable(&error) => {
                    return Err(error);
                }
                Err(_) => {}
            }
        }
        let Some(dir) = &self.state_dir else {
            return Err("no supervisor connection".into());
        };
        call(dir, op, Some(node)).map(|_| accepted(op, node))
    }
}

/// The operator API port the supervisor publishes in `control.json`
/// (`"api": "127.0.0.1:PORT"`, L4 slice E), if any.
pub fn api_port_from_control(state_dir: &Path) -> Option<u16> {
    let text = std::fs::read_to_string(state_dir.join("control.json")).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    value["api"]
        .as_str()?
        .rsplit(':')
        .next()?
        .parse::<u16>()
        .ok()
        .filter(|p| *p > 0)
}

/// True when `control.json` is missing or names a process that has exited.
/// Connecting would then only wait for Windows to refuse (about 2 s per try).
fn supervisor_down(state_dir: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(state_dir.join("control.json")) else {
        return true;
    };
    match serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}'))
        .ok()
        .and_then(|v| v["pid"].as_u64())
        .and_then(|pid| u32::try_from(pid).ok())
    {
        Some(pid) => !process_alive(pid),
        None => false,
    }
}

fn process_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, GetLastError, STILL_ACTIVE,
    };
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    // SAFETY: plain Win32 calls on a handle opened and closed here.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            // Another account's process: assume alive and let the connection decide.
            return GetLastError() == ERROR_ACCESS_DENIED;
        }
        let mut code = 0u32;
        let ok = GetExitCodeProcess(handle, &mut code);
        CloseHandle(handle);
        ok == 0 || code == STILL_ACTIVE as u32
    }
}

fn unreachable(error: &str) -> bool {
    use crate::app::http::Error;
    error == Error::NotReachable.describe() || error == Error::TimedOut.describe()
}

/// Node IDs are `[a-z0-9_-]`; anything else is percent-encoded.
fn path_segment(node: &str) -> String {
    node.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

fn accepted(op: Op, node: &str) -> String {
    match op {
        Op::Status => format!("{node}: refreshed"),
        Op::Start => format!("{node}: start requested"),
        Op::Stop => format!("{node}: stop requested. Saving first"),
        Op::Restart => format!("{node}: restart requested. Saving first"),
        Op::Kill => format!("{node}: kill requested. Not saved"),
    }
}

struct Control {
    port: u16,
    token: String,
}

fn control(state_dir: &Path) -> Result<Control, String> {
    let text = std::fs::read_to_string(state_dir.join("control.json"))
        .map_err(|_| "the supervisor is not running (no control.json)".to_string())?;
    let value: Value = serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .map_err(|_| "control.json is invalid".to_string())?;
    Ok(Control {
        port: value["port"]
            .as_u64()
            .and_then(|p| u16::try_from(p).ok())
            .ok_or("control.json has no port")?,
        token: value["token"]
            .as_str()
            .filter(|t| !t.is_empty())
            .ok_or("control.json has no token")?
            .to_owned(),
    })
}

/// One `ctl` request/response exchange. Blocking; call from a worker thread.
pub fn call(state_dir: &Path, op: Op, node: Option<&str>) -> Result<Value, String> {
    let control = control(state_dir)?;
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, control.port));
    let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(2))
        .map_err(|_| "cannot reach the supervisor".to_string())?;
    let timeout = Some(Duration::from_secs(if op == Op::Status { 3 } else { 15 }));
    stream
        .set_read_timeout(timeout)
        .map_err(|e| e.to_string())?;
    stream
        .set_write_timeout(timeout)
        .map_err(|e| e.to_string())?;
    let request = json!({ "token": control.token, "op": op.as_str(), "node": node });
    writeln!(stream, "{request}").map_err(|_| "cannot reach the supervisor".to_string())?;
    let mut line = String::new();
    BufReader::new(stream.take(1 << 20))
        .read_line(&mut line)
        .map_err(|_| "the supervisor did not answer".to_string())?;
    let value: Value = serde_json::from_str(line.trim())
        .map_err(|_| "the supervisor sent an invalid answer".to_string())?;
    if value["ok"] == true {
        Ok(value)
    } else {
        Err(value["error"]
            .as_str()
            .unwrap_or("the supervisor refused the request")
            .to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn speaks_the_ctl_line_protocol_with_the_token_from_control_json() {
        let dir = std::env::temp_dir().join(format!("heimdall-l3-ctl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::fs::write(
            dir.join("control.json"),
            format!(
                r#"{{"port":{port},"pid":{},"token":"secret"}}"#,
                std::process::id()
            ),
        )
        .unwrap();
        let server = std::thread::spawn(move || {
            let mut seen = Vec::new();
            for reply in [
                r#"{"ok":true,"instances":[{"node":"alpha","state":"ready"}]}"#,
                r#"{"ok":true,"accepted":"stop","node":"alpha"}"#,
                r#"{"ok":false,"error":"unknown node"}"#,
            ] {
                let (socket, _) = listener.accept().unwrap();
                let mut line = String::new();
                BufReader::new(socket.try_clone().unwrap())
                    .read_line(&mut line)
                    .unwrap();
                seen.push(line);
                let mut socket = socket;
                writeln!(socket, "{reply}").unwrap();
            }
            seen
        });
        let mut link = Link::new(Some(dir.clone()), None, None);
        assert_eq!(link.controls(), Controls::Ctl);
        match link.status() {
            nodes::Supervisor::Ready {
                source, instances, ..
            } => {
                assert_eq!(source, nodes::Source::Live("ctl"));
                assert_eq!(instances[0].node, "alpha");
            }
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(
            link.act(Op::Stop, "alpha").unwrap(),
            "alpha: stop requested. Saving first"
        );
        assert_eq!(link.act(Op::Kill, "nope").unwrap_err(), "unknown node");
        let seen = server.join().unwrap();
        let second: Value = serde_json::from_str(seen[1].trim()).unwrap();
        assert_eq!(
            second,
            json!({"token": "secret", "op": "stop", "node": "alpha"})
        );
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(
            call(&dir, Op::Status, None)
                .unwrap_err()
                .contains("not running")
        );
        // With control.json gone, status falls back to status.json (absent here).
        assert!(matches!(
            link.status(),
            nodes::Supervisor::Unavailable { .. }
        ));
    }

    #[test]
    fn a_dead_supervisor_is_not_dialled() {
        let dir = std::env::temp_dir().join(format!("heimdall-l3-dead-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(supervisor_down(&dir), "no control.json");
        // A listener stands in for both the operator API and the ctl port,
        // so any dial would show up as a pending connection. control.json
        // names a PID that does not exist. (Asserts behaviour, not wall-clock
        // time, so it holds on a loaded machine.)
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        std::fs::write(
            dir.join("control.json"),
            format!(r#"{{"port":{port},"pid":4294967291,"token":"t"}}"#),
        )
        .unwrap();
        assert!(supervisor_down(&dir));
        assert!(process_alive(std::process::id()));
        let mut link = Link::new(Some(dir.clone()), Some(port), None);
        assert!(matches!(
            link.status(),
            nodes::Supervisor::Unavailable { .. }
        ));
        assert_eq!(
            link.act(Op::Stop, "alpha").unwrap_err(),
            "the supervisor is not running"
        );
        match listener.accept() {
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            other => panic!("the dead supervisor was dialled: {other:?}"),
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn api_link_posts_node_actions_with_the_bearer_token() {
        let dir = std::env::temp_dir().join(format!("heimdall-l3-api-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("operator.token"), "tok\n").unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let status = r#"{"schema":"heimdall.supervisor-status.v1","instances":[{"node":"alpha","state":"ready"}]}"#;
        let replies = [
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{status}",
                status.len()
            ),
            "HTTP/1.1 202 Accepted\r\nContent-Length: 2\r\n\r\n{}".to_string(),
            "HTTP/1.1 404 Not Found\r\nContent-Length: 24\r\n\r\n{\"error\":\"unknown-node\"}"
                .to_string(),
        ];
        let server = std::thread::spawn(move || {
            let mut seen = Vec::new();
            for reply in replies {
                let (mut socket, _) = listener.accept().unwrap();
                let mut buffer = [0u8; 2048];
                let n = socket.read(&mut buffer).unwrap();
                seen.push(String::from_utf8_lossy(&buffer[..n]).to_string());
                socket.write_all(reply.as_bytes()).unwrap();
            }
            seen
        });
        let mut link = Link::new(None, Some(port), Some(dir.join("operator.token")));
        assert_eq!(link.controls(), Controls::Api);
        match link.status() {
            nodes::Supervisor::Ready {
                source, instances, ..
            } => {
                assert_eq!(source, nodes::Source::Live("operator API"));
                assert_eq!(instances[0].node, "alpha");
            }
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(
            link.act(Op::Kill, "alpha").unwrap(),
            "alpha: kill requested. Not saved"
        );
        assert_eq!(
            link.act(Op::Stop, "nope").unwrap_err(),
            "HTTP 404: unknown-node"
        );
        let seen = server.join().unwrap();
        assert!(seen[0].starts_with("GET /v1/status HTTP/1.1"));
        assert!(seen[1].starts_with("POST /v1/nodes/alpha/kill HTTP/1.1"));
        assert!(seen[1].contains("Authorization: Bearer tok\r\n"));
        assert_eq!(path_segment("a b/c"), "a%20b%2Fc");
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(Link::new(None, None, None).controls(), Controls::None);
    }

    #[test]
    fn the_api_address_is_read_from_control_json() {
        let dir =
            std::env::temp_dir().join(format!("heimdall-l3-control-api-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("control.json"),
            r#"{"port":1,"pid":2,"token":"t","api":"127.0.0.1:27391"}"#,
        )
        .unwrap();
        assert_eq!(api_port_from_control(&dir), Some(27391));
        std::fs::write(
            dir.join("control.json"),
            r#"{"port":1,"pid":2,"token":"t"}"#,
        )
        .unwrap();
        assert_eq!(api_port_from_control(&dir), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
