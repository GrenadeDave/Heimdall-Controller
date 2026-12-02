//! Operator control API (loopback HTTP) and rolling updates.
//!
//! The desktop app drives the supervisor through this API. It listens on a
//! loopback address only, requires `Authorization: Bearer <operator token>`
//! (the same token file as the Controller's `--operator-token-file`), checks
//! `Host` against the bound address and refuses any request carrying an
//! `Origin` header (a browser page can never drive it by DNS rebinding).
//! Every response is JSON with `Cache-Control: no-store`. See
//! `heimdall/rust/README.md` §Operator API for the routes.

use crate::multi::{Board, Command};
use crate::policy::ApiSettings;
use serde::Serialize;
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MAX_BODY: usize = 16 * 1024;
const DEFAULT_MARKS: [u64; 4] = [120, 60, 30, 10];
const DEFAULT_MESSAGE: &str = "Server update: restart in {time}. The world will be saved first.";

/// Everything the control surfaces share with the workers.
pub(crate) struct Hub {
    pub senders: BTreeMap<String, Sender<Command>>,
    pub board: Arc<Board>,
    pub roll: Mutex<RollStatus>,
    pub update_config: Option<PathBuf>,
    /// `(node, canonical install channel it follows)`, in config order.
    pub channels: Vec<(String, Option<PathBuf>)>,
    /// Upper bound for one node's announced restart to come back ready.
    pub node_timeout: Duration,
    /// The CPU planner's plan-wide summary (`/v1/status` `cpu_plan`).
    pub cpu_plan: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Default)]
pub(crate) struct RollStatus {
    /// idle | running | passed | failed
    pub state: String,
    pub install: Option<String>,
    pub build: Option<String>,
    pub started_unix: Option<u64>,
    pub finished_unix: Option<u64>,
    pub nodes: Vec<RollNode>,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct RollNode {
    pub node: String,
    /// restarted | skipped | failed | pending
    pub result: String,
    pub detail: String,
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

fn plain(path: &Path) -> String {
    let text = path.display().to_string();
    text.strip_prefix(r"\\?\")
        .map(str::to_string)
        .unwrap_or(text)
}

impl Hub {
    pub fn send(&self, node: &str, command: Command) -> Result<(), String> {
        let sender = self
            .senders
            .get(&node.to_ascii_lowercase())
            .ok_or("unknown node")?;
        sender
            .send(command)
            .map_err(|_| "the instance worker has exited".into())
    }

    pub fn roll_status(&self) -> RollStatus {
        let status = self.roll.lock().unwrap().clone();
        if status.state.is_empty() {
            RollStatus {
                state: "idle".into(),
                ..status
            }
        } else {
            status
        }
    }
}

/// `update roll`: promote `install`, then restart every node that follows
/// the update channel, one at a time, each after a chat countdown and a
/// verified save. Stops at the first node that does not come back ready on
/// the promoted install; nodes after it are left untouched.
pub(crate) fn start_roll(
    hub: &Arc<Hub>,
    install: &str,
    marks: Option<Vec<u64>>,
    message: Option<String>,
) -> Result<(), String> {
    let update = hub
        .update_config
        .clone()
        .ok_or("no update_config in supervisor.toml")?;
    {
        let mut roll = hub.roll.lock().unwrap();
        if roll.state == "running" {
            return Err("a rolling update is already running".into());
        }
        *roll = RollStatus {
            state: "running".into(),
            install: Some(install.to_string()),
            started_unix: Some(unix_now()),
            ..RollStatus::default()
        };
    }
    let hub = hub.clone();
    let install = install.to_string();
    let marks = marks.unwrap_or_else(|| DEFAULT_MARKS.to_vec());
    let message = message.unwrap_or_else(|| DEFAULT_MESSAGE.into());
    thread::Builder::new()
        .name("heimdall-roll".into())
        .spawn(move || {
            let outcome = run_roll(&hub, &update, &install, &marks, &message);
            let mut roll = hub.roll.lock().unwrap();
            roll.finished_unix = Some(unix_now());
            match outcome {
                Ok(()) => roll.state = "passed".into(),
                Err(error) => {
                    roll.state = "failed".into();
                    roll.detail = Some(error);
                }
            }
            println!(
                "event=roll-finished state={} install={install:?}",
                roll.state
            );
        })
        .map_err(|error| error.to_string())?;
    Ok(())
}

/// `roll --dry-run`: every check a roll makes before it touches anything
/// (install intact, canary passed, not rejected, not current), then what
/// the roll would do to each node, in order. Nothing is promoted, announced
/// or restarted. Only a missing or unreadable update config, or a roll
/// already running, is an error.
pub(crate) fn plan_roll(hub: &Hub, install: &str) -> Result<serde_json::Value, String> {
    let update = hub
        .update_config
        .as_ref()
        .ok_or("no update_config in supervisor.toml")?;
    if hub.roll.lock().unwrap().state == "running" {
        return Err("a rolling update is already running".into());
    }
    let config = crate::update::UpdateConfig::load(update)?;
    let channel = crate::resolve(config.channel_path(), "install channel", false)?;
    let checked = crate::resolve(Path::new(install), "install", true).and_then(|target| {
        crate::update::check_promotable(&config, &target).map(|found| (target, found))
    });
    let statuses = hub.board.snapshot();
    let nodes: Vec<serde_json::Value> = hub
        .channels
        .iter()
        .map(|(node, follows)| {
            let state = statuses
                .iter()
                .find(|status| &status.node == node)
                .map(|status| status.state);
            let (action, detail) = if follows.as_ref() != Some(&channel) {
                ("none", "does not follow the update channel".to_string())
            } else if state == Some(crate::multi::State::Ready) {
                (
                    "restart",
                    "announced restart, verified save, back on the new install".to_string(),
                )
            } else {
                (
                    "skip",
                    format!(
                        "{}: not running; it picks up the new install at its next start",
                        state.map_or("unknown".to_string(), |state| format!("{state:?}")
                            .to_lowercase())
                    ),
                )
            };
            serde_json::json!({ "node": node, "action": action, "detail": detail })
        })
        .collect();
    // The plan is reported either way; `wouldRoll` says whether a real roll
    // would get past its checks, and `refusal` why not.
    let mut plan = serde_json::json!({ "dryRun": true, "install": install, "nodes": nodes });
    match checked {
        Ok((target, (current, build))) => {
            plan["wouldRoll"] = true.into();
            plan["install"] = plain(&target).into();
            plan["build"] = build.into();
            plan["current"] = plain(&current).into();
        }
        Err(refusal) => {
            plan["wouldRoll"] = false.into();
            plan["refusal"] = refusal.into();
        }
    }
    Ok(plan)
}

fn run_roll(
    hub: &Hub,
    update: &Path,
    install: &str,
    marks: &[u64],
    message: &str,
) -> Result<(), String> {
    let config = crate::update::UpdateConfig::load(update)?;
    let target = crate::resolve(Path::new(install), "install", true)?;
    let build = crate::channel::build_id(&target);
    crate::update::promote(&config, &target)?;
    let channel = crate::resolve(config.channel_path(), "install channel", false)?;
    {
        let mut roll = hub.roll.lock().unwrap();
        roll.build = build.clone();
        roll.nodes = hub
            .channels
            .iter()
            .filter(|(_, follows)| follows.as_ref() == Some(&channel))
            .map(|(node, _)| RollNode {
                node: node.clone(),
                result: "pending".into(),
                detail: String::new(),
            })
            .collect();
    }
    let nodes: Vec<String> = hub
        .roll
        .lock()
        .unwrap()
        .nodes
        .iter()
        .map(|node| node.node.clone())
        .collect();
    let target_text = plain(&target);
    for (index, node) in nodes.iter().enumerate() {
        let record = |result: &str, detail: String| {
            let mut roll = hub.roll.lock().unwrap();
            roll.nodes[index].result = result.into();
            roll.nodes[index].detail = detail;
        };
        let Some(before) = hub
            .board
            .snapshot()
            .into_iter()
            .find(|status| &status.node == node)
        else {
            record("failed", "no status".into());
            return Err(format!("{node}: no status"));
        };
        if before.state != crate::multi::State::Ready {
            record(
                "skipped",
                format!(
                    "{:?}: not running; it picks up the new install at its next start",
                    before.state
                ),
            );
            continue;
        }
        println!("event=roll-node node={node} install={target_text:?}");
        hub.send(
            node,
            Command::AnnouncedRestart {
                marks: marks.to_vec(),
                message: message.to_string(),
                reason: "update",
            },
        )?;
        let countdown = Duration::from_secs(marks.iter().copied().max().unwrap_or(0));
        let deadline = Instant::now() + hub.node_timeout + countdown;
        loop {
            thread::sleep(Duration::from_secs(1));
            let Some(now) = hub
                .board
                .snapshot()
                .into_iter()
                .find(|status| &status.node == node)
            else {
                continue;
            };
            if now.state == crate::multi::State::Faulted {
                let reason = now.last_error.unwrap_or_default();
                record("failed", reason.clone());
                return Err(format!("{node} faulted during the update: {reason}"));
            }
            if now.launches > before.launches && now.state == crate::multi::State::Ready {
                if now.install.eq_ignore_ascii_case(&target_text) {
                    record("restarted", format!("pid {}", now.pid.unwrap_or(0)));
                    break;
                }
                record("failed", format!("came back on {}", now.install));
                return Err(format!("{node} came back on {} instead", now.install));
            }
            if Instant::now() > deadline {
                record("failed", "not ready in time".into());
                return Err(format!(
                    "{node} did not come back ready within {} s; remaining nodes untouched",
                    (hub.node_timeout + countdown).as_secs()
                ));
            }
        }
    }
    Ok(())
}

/// Serve the operator API until the process exits.
pub(crate) fn serve_api(hub: Arc<Hub>, settings: ApiSettings) -> Result<(), String> {
    crate::bridge::warn_if_readable(&settings.operator_token_file, "api-token");
    let token = std::fs::read_to_string(&settings.operator_token_file)
        .map_err(|error| format!("cannot read the API operator token: {error}"))?
        .trim()
        .to_string();
    if token.len() < 32 {
        return Err("the API operator token must be at least 32 characters".into());
    }
    let listener = TcpListener::bind(settings.listen)
        .map_err(|error| format!("operator API {} is unavailable: {error}", settings.listen))?;
    let port = settings.listen.port();
    println!("stage=operator-api listen={}", settings.listen);
    thread::Builder::new()
        .name("heimdall-api".into())
        .spawn(move || {
            let slots = Arc::new(crate::conn::Slots::default());
            let token: Arc<str> = token.into();
            for stream in listener.incoming().flatten() {
                let (hub, token) = (hub.clone(), token.clone());
                slots.spawn("heimdall-api-conn", stream, move |stream| {
                    let _ = handle_connection(stream, &hub, &token, port);
                });
            }
        })
        .map_err(|error| error.to_string())?;
    Ok(())
}

struct Request {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

fn read_request(stream: &TcpStream) -> Result<Request, (u16, &'static str)> {
    // Request line, headers and body within 10 s, however slowly they arrive.
    let mut reader = BufReader::new(crate::conn::Deadline::new(stream, Duration::from_secs(10)));
    let mut line = String::new();
    reader
        .by_ref()
        .take(8192)
        .read_line(&mut line)
        .map_err(|_| (400, "bad-request"))?;
    let mut parts = line.split_whitespace();
    let method = parts.next().ok_or((400, "bad-request"))?.to_string();
    let path = parts.next().ok_or((400, "bad-request"))?.to_string();
    let mut headers = Vec::new();
    loop {
        let mut header = String::new();
        let read = reader
            .by_ref()
            .take(8192)
            .read_line(&mut header)
            .map_err(|_| (400, "bad-request"))?;
        if read == 0 || header.trim().is_empty() {
            break;
        }
        if headers.len() > 64 {
            return Err((431, "too-many-headers"));
        }
        if let Some((key, value)) = header.split_once(':') {
            headers.push((key.trim().to_string(), value.trim().to_string()));
        }
    }
    let length: usize = headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case("content-length"))
        .map(|(_, value)| value.parse().map_err(|_| (400, "bad-length")))
        .transpose()?
        .unwrap_or(0);
    if length > MAX_BODY {
        return Err((413, "body-too-large"));
    }
    let mut body = vec![0u8; length];
    reader
        .read_exact(&mut body)
        .map_err(|_| (400, "short-body"))?;
    Ok(Request {
        method,
        path,
        headers,
        body,
    })
}

fn respond(mut stream: &TcpStream, status: u16, body: &serde_json::Value) {
    let text = body.to_string();
    let reason = match status {
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        413 => "Payload Too Large",
        421 => "Misdirected Request",
        _ => "Error",
    };
    let _ = write!(
        stream,
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
        text.len()
    );
    let _ = stream.flush();
}

fn error(code: &str) -> serde_json::Value {
    serde_json::json!({ "error": code })
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .fold(0u8, |acc, (a, b)| acc | (a ^ b))
            == 0
}

fn handle_connection(stream: TcpStream, hub: &Arc<Hub>, token: &str, port: u16) -> Result<(), ()> {
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let request = match read_request(&stream) {
        Ok(request) => request,
        Err((status, code)) => {
            respond(&stream, status, &error(code));
            return Err(());
        }
    };
    let allowed_hosts = [
        format!("127.0.0.1:{port}"),
        format!("localhost:{port}"),
        format!("[::1]:{port}"),
    ];
    if !request.header("Host").is_some_and(|host| {
        allowed_hosts
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(host))
    }) {
        respond(&stream, 421, &error("host-not-allowed"));
        return Err(());
    }
    if request.header("Origin").is_some() {
        respond(&stream, 403, &error("origin-not-allowed"));
        return Err(());
    }
    let presented = request
        .header("Authorization")
        .and_then(|value| value.strip_prefix("Bearer "))
        .unwrap_or("");
    if !constant_time_eq(presented.as_bytes(), token.as_bytes()) {
        respond(&stream, 401, &error("unauthenticated"));
        return Err(());
    }
    let (status, body) = route(hub, &request);
    respond(&stream, status, &body);
    Ok(())
}

fn route(hub: &Arc<Hub>, request: &Request) -> (u16, serde_json::Value) {
    let path = request.path.split('?').next().unwrap_or_default();
    let segments: Vec<&str> = path.trim_matches('/').split('/').collect();
    let body = || -> Result<serde_json::Value, (u16, serde_json::Value)> {
        if request.body.is_empty() {
            return Ok(serde_json::json!({}));
        }
        serde_json::from_slice(&request.body).map_err(|_| (400, error("invalid-json")))
    };
    match (request.method.as_str(), segments.as_slice()) {
        ("GET", ["v1", "status"]) => (
            200,
            serde_json::json!({
                "schema": "heimdall.supervisor-status.v1",
                "instances": hub.board.snapshot(),
                "roll": hub.roll_status(),
                "cpu_plan": hub.cpu_plan,
            }),
        ),
        ("POST", ["v1", "nodes", node, action]) => {
            let command = match *action {
                "start" => Command::Start,
                "stop" => Command::Stop,
                "restart" => Command::Restart,
                "kill" => Command::Kill,
                _ => return (404, error("unknown-action")),
            };
            match hub.send(node, command) {
                Ok(()) => (202, serde_json::json!({ "accepted": action, "node": node })),
                Err(reason) if reason == "unknown node" => (404, error("unknown-node")),
                Err(reason) => (409, error(&reason)),
            }
        }
        ("GET", ["v1", "updates"]) => match &hub.update_config {
            None => (404, error("updates-not-configured")),
            Some(path) => match crate::update::UpdateConfig::load(path)
                .and_then(|config| crate::update::describe(&config))
            {
                Ok(mut value) => {
                    value["roll"] = serde_json::to_value(hub.roll_status()).unwrap_or_default();
                    (200, value)
                }
                Err(reason) => (
                    409,
                    serde_json::json!({ "error": "updates-unavailable", "detail": reason }),
                ),
            },
        },
        ("POST", ["v1", "updates", verb @ ("promote" | "rollback")]) => {
            let Some(path) = &hub.update_config else {
                return (404, error("updates-not-configured"));
            };
            let args = match body() {
                Ok(args) => args,
                Err(refusal) => return refusal,
            };
            let outcome = crate::update::UpdateConfig::load(path).and_then(|config| {
                if *verb == "promote" {
                    let install = args["install"].as_str().ok_or("install is required")?;
                    crate::update::promote(&config, Path::new(install))
                } else {
                    crate::update::rollback(&config)
                }
            });
            match outcome {
                Ok(()) => (200, serde_json::json!({ "ok": true, "done": verb })),
                Err(reason) => (
                    409,
                    serde_json::json!({ "error": "refused", "detail": reason }),
                ),
            }
        }
        ("GET", ["v1", "updates", "roll"]) => (
            200,
            serde_json::to_value(hub.roll_status()).unwrap_or_default(),
        ),
        ("POST", ["v1", "updates", "roll"]) => {
            let args = match body() {
                Ok(args) => args,
                Err(refusal) => return refusal,
            };
            let Some(install) = args["install"].as_str() else {
                return (400, error("install-required"));
            };
            if args["dryRun"] == true {
                return match plan_roll(hub, install) {
                    Ok(plan) => (200, plan),
                    Err(reason) => (
                        409,
                        serde_json::json!({ "error": "refused", "detail": reason }),
                    ),
                };
            }
            let marks = args["countdownSeconds"]
                .as_array()
                .map(|marks| marks.iter().filter_map(|mark| mark.as_u64()).collect());
            let message = args["message"].as_str().map(str::to_string);
            match start_roll(hub, install, marks, message) {
                Ok(()) => (
                    202,
                    serde_json::json!({ "accepted": "roll", "install": install }),
                ),
                Err(reason) => (
                    409,
                    serde_json::json!({ "error": "refused", "detail": reason }),
                ),
            }
        }
        _ => (404, error("not-found")),
    }
}
