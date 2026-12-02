//! Minimal HTTP/1.1 client for the loopback Controller and the supervisor's
//! operator API.
//!
//! The Slint app only ever talks to `127.0.0.1:<port>` and reads small JSON
//! documents, so it uses `std::net` instead of reqwest (which brings tokio,
//! hyper and url into the binary). Supports `Content-Length`, chunked
//! transfer encoding and read-to-close bodies; caps bodies at 16 MiB.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::Duration;

const MAX_BODY: usize = 16 * 1024 * 1024;

#[derive(Debug, PartialEq)]
pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}

#[derive(Debug, PartialEq)]
pub enum Error {
    NotReachable,
    TimedOut,
    Malformed,
}

impl Error {
    pub fn describe(&self) -> &'static str {
        match self {
            Error::NotReachable => "not reachable",
            Error::TimedOut => "timed out",
            Error::Malformed => "sent an unreadable response",
        }
    }
}

fn io_error(error: std::io::Error) -> Error {
    match error.kind() {
        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock => Error::TimedOut,
        _ => Error::NotReachable,
    }
}

/// One request on 127.0.0.1:port. `Host` is `127.0.0.1:<port>`, as the
/// Controller's and the supervisor's allowlists expect. `body` is sent as
/// JSON. Never sends an `Origin` header (the operator API refuses any).
pub fn request(
    method: &str,
    port: u16,
    path: &str,
    bearer: Option<&str>,
    body: Option<&[u8]>,
    headers: &[(&str, &str)],
    timeout: Duration,
) -> Result<Response, Error> {
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let mut stream = TcpStream::connect_timeout(&address, timeout).map_err(io_error)?;
    stream.set_read_timeout(Some(timeout)).map_err(io_error)?;
    stream.set_write_timeout(Some(timeout)).map_err(io_error)?;
    let mut head = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nUser-Agent: heimdall-desktop\r\nConnection: close\r\n"
    );
    if let Some(token) = bearer {
        head.push_str("Authorization: Bearer ");
        head.push_str(token);
        head.push_str("\r\n");
    }
    for (name, value) in headers {
        // Header names and values come from this app, never from a server.
        debug_assert!(!name.contains(['\r', '\n']) && !value.contains(['\r', '\n']));
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    match body {
        Some(body) => head.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        )),
        None if method != "GET" => head.push_str("Content-Length: 0\r\n"),
        None => {}
    }
    head.push_str("\r\n");
    let mut bytes = head.into_bytes();
    bytes.extend_from_slice(body.unwrap_or_default());
    stream.write_all(&bytes).map_err(io_error)?;
    let mut raw = Vec::new();
    stream
        .take((MAX_BODY + 64 * 1024) as u64)
        .read_to_end(&mut raw)
        .map_err(io_error)?;
    parse(&raw)
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Parses a complete HTTP/1.1 response (connection closed by the server).
pub fn parse(raw: &[u8]) -> Result<Response, Error> {
    let head_end = find(raw, b"\r\n\r\n").ok_or(Error::Malformed)?;
    let head = std::str::from_utf8(&raw[..head_end]).map_err(|_| Error::Malformed)?;
    let mut lines = head.split("\r\n");
    let status_line = lines.next().ok_or(Error::Malformed)?;
    let mut parts = status_line.splitn(3, ' ');
    let version = parts.next().unwrap_or_default();
    if !version.starts_with("HTTP/1.") {
        return Err(Error::Malformed);
    }
    let status: u16 = parts
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or(Error::Malformed)?;
    let mut length = None;
    let mut chunked = false;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        if name.eq_ignore_ascii_case("content-length") {
            length = Some(value.parse::<usize>().map_err(|_| Error::Malformed)?);
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            chunked = value.to_ascii_lowercase().contains("chunked");
        }
    }
    let rest = &raw[head_end + 4..];
    let body = if chunked {
        dechunk(rest)?
    } else if let Some(length) = length {
        if length > MAX_BODY || rest.len() < length {
            return Err(Error::Malformed);
        }
        rest[..length].to_vec()
    } else {
        if rest.len() > MAX_BODY {
            return Err(Error::Malformed);
        }
        rest.to_vec()
    };
    Ok(Response { status, body })
}

fn dechunk(mut data: &[u8]) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    loop {
        let line_end = find(data, b"\r\n").ok_or(Error::Malformed)?;
        let size_text = std::str::from_utf8(&data[..line_end]).map_err(|_| Error::Malformed)?;
        let size_text = size_text.split(';').next().unwrap_or_default().trim();
        let size = usize::from_str_radix(size_text, 16).map_err(|_| Error::Malformed)?;
        data = &data[line_end + 2..];
        if size == 0 {
            return Ok(out);
        }
        if data.len() < size + 2 || out.len() + size > MAX_BODY {
            return Err(Error::Malformed);
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size + 2..];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_length_body() {
        let raw = b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 7\r\n\r\n{\"a\":1}";
        assert_eq!(
            parse(raw).unwrap(),
            Response {
                status: 200,
                body: b"{\"a\":1}".to_vec()
            }
        );
    }

    #[test]
    fn chunked_body_and_status() {
        let raw = b"HTTP/1.1 401 Unauthorized\r\nTransfer-Encoding: chunked\r\n\r\n4\r\n{\"a\"\r\n3;x=y\r\n:1}\r\n0\r\n\r\n";
        let response = parse(raw).unwrap();
        assert_eq!(response.status, 401);
        assert_eq!(response.body, b"{\"a\":1}");
    }

    #[test]
    fn rejects_garbage_and_short_bodies() {
        assert_eq!(parse(b"hello"), Err(Error::Malformed));
        assert_eq!(
            parse(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nshort"),
            Err(Error::Malformed)
        );
    }

    #[test]
    fn talks_to_a_real_loopback_listener() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut buffer = [0u8; 2048];
            let n = socket.read(&mut buffer).unwrap();
            let request = String::from_utf8_lossy(&buffer[..n]).to_string();
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}")
                .unwrap();
            request
        });
        let response = request(
            "GET",
            port,
            "/v1/atlas",
            Some("tok"),
            None,
            &[],
            Duration::from_secs(3),
        )
        .unwrap();
        assert_eq!(response.body, b"{}");
        let request = server.join().unwrap();
        assert!(request.starts_with("GET /v1/atlas HTTP/1.1\r\n"));
        assert!(request.contains(&format!("Host: 127.0.0.1:{port}\r\n")));
        assert!(request.contains("Authorization: Bearer tok\r\n"));
        assert!(!request.contains("Content-Length"));
    }

    #[test]
    fn post_sends_a_json_body_and_no_origin() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut buffer = [0u8; 2048];
            let n = socket.read(&mut buffer).unwrap();
            let request = String::from_utf8_lossy(&buffer[..n]).to_string();
            socket
                .write_all(b"HTTP/1.1 202 Accepted\r\nContent-Length: 2\r\n\r\n{}")
                .unwrap();
            request
        });
        let response = request(
            "POST",
            port,
            "/v1/nodes/alpha/stop",
            Some("tok"),
            Some(b"{}"),
            &[("Idempotency-Key", "desktop-1-2-3")],
            Duration::from_secs(3),
        )
        .unwrap();
        assert_eq!(response.status, 202);
        let request = server.join().unwrap();
        assert!(request.starts_with("POST /v1/nodes/alpha/stop HTTP/1.1\r\n"));
        assert!(request.contains("Content-Length: 2\r\n"));
        assert!(request.contains("Idempotency-Key: desktop-1-2-3\r\n"));
        assert!(request.ends_with("\r\n\r\n{}"));
        assert!(!request.to_ascii_lowercase().contains("origin:"));
    }
}
