//! HTTP/1.1 over a single Iroh bidi stream.
//!
//! The hub (`iroh_cluster_hub.py`) is a Python `http.server` speaking HTTP/1.0: it reads a
//! request, writes a response and closes the connection. We therefore map **one request →
//! one bidi stream**, send the request, `finish()` our side, and read the response to EOF.
//!
//! Two wire modes exist:
//!
//! * [`WireMode::Dumbpipe`] — ALPN `DUMBPIPEV0` + the 5-byte `hello` handshake. This is what
//!   the hub's running `dumbpipe listen-tcp --host 127.0.0.1:7420` expects; its listener
//!   serves exactly one stream per QUIC connection, so we open a connection per request.
//! * [`WireMode::Lafto`] — ALPN `/lafto/hub/1`, no handshake, many streams per connection.
//!   Spoken by [`crate::tunnel::serve_gateway`] (`lafto-iroh listen-tcp`).

use std::time::Duration;

use iroh::{endpoint::Connection, Endpoint};
use iroh_tickets::endpoint::EndpointTicket;
use serde::{Deserialize, Serialize};
use tracing::debug;

use crate::{MeshError, Result, DUMBPIPE_ALPN, DUMBPIPE_HANDSHAKE, LAFTO_HUB_ALPN};

/// Largest response body we will buffer (the hub's `/public/ledger?limit=500` is < 8 MiB).
pub const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
/// Largest request body (the hub caps `/public/submit` at 2 MiB of JSON, 256 KiB of Lean).
pub const MAX_REQUEST_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WireMode {
    /// ALPN `DUMBPIPEV0`, `hello` handshake, one request per QUIC connection.
    Dumbpipe,
    /// ALPN `/lafto/hub/1`, no handshake, stream-per-request over one QUIC connection.
    #[default]
    Lafto,
}

impl WireMode {
    pub fn alpn(self) -> &'static [u8] {
        match self {
            WireMode::Dumbpipe => DUMBPIPE_ALPN,
            WireMode::Lafto => LAFTO_HUB_ALPN,
        }
    }

    pub fn handshake(self) -> bool {
        matches!(self, WireMode::Dumbpipe)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct IrohHttpRequest {
    pub method: String,
    /// Path and query, e.g. `/public/ledger?verify=1`. Must start with `/`.
    pub target: String,
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    #[serde(with = "serde_bytes_b64", default)]
    pub body: Vec<u8>,
}

impl IrohHttpRequest {
    pub fn new(method: impl Into<String>, target: impl Into<String>) -> Self {
        Self {
            method: method.into(),
            target: target.into(),
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    pub fn get(target: impl Into<String>) -> Self {
        Self::new("GET", target)
    }

    pub fn json(
        method: impl Into<String>,
        target: impl Into<String>,
        value: &serde_json::Value,
    ) -> Self {
        let mut req = Self::new(method, target);
        req.headers
            .push(("content-type".into(), "application/json".into()));
        req.body = serde_json::to_vec(value).unwrap_or_default();
        req
    }

    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    /// Bearer authorization (the hub's `node_token`, always `lafto_…`, never an LLM key).
    pub fn bearer(mut self, token: &str) -> Self {
        self.headers
            .push(("authorization".into(), format!("Bearer {token}")));
        self
    }

    /// Serialise as HTTP/1.1 with `Connection: close` (the hub closes after each response
    /// anyway; being explicit keeps proxies honest). Header names/values are validated so a
    /// smuggled CRLF can never split the request.
    pub fn to_wire(&self) -> Result<Vec<u8>> {
        let target = self.validate_target()?;
        if self.method.is_empty()
            || !self
                .method
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b == b'-' || b == b'_')
        {
            return Err(HttpError::InvalidMethod(self.method.chars().take(16).collect()).into());
        }
        let mut out = Vec::with_capacity(256 + self.body.len());
        out.extend_from_slice(
            format!("{} {} HTTP/1.1\r\n", self.method.as_str(), target).as_bytes(),
        );
        out.extend_from_slice(
            b"host: iroh\r\nconnection: close\r\nuser-agent: lafto-iroh-mesh/1.0\r\naccept: application/json\r\n",
        );
        let mut has_len = false;
        for (name, value) in &self.headers {
            validate_header(name, "name")?;
            validate_header(value, "value")?;
            has_len |= name.eq_ignore_ascii_case("content-length");
            out.extend_from_slice(format!("{}: {}\r\n", name.as_str(), value.as_str()).as_bytes());
        }
        if !has_len {
            out.extend_from_slice(format!("content-length: {}\r\n", self.body.len()).as_bytes());
        }
        out.extend_from_slice(b"\r\n");
        out.extend_from_slice(&self.body);
        if out.len() > MAX_REQUEST_BYTES {
            return Err(HttpError::RequestTooLarge(out.len()).into());
        }
        Ok(out)
    }

    fn validate_target(&self) -> Result<&str> {
        let t = self.target.as_str();
        if !t.starts_with('/') || t.contains(' ') || t.contains('\r') || t.contains('\n') {
            return Err(HttpError::InvalidTarget(t.chars().take(64).collect()).into());
        }
        Ok(t)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct IrohHttpResponse {
    pub status: u16,
    pub reason: String,
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    #[serde(with = "serde_bytes_b64", default)]
    pub body: Vec<u8>,
    /// ALPN the remote answered with (`DUMBPIPEV0` or `/lafto/hub/1`).
    pub alpn: String,
    pub elapsed_ms: u64,
}

impl IrohHttpResponse {
    pub fn is_ok(&self) -> bool {
        (200..300).contains(&self.status)
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    pub fn json<T: serde::de::DeserializeOwned>(&self) -> Result<T> {
        serde_json::from_slice(&self.body).map_err(|e| HttpError::Decode(e.to_string()).into())
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum HttpError {
    #[error("invalid HTTP method {0:?}")]
    InvalidMethod(String),
    #[error("invalid request target {0:?}")]
    InvalidTarget(String),
    #[error("invalid header {1} {0:?}")]
    InvalidHeader(String, &'static str),
    #[error("request of {0} bytes exceeds {MAX_REQUEST_BYTES}")]
    RequestTooLarge(usize),
    #[error("response exceeded {MAX_RESPONSE_BYTES} bytes")]
    ResponseTooLarge,
    #[error("remote closed the stream before sending a status line")]
    EmptyResponse,
    #[error("malformed HTTP status line {0:?}")]
    BadStatusLine(String),
    #[error("malformed header line {0:?}")]
    BadHeader(String),
    #[error("invalid chunked encoding")]
    BadChunked,
    #[error("body length mismatch: content-length {0}, received {1}")]
    LengthMismatch(usize, usize),
    #[error("timed out after {0}s waiting for the hub over Iroh")]
    Timeout(u64),
    #[error("could not decode JSON body: {0}")]
    Decode(String),
}

/// Run a fallible future under `timeout`, mapping expiry to [`HttpError::Timeout`].
async fn timed<T, E: Into<MeshError>>(
    fut: impl std::future::Future<Output = std::result::Result<T, E>>,
    timeout: Duration,
) -> Result<T> {
    match tokio::time::timeout(timeout, fut).await {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(e)) => Err(e.into()),
        Err(_) => Err(HttpError::Timeout(timeout.as_secs()).into()),
    }
}

/// Perform one HTTP request over Iroh, opening a fresh QUIC connection. In
/// [`WireMode::Dumbpipe`] that is required (one stream per connection); in
/// [`WireMode::Lafto`] prefer [`http_request_on`] to pipeline over a single connection.
pub async fn http_request(
    endpoint: &Endpoint,
    ticket: &EndpointTicket,
    req: &IrohHttpRequest,
    mode: WireMode,
    timeout: Duration,
) -> Result<IrohHttpResponse> {
    let started = std::time::Instant::now();
    // Reject malformed requests before paying for a connection, and serialize
    // the potentially large body once rather than again after connecting.
    let wire = req.to_wire()?;
    let addr = ticket.endpoint_addr().clone();
    let mut resp = timed(
        async {
            let conn = endpoint.connect(addr, mode.alpn()).await?;
            let _close = CloseConnection(conn.clone());
            http_request_wire_on(&conn, &wire, mode).await
        },
        timeout,
    )
    .await?;
    resp.elapsed_ms = started.elapsed().as_millis() as u64;
    Ok(resp)
}

/// Send one request over an existing connection (opens a new bidi stream).
pub async fn http_request_on(
    conn: &Connection,
    req: &IrohHttpRequest,
    mode: WireMode,
    timeout: Duration,
) -> Result<IrohHttpResponse> {
    let started = std::time::Instant::now();
    let wire = req.to_wire()?;
    let mut response = timed(http_request_wire_on(conn, &wire, mode), timeout).await?;
    response.elapsed_ms = started.elapsed().as_millis() as u64;
    Ok(response)
}

// One deadline covers opening, handshake, upload and download. Previously each
// phase received a fresh timeout, multiplying the caller's latency budget.
async fn http_request_wire_on(
    conn: &Connection,
    wire: &[u8],
    mode: WireMode,
) -> Result<IrohHttpResponse> {
    let (mut send, mut recv) = conn.open_bi().await?;
    if mode.handshake() {
        // The connecting side must write first: dumbpipe's listener blocks on exactly these
        // 5 bytes before it connects the stream to the local TCP target.
        send.write_all(&DUMBPIPE_HANDSHAKE).await?;
    }
    send.write_all(wire).await?;
    send.finish()
        .map_err(|_| std::io::Error::other("iroh send stream already closed"))?;
    let raw = recv.read_to_end(MAX_RESPONSE_BYTES).await?;
    let alpn = String::from_utf8_lossy(conn.alpn()).into_owned();
    let resp = parse_response(&raw, alpn)?;
    debug!(status = resp.status, bytes = resp.body.len(), alpn = %resp.alpn, "iroh http response");
    Ok(resp)
}

struct CloseConnection(Connection);
impl Drop for CloseConnection {
    fn drop(&mut self) {
        self.0.close(0u8.into(), b"done");
    }
}

/// Minimal HTTP/1.x response parser: status line, headers, then `Content-Length`, chunked,
/// or read-to-EOF body. Enough for the hub and for anything behind a reverse proxy.
pub fn parse_response(raw: &[u8], alpn: String) -> Result<IrohHttpResponse> {
    let head_end = find_head_end(raw).ok_or(HttpError::EmptyResponse)?;
    let head = std::str::from_utf8(&raw[..head_end])
        .map_err(|_| HttpError::BadStatusLine("non-utf8 head".into()))?;
    let mut lines = head.split("\r\n");
    let status_line = lines.next().ok_or(HttpError::EmptyResponse)?.trim_end();
    let mut parts = status_line.splitn(3, ' ');
    let version = parts.next().unwrap_or("");
    if !version.starts_with("HTTP/1.") {
        return Err(HttpError::BadStatusLine(status_line.chars().take(64).collect()).into());
    }
    let status: u16 = parts
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| HttpError::BadStatusLine(status_line.chars().take(64).collect()))?;
    let reason = parts.next().unwrap_or("").trim().to_string();
    let mut headers = Vec::new();
    for line in lines {
        let line = line.trim_end();
        if line.is_empty() {
            continue;
        }
        let Some((k, v)) = line.split_once(':') else {
            return Err(HttpError::BadHeader(line.chars().take(64).collect()).into());
        };
        headers.push((k.trim().to_string(), v.trim().to_string()));
    }
    let body = &raw[(head_end + 4).min(raw.len())..];
    let chunked = headers.iter().any(|(k, v)| {
        k.eq_ignore_ascii_case("transfer-encoding") && v.to_ascii_lowercase().contains("chunked")
    });
    let content = if chunked {
        decode_chunked(body)?
    } else if let Some((_, len)) = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
    {
        let want: usize = len.trim().parse().unwrap_or(0);
        if body.len() < want {
            return Err(HttpError::LengthMismatch(want, body.len()).into());
        }
        body[..want].to_vec()
    } else {
        body.to_vec()
    };
    Ok(IrohHttpResponse {
        status,
        reason,
        headers,
        body: content,
        alpn,
        elapsed_ms: 0,
    })
}

fn find_head_end(raw: &[u8]) -> Option<usize> {
    raw.windows(4).position(|w| w == b"\r\n\r\n")
}

fn decode_chunked(mut input: &[u8]) -> std::result::Result<Vec<u8>, HttpError> {
    let mut out = Vec::new();
    loop {
        let nl = input
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or(HttpError::BadChunked)?;
        let size_str = std::str::from_utf8(&input[..nl]).map_err(|_| HttpError::BadChunked)?;
        let size = usize::from_str_radix(size_str.split(';').next().unwrap_or("").trim(), 16)
            .map_err(|_| HttpError::BadChunked)?;
        input = &input[nl + 2..];
        if size == 0 {
            return Ok(out);
        }
        if input.len() < size + 2 {
            return Err(HttpError::BadChunked);
        }
        out.extend_from_slice(&input[..size]);
        input = &input[size + 2..];
    }
}

fn validate_header(value: &str, what: &'static str) -> Result<()> {
    if value.contains('\r') || value.contains('\n') || value.contains('\0') {
        return Err(HttpError::InvalidHeader(value.chars().take(32).collect(), what).into());
    }
    Ok(())
}

/// Serialize `Vec<u8>` as base64 in JSON (so it crosses the Tauri IPC boundary safely) while
/// staying raw bytes in binary formats.
mod serde_bytes_b64 {
    use data_encoding::BASE64;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &[u8], s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str(&BASE64.encode(v))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<Vec<u8>, D::Error> {
        let s = String::deserialize(d)?;
        if s.is_empty() {
            return Ok(Vec::new());
        }
        BASE64
            .decode(s.as_bytes())
            .map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MeshError;

    #[tokio::test]
    async fn deadline_drops_inflight_operation_without_retry() {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        let attempts = Arc::new(AtomicUsize::new(0));
        let drops = Arc::new(AtomicUsize::new(0));
        struct Dropped(Arc<AtomicUsize>);
        impl Drop for Dropped {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }
        let result: Result<()> = timed(
            async {
                attempts.fetch_add(1, Ordering::SeqCst);
                let _guard = Dropped(drops.clone());
                std::future::pending::<Result<()>>().await
            },
            Duration::from_millis(1),
        )
        .await;
        assert!(matches!(
            result,
            Err(MeshError::Http(HttpError::Timeout(_)))
        ));
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn serialises_a_post_request_with_content_length() {
        let body = serde_json::json!({"handle":"alice"});
        let req = IrohHttpRequest::json("POST", "/public/register", &body).bearer("lafto_token");
        let wire = String::from_utf8(req.to_wire().unwrap()).unwrap();
        assert!(wire.starts_with("POST /public/register HTTP/1.1\r\n"));
        assert!(wire.contains("host: iroh\r\nconnection: close\r\n"));
        assert!(wire.contains("authorization: Bearer lafto_token\r\n"));
        assert!(wire.contains(&format!("content-length: {}\r\n", body.to_string().len())));
        assert!(wire.ends_with("{\"handle\":\"alice\"}"));
    }

    #[test]
    fn get_requests_carry_zero_length() {
        let wire = String::from_utf8(IrohHttpRequest::get("/health").to_wire().unwrap()).unwrap();
        assert!(wire.starts_with("GET /health HTTP/1.1\r\n"));
        assert!(wire.contains("content-length: 0\r\n\r\n"));
    }

    #[test]
    fn rejects_header_injection_and_bad_targets() {
        let bad = IrohHttpRequest::new("GET", "/health").header("x-a", "v\r\nhost: evil");
        assert!(matches!(bad.to_wire(), Err(e) if e.to_string().contains("header")));
        assert!(IrohHttpRequest::new("GET", "health").to_wire().is_err());
        assert!(IrohHttpRequest::new("GET", "/health HTTP/1.1")
            .to_wire()
            .is_err());
        assert!(IrohHttpRequest::new("get", "/health").to_wire().is_err());
    }

    #[test]
    fn parses_http_10_with_content_length_and_chunked() {
        assert!(matches!(
            parse_response(
                b"HTTP/1.0 200 OK\r\nContent-Length: 12\r\n\r\n{\"ok\":tr",
                "x".into()
            ),
            Err(MeshError::Http(HttpError::LengthMismatch(12, 8)))
        ));
        let r = parse_response(
            b"HTTP/1.0 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\n\r\n{\"ok\":true}extra",
            "x".into(),
        )
        .unwrap();
        assert_eq!(r.status, 200);
        assert_eq!(r.reason, "OK");
        assert_eq!(r.text(), "{\"ok\":true}");
        assert_eq!(r.header("content-type"), Some("application/json"));
        let c = parse_response(
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n",
            "x".into(),
        )
        .unwrap();
        assert_eq!(c.text(), "hello");
        assert!(parse_response(b"", "x".into()).is_err());
        assert!(parse_response(b"garbage\r\n\r\n", "x".into()).is_err());
        assert!(parse_response(b"HTTP/1.0 200 OK\r\nbad-header-line\r\n\r\n", "x".into()).is_err());
        // HTTP/1.0 style with no content-length: body runs to EOF.
        let eof = parse_response(b"HTTP/1.0 200 OK\r\n\r\nwhole-body", "x".into()).unwrap();
        assert_eq!(eof.text(), "whole-body");
    }

    #[test]
    fn json_round_trips_bytes() {
        let req = IrohHttpRequest::json(
            "POST",
            "/public/submit",
            &serde_json::json!({"lean_code":"theorem main := by\n  trivial"}),
        );
        let s = serde_json::to_string(&req).unwrap();
        let back: IrohHttpRequest = serde_json::from_str(&s).unwrap();
        assert_eq!(back, req);
    }
}
