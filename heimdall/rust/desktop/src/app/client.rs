//! Loopback Controller client for the Slint app. Sends
//! `Authorization: Bearer <token>` when `--operator-token-file` is given, and
//! `Host: 127.0.0.1:<port>`, which is what the Controller's Host allowlist
//! expects. The token is never logged or displayed.

use crate::app::http;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub struct Client {
    port: u16,
    token_file: Option<PathBuf>,
    token: Option<String>,
    /// The supervisor's state folder: its `control.json` names the process
    /// that must own the port before the token is sent (L5-07).
    supervisor_state: Option<PathBuf>,
}

#[derive(Debug, PartialEq)]
pub enum TokenState {
    NotConfigured,
    Loaded,
    Unreadable(String),
}

/// Reads an operator token: the first non-empty line, trimmed.
pub fn read_token(path: &Path) -> Result<String, String> {
    let text = std::fs::read_to_string(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => "token file not found".to_string(),
        kind => format!("token file unreadable ({kind})"),
    })?;
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| "token file is empty".into())
}

impl Client {
    pub fn new(port: u16, token_file: Option<PathBuf>) -> Self {
        Self {
            port,
            token_file,
            token: None,
            supervisor_state: None,
        }
    }

    /// For the supervisor's operator API: the listener must also be the
    /// process `control.json` names.
    pub fn for_supervisor(mut self, state_dir: Option<PathBuf>) -> Self {
        self.supervisor_state = state_dir;
        self
    }

    /// The PID in `<state>/control.json`, if there is one to check against.
    fn expected_pid(&self) -> Option<u32> {
        let dir = self.supervisor_state.as_ref()?;
        let text = std::fs::read_to_string(dir.join("control.json")).ok()?;
        let value: Value = serde_json::from_str(&text).ok()?;
        value["pid"].as_u64().and_then(|p| u32::try_from(p).ok())
    }

    /// Loads the token lazily: the Controller creates the file on first start,
    /// which may be after the desktop starts.
    pub fn token_state(&mut self) -> TokenState {
        let Some(path) = &self.token_file else {
            return TokenState::NotConfigured;
        };
        if self.token.is_some() {
            return TokenState::Loaded;
        }
        match read_token(path) {
            Ok(token) => {
                self.token = Some(token);
                TokenState::Loaded
            }
            Err(reason) => TokenState::Unreadable(reason),
        }
    }

    pub fn get(&mut self, path: &str) -> Result<Value, String> {
        self.send("GET", path, None).map(|(_, value)| value)
    }

    /// POST with a JSON body. Returns the status and the parsed body; non-2xx
    /// answers are errors carrying the server's `error`/`detail` text.
    pub fn post(&mut self, path: &str, body: &Value) -> Result<(u16, Value), String> {
        let bytes = body.to_string().into_bytes();
        self.send("POST", path, Some(&bytes))
    }

    pub fn send(
        &mut self,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
    ) -> Result<(u16, Value), String> {
        finish(self.exchange(method, path, body))
    }

    /// A write that must not happen twice (L3-13: `POST /v1/backup/jobs`).
    /// Every attempt carries the same `Idempotency-Key`; an unclear outcome
    /// (no answer, or a 5xx) is tried once more with it. Returns the result
    /// and whether the answer was definite (2xx or a 4xx refusal): only then
    /// may the caller forget the key.
    pub fn send_keyed(
        &mut self,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
        key: &str,
    ) -> (Result<(u16, Value), String>, bool) {
        let (outcome, settled) = self.exchange_keyed(method, path, body, key);
        (finish(outcome), settled)
    }

    /// `send_keyed`, but a refusal comes back as `(status, body)` so its
    /// `error` can be worded (L3-14: `409 capture-all-running`).
    pub fn exchange_keyed(
        &mut self,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
        key: &str,
    ) -> (Result<(u16, Option<Value>), String>, bool) {
        let headers = [("Idempotency-Key", key)];
        let mut outcome = self.exchange_with(method, path, body, &headers);
        if !definite(&outcome) {
            std::thread::sleep(RETRY_AFTER);
            outcome = self.exchange_with(method, path, body, &headers);
        }
        let settled = definite(&outcome);
        (outcome, settled)
    }

    /// Like `send`, but any answer the Controller gave comes back as
    /// `(status, body)`, so a refusal's `field` can be shown. Errors are
    /// only transport failures and a refused token.
    pub fn exchange(
        &mut self,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
    ) -> Result<(u16, Option<Value>), String> {
        self.exchange_with(method, path, body, &[])
    }

    fn exchange_with(
        &mut self,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
        headers: &[(&str, &str)],
    ) -> Result<(u16, Option<Value>), String> {
        self.token_state();
        // Never hand the token to a listener we can't vouch for (L5-07).
        if self.token.is_some() {
            crate::app::listener::check(self.port, self.expected_pid())?;
        }
        let timeout = Duration::from_secs(if method == "GET" { 3 } else { 15 });
        let response = http::request(
            method,
            self.port,
            path,
            self.token.as_deref(),
            body,
            headers,
            timeout,
        )
        .map_err(|e| e.describe().to_string())?;
        if response.status == 401 {
            // A rotated token: drop it so the next poll re-reads the file.
            self.token = None;
            return Err(TOKEN_REFUSED.into());
        }
        let value: Option<Value> = serde_json::from_slice(&response.body).ok();
        Ok((response.status, value))
    }
}

const TOKEN_REFUSED: &str = "operator token refused (401)";

/// How long a keyed write waits before its one retry.
const RETRY_AFTER: Duration = Duration::from_secs(1);

/// The server answered (2xx or 4xx), or refused the token (nothing done).
/// No answer and 5xx are unclear: the write may or may not have happened.
fn definite(outcome: &Result<(u16, Option<Value>), String>) -> bool {
    match outcome {
        Ok((status, _)) => *status < 500,
        Err(error) => error == TOKEN_REFUSED,
    }
}

/// Non-2xx answers become errors carrying the server's reason.
fn finish(outcome: Result<(u16, Option<Value>), String>) -> Result<(u16, Value), String> {
    let (status, value) = outcome?;
    if !(200..300).contains(&status) {
        return Err(refusal(status, value.as_ref()));
    }
    value
        .map(|v| (status, v))
        .ok_or_else(|| "response was not JSON".to_string())
}

/// "HTTP 409: refused — <detail>" from `{"error", "detail"}` bodies.
pub fn refusal(status: u16, body: Option<&Value>) -> String {
    let code = body.and_then(|b| b["error"].as_str());
    let detail = body.and_then(|b| b["detail"].as_str());
    // L3-17: a refusal's `field` (L2-26 `cleanup-policy-invalid`) is kept, so
    // the page can mark the list it names.
    let field = body
        .and_then(|b| b["field"].as_str())
        .map(|f| format!(" (field {f})"))
        .unwrap_or_default();
    match (code, detail) {
        (Some(code), Some(detail)) => format!("HTTP {status}: {code}{field} — {detail}"),
        (Some(code), None) => format!("HTTP {status}: {code}{field}"),
        _ => format!("HTTP {status}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_file_first_non_empty_line_trimmed() {
        let dir = std::env::temp_dir().join(format!("heimdall-l3-token-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("operator.token");
        std::fs::write(&path, "\n  abc123  \r\nsecond\n").unwrap();
        assert_eq!(read_token(&path).unwrap(), "abc123");
        std::fs::write(&path, " \n").unwrap();
        assert!(read_token(&path).is_err());
        assert_eq!(
            read_token(&dir.join("missing")).unwrap_err(),
            "token file not found"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_same_key_queues_one_job_across_a_retry_and_a_re_click() {
        use crate::app::idempotency::{Keys, action};
        use std::collections::HashMap;
        use std::io::{Read, Write};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        // Like the Controller's backup jobs: one job per Idempotency-Key. The
        // first two attempts queue it but get no answer (the unclear case).
        let server = std::thread::spawn(move || {
            let mut jobs: HashMap<String, String> = HashMap::new();
            let mut seen = Vec::new();
            for attempt in 0..4 {
                let (mut socket, _) = listener.accept().unwrap();
                let mut buffer = [0u8; 4096];
                let n = socket.read(&mut buffer).unwrap();
                let request = String::from_utf8_lossy(&buffer[..n]).to_string();
                let key = request
                    .lines()
                    .find_map(|line| line.strip_prefix("Idempotency-Key: "))
                    .expect("every attempt carries the key")
                    .to_string();
                seen.push(key.clone());
                let next = format!("job-{}", jobs.len() + 1);
                let job = jobs.entry(key).or_insert(next).clone();
                if attempt < 2 {
                    continue; // dropped without an answer
                }
                let body = format!("{{\"jobId\":\"{job}\"}}");
                write!(
                    socket,
                    "HTTP/1.1 202 Accepted\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
            (jobs.len(), seen)
        });

        let mut client = Client::new(port, None);
        let mut keys = Keys::new();
        let path = "/v1/backup/jobs";
        let body = br#"{"kind":"restore","node":"alpha","archiveId":"a1"}"#;
        let restore = action("POST", path, Some(&serde_json::from_slice(body).unwrap()));

        // Click: no answer, and none on the automatic retry either.
        let key = keys.key_for(&restore);
        let (result, settled) = client.send_keyed("POST", path, Some(body), &key);
        assert!(result.is_err() && !settled);
        keys.settle(&restore, settled);
        // Re-click: the same key, answered with the job the first attempt queued.
        assert_eq!(keys.key_for(&restore), key);
        let (result, settled) = client.send_keyed("POST", path, Some(body), &key);
        assert_eq!(result.unwrap().1["jobId"], "job-1");
        assert!(settled);
        keys.settle(&restore, settled);
        // A later, deliberate restore of the same archive is a new job.
        let again = keys.key_for(&restore);
        assert_ne!(again, key);
        let (result, _) = client.send_keyed("POST", path, Some(body), &again);
        assert_eq!(result.unwrap().1["jobId"], "job-2");

        let (jobs, seen) = server.join().unwrap();
        assert_eq!(jobs, 2, "three attempts of one action queued one job");
        assert_eq!(seen[..3], [key.clone(), key.clone(), key]);
    }

    #[test]
    fn refusals_carry_the_server_reason() {
        let body = serde_json::json!({"error": "refused", "detail": "canary has not passed"});
        assert_eq!(
            refusal(409, Some(&body)),
            "HTTP 409: refused — canary has not passed"
        );
        assert_eq!(refusal(404, None), "HTTP 404");
        let body = serde_json::json!({"error": "cleanup-policy-invalid", "field": "filters.exemptFactions"});
        let text = refusal(400, Some(&body));
        assert_eq!(
            text,
            "HTTP 400: cleanup-policy-invalid (field filters.exemptFactions)"
        );
        assert_eq!(
            crate::app::exemptions::refused_field(&text),
            Some(crate::app::exemptions::FACTIONS)
        );
    }
}
