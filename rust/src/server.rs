//! HTTP signaling server — faithful port of the Go reference `server.go`.
//!
//! Same JSON contract so clients see identical behaviour:
//!   * `GET  /healthz`        -> 200 {"status":"ok","upstream_checked":false}
//!   * `POST /v1/live/sessions` -> WebRTC session swap via the relay (or
//!     frameless_bidi pass-through when relay is None)
//!   * anything else          -> 404 {"error":"not found"}

use std::collections::HashSet;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use crate::relay::Exchange;

pub const MAX_BODY: usize = 512 * 1024;
pub const UPSTREAM_TIMEOUT: Duration = Duration::from_secs(22);

const CODEX_VOICES: &[&str] = &[
    "sol", "arbor", "breeze", "cove", "ember", "maple", "spruce", "vale",
];

pub use crate::relay::RelayError;

/// The relay swaps a client offer for an answer, mirroring Go's RelayFunc.
pub type RelayFunc = Arc<
    dyn for<'a> Fn(String, Exchange<'a>) -> Result<(String, String), RelayError> + Send + Sync,
>;

pub struct Server {
    pub bridge_key: String, // "Bearer " + key
    pub cpa_key: String,    // "Bearer " + key
    pub target: String,     // cpaOrigin + "/v1/realtime/calls"
    pub relay: Option<RelayFunc>,
}

impl Server {
    pub fn new(bridge_key: &str, cpa_key: &str, cpa_origin: &str, relay: Option<RelayFunc>) -> Server {
        Server {
            bridge_key: format!("Bearer {bridge_key}"),
            cpa_key: format!("Bearer {cpa_key}"),
            target: format!("{}/v1/realtime/calls", cpa_origin.trim_end_matches('/')),
            relay,
        }
    }

    /// Accept loop; blocks. Each connection is handled on its own thread.
    pub fn serve(self, addr: &str) -> std::io::Result<()> {
        let listener = TcpListener::bind(addr)?;
        eprintln!("[server] listening on {addr}");
        for stream in listener.incoming() {
            match stream {
                Ok(stream) => {
                    let server = self.clone_for_conn();
                    std::thread::spawn(move || {
                        let _ = handle_connection(stream, &server);
                    });
                }
                Err(e) => eprintln!("[server] accept: {e}"),
            }
        }
        Ok(())
    }

    /// Serve exactly one connection (used by tests).
    pub fn serve_one(&self, stream: TcpStream) -> std::io::Result<()> {
        handle_connection(stream, self)
    }

    pub fn clone_for_conn(&self) -> Server {
        Server {
            bridge_key: self.bridge_key.clone(),
            cpa_key: self.cpa_key.clone(),
            target: self.target.clone(),
            relay: self.relay.clone(),
        }
    }
}

fn self_clone(s: &Server) -> Server {
    s.clone_for_conn()
}

// ---------------------------------------------------------------------------
// HTTP/1.1 plumbing (hand-rolled; the Go reference uses net/http but the wire
// contract is all that matters here).
// ---------------------------------------------------------------------------

struct Request {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    chunked: bool,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

fn read_request(stream: &mut TcpStream) -> std::io::Result<Request> {
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut buf = Vec::new();
    let mut byte = [0u8; 1];
    // Read until \r\n\r\n
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        if buf.len() > 64 * 1024 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "headers too large",
            ));
        }
        stream.read_exact(&mut byte)?;
        buf.push(byte[0]);
    }
    let split = buf
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .unwrap();
    let head = String::from_utf8_lossy(&buf[..split]).to_string();
    let mut lines = head.lines();
    let request_line = lines.next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("/").to_string();
    let mut headers = Vec::new();
    let mut content_length: Option<usize> = None;
    let mut chunked = false;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let k = k.trim().to_string();
            let v = v.trim().to_string();
            if k.eq_ignore_ascii_case("content-length") {
                content_length = v.parse().ok();
            }
            if k.eq_ignore_ascii_case("transfer-encoding") && v.to_ascii_lowercase().contains("chunked") {
                chunked = true;
            }
            headers.push((k, v));
        }
    }
    // Read the body.
    let mut body = Vec::new();
    if chunked {
        // Read chunked encoding until a 0-sized chunk.
        loop {
            let mut size_line = String::new();
            let mut b = [0u8; 1];
            loop {
                stream.read_exact(&mut b)?;
                if b[0] == b'\n' {
                    break;
                }
                size_line.push(b[0] as char);
                if size_line.len() > 64 {
                    break;
                }
            }
            let size = usize::from_str_radix(size_line.trim(), 16).unwrap_or(0);
            if size == 0 {
                break;
            }
            let mut chunk = vec![0u8; size];
            stream.read_exact(&mut chunk)?;
            body.extend_from_slice(&chunk);
            // consume trailing \r\n
            let mut crlf = [0u8; 2];
            let _ = stream.read_exact(&mut crlf);
        }
    } else if let Some(len) = content_length {
        body.resize(len.min(MAX_BODY + 1), 0);
        stream.read_exact(&mut body)?;
    }
    Ok(Request {
        method,
        path,
        headers,
        body,
        chunked,
    })
}

fn write_response(stream: &mut TcpStream, status: u16, body: &[u8]) {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        413 => "Request Entity Too Large",
        502 => "Bad Gateway",
        _ => "Status",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

fn write_json(stream: &mut TcpStream, status: u16, payload: Value) {
    let data = serde_json::to_vec(&payload).unwrap_or_else(|_| {
        br#"{"error":"encode failure"}"#.to_vec()
    });
    write_response(stream, status, &data);
}

// ---------------------------------------------------------------------------
// Routing
// ---------------------------------------------------------------------------

fn handle_connection(mut stream: TcpStream, server: &Server) -> std::io::Result<()> {
    stream.set_nonblocking(false)?;
    let req = match read_request(&mut stream) {
        Ok(r) => r,
        Err(_) => return Ok(()),
    };
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/healthz") => {
            write_json(
                &mut stream,
                200,
                json!({"status": "ok", "upstream_checked": false}),
            );
        }
        ("POST", "/v1/live/sessions") => handle_session(&mut stream, server, &req),
        _ => write_json(&mut stream, 404, json!({"error": "not found"})),
    }
    Ok(())
}

/// Constant-time equality, mirroring crypto/hmac.Equal.
fn ct_equal(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.bytes().zip(b.bytes()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn handle_session(stream: &mut TcpStream, server: &Server, req: &Request) {
    if !ct_equal(req.header("Authorization").unwrap_or(""), &server.bridge_key) {
        write_json(
            stream,
            401,
            json!({"error": "invalid bridge credential"}),
        );
        return;
    }
    if req.chunked {
        write_json(stream, 400, json!({"error": "invalid body size"}));
        return;
    }
    let size = req.body.len();
    if size == 0 || size > MAX_BODY {
        let status = if size > MAX_BODY { 413 } else { 400 };
        write_json(stream, status, json!({"error": "invalid body size"}));
        return;
    }
    let request: Value = match serde_json::from_slice(&req.body) {
        Ok(v) => v,
        Err(_) => {
            write_json(stream, 400, json!({"error": "invalid WebRTC session offer"}));
            return;
        }
    };
    let transport_type = request
        .pointer("/transport/type")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let sdp = request
        .pointer("/transport/sdp")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if transport_type != "webrtc" || !sdp.starts_with("v=0") {
        write_json(stream, 400, json!({"error": "invalid WebRTC session offer"}));
        return;
    }

    let call_id = new_uuid();
    let mut protocol = "frameless_bidi";

    let exchange = |local_offer: String| -> Result<(String, String), RelayError> {
        exchange_upstream(server, &local_offer, &call_id, &request)
    };

    let result = match &server.relay {
        Some(relay) => {
            protocol = "live";
            let boxed: Exchange<'_> = Box::new(exchange);
            relay(sdp.to_string(), boxed)
        }
        None => exchange(sdp.to_string()),
    };

    match result {
        Err(RelayError::Upstream(status)) => {
            let status = if (400..600).contains(&status) { status } else { 502 };
            write_json(stream, status as u16, json!({"error": "CPA refused session"}));
        }
        Err(RelayError::Other(m)) => {
            eprintln!("[server] voice setup failed: {m}");
            write_json(
                stream,
                502,
                json!({"error": "WebRTC relay setup failed"}),
            );
        }
        Ok((ans, sid)) => {
            if !ans.starts_with("v=0") || ans.len() > MAX_BODY {
                write_json(
                    stream,
                    502,
                    json!({"error": "CPA returned no valid SDP answer"}),
                );
                return;
            }
            let session_id = if valid_session_id(&sid) { sid } else { call_id.clone() };
            write_json(
                stream,
                200,
                json!({
                    "session": { "id": session_id },
                    "transport": { "type": "webrtc", "sdp": ans },
                    "protocol": protocol,
                }),
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Upstream exchange (hand-rolled HTTP client; no redirects, 22s timeout)
// ---------------------------------------------------------------------------

fn exchange_upstream(
    server: &Server,
    local_offer: &str,
    call_id: &str,
    request: &Value,
) -> Result<(String, String), RelayError> {
    // Build the upstream session object.
    let mut upstream_session = json!({
        "model": "gpt-live-1.1-codex",
        "delegation": { "type": "client" },
    });
    if let Some(instructions) = request.pointer("/session/instructions").and_then(|v| v.as_str()) {
        upstream_session["instructions"] = json!(instructions);
    }
    if let Some(items) = request.pointer("/session/input").and_then(|v| v.as_array()) {
        if !items.is_empty() {
            upstream_session["initial_items"] = json!(items);
        }
    }
    if let Some(voice) = request
        .pointer("/session/audio/output/voice")
        .and_then(|v| v.as_str())
    {
        if CODEX_VOICES.contains(&voice) {
            upstream_session["audio"] = json!({ "output": { "voice": voice } });
        }
    }
    let payload = json!({ "sdp": local_offer, "session": upstream_session });
    let payload = serde_json::to_vec(&payload).map_err(|e| RelayError::Other(e.to_string()))?;

    // Parse the target URL (http://host:port/path only — spike scope).
    let url = server.target.clone();
    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| RelayError::Other("only http:// cpaOrigin supported".into()))?;
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    let path = format!("/{}", path);
    let addrs: Vec<_> = authority
        .to_socket_addrs()
        .map_err(|e| RelayError::Other(format!("dns: {e}")))?
        .collect();
    let addr = addrs
        .first()
        .ok_or_else(|| RelayError::Other("no address".into()))?;

    let mut stream = TcpStream::connect(addr)
        .map_err(|e| RelayError::Other(format!("connect {addr}: {e}")))?;
    stream
        .set_read_timeout(Some(UPSTREAM_TIMEOUT))
        .map_err(|e| RelayError::Other(e.to_string()))?;
    stream
        .set_write_timeout(Some(UPSTREAM_TIMEOUT))
        .map_err(|e| RelayError::Other(e.to_string()))?;

    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: {authority}\r\nContent-Type: application/json\r\nOpenAI-Alpha: quicksilver=v2\r\nsession-id: {call_id}\r\nthread-id: {call_id}\r\nx-session-id: {call_id}\r\nAuthorization: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        server.cpa_key,
        payload.len()
    );
    stream
        .write_all(req.as_bytes())
        .and_then(|_| stream.write_all(&payload))
        .map_err(|e| RelayError::Other(format!("write: {e}")))?;

    // Read the response.
    let mut raw = Vec::new();
    stream
        .read_to_end(&mut raw)
        .map_err(|e| RelayError::Other(format!("read: {e}")))?;
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| RelayError::Other("malformed upstream response".into()))?;
    let head = String::from_utf8_lossy(&raw[..split]).to_string();
    let body = &raw[split + 4..];

    let mut status = 0u16;
    let mut location = String::new();
    for (i, line) in head.lines().enumerate() {
        if i == 0 {
            let mut p = line.split_whitespace();
            let _ = p.next();
            status = p.next().and_then(|s| s.parse().ok()).unwrap_or(0);
            continue;
        }
        if let Some((k, v)) = line.split_once(':') {
            if k.eq_ignore_ascii_case("location") {
                location = v.trim().to_string();
            }
        }
    }
    if !(200..300).contains(&status) {
        return Err(RelayError::Upstream(status));
    }
    let answer = String::from_utf8_lossy(body).to_string();
    if answer.len() > MAX_BODY {
        return Err(RelayError::Upstream(status));
    }
    let mut id = String::new();
    if !location.is_empty() {
        let trimmed = location.trim_end_matches('/');
        id = trimmed
            .rsplit('/')
            .next()
            .unwrap_or("")
            .to_string();
    }
    if !answer.starts_with("v=0") {
        return Err(RelayError::Other("invalid upstream SDP".into()));
    }
    Ok((answer, id))
}

/// v4-style UUID from fastrand (mirrors Go's newUUID).
fn new_uuid() -> String {
    let mut b = [0u8; 16];
    for x in b.iter_mut() {
        *x = fastrand::u8(..);
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13],
        b[14], b[15]
    )
}

#[allow(dead_code)]
fn voices() -> HashSet<&'static str> {
    CODEX_VOICES.iter().copied().collect()
}
