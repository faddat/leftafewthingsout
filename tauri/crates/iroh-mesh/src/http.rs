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
use tokio::io::{AsyncRead, AsyncReadExt};
use tracing::debug;

use crate::{MeshError, Result, DUMBPIPE_ALPN, DUMBPIPE_HANDSHAKE, LAFTO_HUB_ALPN};

/// Largest response body we will buffer (the hub's `/public/ledger?limit=500` is < 8 MiB).
pub const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
/// Largest request body (the hub caps `/public/submit` at 2 MiB of JSON, 256 KiB of Lean).
pub const MAX_REQUEST_BYTES: usize = 2 * 1024 * 1024;
/// Maximum HTTP request or status line length in bytes (8 KiB).
pub const MAX_REQUEST_LINE_BYTES: usize = 8 * 1024;
/// Maximum number of HTTP headers accepted on a request or response.
pub const MAX_HEADER_COUNT: usize = 100;
/// Maximum total size of an HTTP header block (start line + headers + CRLF terminator) in bytes (64 KiB).
pub const MAX_HEADER_BYTES: usize = 64 * 1024;
/// Maximum size of a single chunk in `Transfer-Encoding: chunked` framing.
pub const MAX_CHUNK_SIZE: usize = MAX_RESPONSE_BYTES;
/// Maximum number of chunks permitted in one chunked body.
pub const MAX_CHUNK_COUNT: usize = 65_536;
/// Maximum number of trailer headers after a terminal `0\r\n` chunk.
pub const MAX_TRAILER_HEADERS: usize = 32;
/// Per-operation idle timeout protecting against half-open stalled streams.
pub const STREAM_IO_TIMEOUT: Duration = Duration::from_secs(30);
/// Canonical request correlation header name propagated across proxied mesh requests.
pub const REQUEST_ID_HEADER: &str = "x-request-id";

/// Generate a random 128-bit lowercase hex correlation ID for `X-Request-Id`.
pub fn generate_request_id() -> String {
    let bytes: [u8; 16] = rand::random();
    data_encoding::HEXLOWER.encode(&bytes)
}

/// Returns `true` when `value` is a safe, non-empty `X-Request-Id` header value
/// (1..=128 printable visible ASCII bytes, no whitespace or control characters).
pub fn is_valid_request_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.bytes().all(|b| (0x21..=0x7e).contains(&b))
}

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

    /// Return the configured `X-Request-Id` header value, if present and non-empty.
    pub fn request_id(&self) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(REQUEST_ID_HEADER))
            .map(|(_, v)| v.trim())
            .filter(|v| !v.is_empty())
    }

    /// Set (or replace) the `X-Request-Id` correlation header on this request.
    pub fn with_request_id(mut self, id: impl Into<String>) -> Self {
        self.headers
            .retain(|(k, _)| !k.eq_ignore_ascii_case(REQUEST_ID_HEADER));
        self.headers.push((REQUEST_ID_HEADER.into(), id.into()));
        self
    }

    /// Ensure this request carries a valid `X-Request-Id` header, propagating an existing
    /// valid ID or generating a new 128-bit hex ID if absent.
    pub fn ensure_request_id(&mut self) -> String {
        if let Some(existing) = self.request_id().filter(|id| is_valid_request_id(id)) {
            return existing.to_string();
        }
        let generated = generate_request_id();
        self.headers
            .retain(|(k, _)| !k.eq_ignore_ascii_case(REQUEST_ID_HEADER));
        self.headers
            .push((REQUEST_ID_HEADER.into(), generated.clone()));
        generated
    }

    /// Serialise as HTTP/1.1 with `Connection: close` (the hub closes after each response
    /// anyway; being explicit keeps proxies honest). Enforces strict bounds on request line
    /// length (8 KiB), header count (100), total header bytes (64 KiB), and body/request size,
    /// validates header names/values against CRLF smuggling, and propagates or generates
    /// `X-Request-Id`.
    pub fn to_wire(&self) -> Result<Vec<u8>> {
        let target = self.validate_target()?;
        if self.method.is_empty()
            || self.method.len() > 32
            || !self
                .method
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b == b'-' || b == b'_')
        {
            return Err(HttpError::InvalidMethod(self.method.chars().take(16).collect()).into());
        }
        let request_line = format!("{} {} HTTP/1.1", self.method.as_str(), target);
        if request_line.len() > MAX_REQUEST_LINE_BYTES {
            return Err(HttpError::RequestLineTooLong(request_line.len()).into());
        }
        if self.body.len() > MAX_REQUEST_BYTES {
            return Err(HttpError::RequestTooLarge(self.body.len()).into());
        }
        if self.headers.len() > MAX_HEADER_COUNT {
            return Err(HttpError::TooManyHeaders(self.headers.len()).into());
        }
        let mut out = Vec::with_capacity(256 + self.body.len().min(MAX_REQUEST_BYTES));
        out.extend_from_slice(request_line.as_bytes());
        out.extend_from_slice(b"\r\n");
        out.extend_from_slice(
            b"host: iroh\r\nconnection: close\r\nuser-agent: lafto-iroh-mesh/1.0\r\naccept: application/json\r\n",
        );
        // 4 default headers above.
        let mut emitted_headers: usize = 4;
        let mut has_len = false;
        let mut has_request_id = false;
        for (name, value) in &self.headers {
            validate_header_name(name)?;
            validate_header_value(value)?;
            if name.eq_ignore_ascii_case("content-length") {
                let parsed = parse_content_length_strict(value)
                    .map_err(|_| HttpError::InvalidHeader(value.chars().take(32).collect(), "value"))?;
                if parsed != self.body.len() {
                    return Err(HttpError::LengthMismatch(parsed, self.body.len()).into());
                }
                has_len = true;
            }
            if name.eq_ignore_ascii_case(REQUEST_ID_HEADER) {
                let trimmed = value.trim();
                if !is_valid_request_id(trimmed) {
                    return Err(HttpError::InvalidHeader(
                        value.chars().take(32).collect(),
                        "value",
                    )
                    .into());
                }
                has_request_id = true;
            }
            emitted_headers += 1;
            if emitted_headers > MAX_HEADER_COUNT {
                return Err(HttpError::TooManyHeaders(emitted_headers).into());
            }
            out.extend_from_slice(format!("{}: {}\r\n", name.as_str(), value.as_str()).as_bytes());
            if out.len() + 2 > MAX_HEADER_BYTES {
                return Err(HttpError::HeadersTooLarge(out.len() + 2).into());
            }
        }
        if !has_request_id {
            emitted_headers += 1;
            if emitted_headers > MAX_HEADER_COUNT {
                return Err(HttpError::TooManyHeaders(emitted_headers).into());
            }
            let req_id = generate_request_id();
            out.extend_from_slice(format!("{REQUEST_ID_HEADER}: {req_id}\r\n").as_bytes());
        }
        if !has_len {
            emitted_headers += 1;
            if emitted_headers > MAX_HEADER_COUNT {
                return Err(HttpError::TooManyHeaders(emitted_headers).into());
            }
            out.extend_from_slice(format!("content-length: {}\r\n", self.body.len()).as_bytes());
        }
        let head_bytes = out.len() + 2;
        if head_bytes > MAX_HEADER_BYTES {
            return Err(HttpError::HeadersTooLarge(head_bytes).into());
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
        if !t.starts_with('/')
            || t.bytes().any(|b| b <= 0x20 || b == 0x7f)
        {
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
    #[error("HTTP start line of {0} bytes exceeds {MAX_REQUEST_LINE_BYTES}")]
    RequestLineTooLong(usize),
    #[error("HTTP header count {0} exceeds {MAX_HEADER_COUNT}")]
    TooManyHeaders(usize),
    #[error("HTTP header block of {0} bytes exceeds {MAX_HEADER_BYTES}")]
    HeadersTooLarge(usize),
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
    #[error("HTTP chunk size {0} exceeds {MAX_CHUNK_SIZE}")]
    ChunkTooLarge(usize),
    #[error("body length mismatch: content-length {0}, received {1}")]
    LengthMismatch(usize, usize),
    #[error("timed out after {0}s waiting for the hub over Iroh")]
    Timeout(u64),
    #[error("half-open HTTP stream stalled for {0}s")]
    StreamIdleTimeout(u64),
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
    let idle_timeout = timeout.min(STREAM_IO_TIMEOUT);
    let mut resp = timed(
        async {
            let conn = endpoint.connect(addr, mode.alpn()).await?;
            let _close = CloseConnection(conn.clone());
            http_request_wire_on(&conn, &wire, mode, idle_timeout).await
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
    let idle_timeout = timeout.min(STREAM_IO_TIMEOUT);
    let mut response = timed(
        http_request_wire_on(conn, &wire, mode, idle_timeout),
        timeout,
    )
    .await?;
    response.elapsed_ms = started.elapsed().as_millis() as u64;
    Ok(response)
}

/// Incrementally read an HTTP response stream with a per-read idle timeout (protecting
/// against half-open streams), enforcing [`MAX_HEADER_BYTES`] as soon as headers arrive and
/// [`MAX_RESPONSE_BYTES`] overall.
pub async fn read_bounded_response<R: AsyncRead + Unpin>(
    reader: &mut R,
    idle_timeout: Duration,
) -> Result<Vec<u8>> {
    let mut raw = Vec::new();
    let mut chunk = [0u8; 8192];
    let mut seen_head_end = false;
    loop {
        let read_res = tokio::time::timeout(idle_timeout, reader.read(&mut chunk))
            .await
            .map_err(|_| HttpError::StreamIdleTimeout(idle_timeout.as_secs()))?;
        let n = read_res?;
        if n == 0 {
            break;
        }
        if raw.len().saturating_add(n) > MAX_RESPONSE_BYTES {
            return Err(HttpError::ResponseTooLarge.into());
        }
        raw.extend_from_slice(&chunk[..n]);
        if !seen_head_end {
            if let Some(pos) = find_head_end(&raw) {
                if pos + 4 > MAX_HEADER_BYTES {
                    return Err(HttpError::HeadersTooLarge(pos + 4).into());
                }
                seen_head_end = true;
            } else if raw.len() > MAX_HEADER_BYTES {
                return Err(HttpError::HeadersTooLarge(raw.len()).into());
            }
        }
    }
    Ok(raw)
}

// One deadline covers opening, handshake, upload and download. Previously each
// phase received a fresh timeout, multiplying the caller's latency budget.
async fn http_request_wire_on(
    conn: &Connection,
    wire: &[u8],
    mode: WireMode,
    idle_timeout: Duration,
) -> Result<IrohHttpResponse> {
    let (mut send, mut recv) = conn.open_bi().await?;
    if mode.handshake() {
        // The connecting side must write first: dumbpipe's listener blocks on exactly these
        // 5 bytes before it connects the stream to the local TCP target.
        tokio::time::timeout(idle_timeout, send.write_all(&DUMBPIPE_HANDSHAKE))
            .await
            .map_err(|_| HttpError::StreamIdleTimeout(idle_timeout.as_secs()))??;
    }
    tokio::time::timeout(idle_timeout, send.write_all(wire))
        .await
        .map_err(|_| HttpError::StreamIdleTimeout(idle_timeout.as_secs()))??;
    send.finish()
        .map_err(|_| std::io::Error::other("iroh send stream already closed"))?;
    let raw = match read_bounded_response(&mut recv, idle_timeout).await {
        Ok(buf) => buf,
        Err(err) => {
            let _ = recv.stop(0u8.into());
            return Err(err);
        }
    };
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

/// Validate a raw proxied HTTP/1.x request header block (up to and including `\r\n\r\n`)
/// against strict size/count/framing limits and ensure `X-Request-Id` is present.
///
/// If the request already carries a valid `X-Request-Id`, it is propagated unchanged;
/// otherwise a fresh 128-bit hex ID is generated and appended before the final `\r\n`.
/// Returns `(rewritten_head_bytes, request_id)`.
pub fn rewrite_proxied_http_request_head(raw_head: &[u8]) -> Result<(Vec<u8>, String)> {
    if raw_head.len() > MAX_HEADER_BYTES {
        return Err(HttpError::HeadersTooLarge(raw_head.len()).into());
    }
    let head_end = find_head_end(raw_head).ok_or(HttpError::EmptyResponse)?;
    if head_end + 4 > MAX_HEADER_BYTES {
        return Err(HttpError::HeadersTooLarge(head_end + 4).into());
    }
    let head = std::str::from_utf8(&raw_head[..head_end])
        .map_err(|_| HttpError::BadStatusLine("non-utf8 request head".into()))?;
    let mut lines = head.split("\r\n");
    let req_line = lines.next().ok_or(HttpError::EmptyResponse)?;
    if req_line.len() > MAX_REQUEST_LINE_BYTES {
        return Err(HttpError::RequestLineTooLong(req_line.len()).into());
    }
    if req_line.contains('\r') || req_line.contains('\n') || req_line.contains('\0') {
        return Err(HttpError::BadStatusLine(req_line.chars().take(64).collect()).into());
    }
    let mut parts = req_line.split(' ');
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("");
    let version = parts.next().unwrap_or("");
    if parts.next().is_some() {
        return Err(HttpError::BadStatusLine(req_line.chars().take(64).collect()).into());
    }
    if method.is_empty()
        || method.len() > 32
        || !method
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b == b'-' || b == b'_')
    {
        return Err(HttpError::InvalidMethod(method.chars().take(16).collect()).into());
    }
    if target.is_empty()
        || (!target.starts_with('/') && target != "*")
        || target.bytes().any(|b| b <= 0x20 || b == 0x7f)
    {
        return Err(HttpError::InvalidTarget(target.chars().take(64).collect()).into());
    }
    if version != "HTTP/1.0" && version != "HTTP/1.1" {
        return Err(HttpError::BadStatusLine(req_line.chars().take(64).collect()).into());
    }

    let mut header_count: usize = 0;
    let mut content_length: Option<usize> = None;
    let mut has_transfer_encoding = false;
    let mut existing_request_id: Option<String> = None;

    for line in lines {
        if line.is_empty() {
            continue;
        }
        if line.contains('\r') || line.contains('\n') || line.contains('\0') {
            return Err(HttpError::BadHeader(line.chars().take(64).collect()).into());
        }
        header_count += 1;
        if header_count > MAX_HEADER_COUNT {
            return Err(HttpError::TooManyHeaders(header_count).into());
        }
        let Some((k, v)) = line.split_once(':') else {
            return Err(HttpError::BadHeader(line.chars().take(64).collect()).into());
        };
        validate_header_name(k)?;
        let val = v.trim();
        validate_header_value(val)?;

        if k.eq_ignore_ascii_case("content-length") {
            let parsed = parse_content_length_strict(val)?;
            if parsed > MAX_REQUEST_BYTES {
                return Err(HttpError::RequestTooLarge(parsed).into());
            }
            if let Some(prev) = content_length {
                if prev != parsed {
                    return Err(HttpError::BadHeader("conflicting content-length".into()).into());
                }
            }
            content_length = Some(parsed);
        } else if k.eq_ignore_ascii_case("transfer-encoding") {
            has_transfer_encoding = true;
        } else if k.eq_ignore_ascii_case(REQUEST_ID_HEADER) && existing_request_id.is_none() {
            if !is_valid_request_id(val) {
                return Err(HttpError::InvalidHeader(val.chars().take(32).collect(), "value").into());
            }
            existing_request_id = Some(val.to_string());
        }
    }

    if has_transfer_encoding && content_length.is_some() {
        return Err(
            HttpError::BadHeader("conflicting transfer-encoding and content-length".into()).into(),
        );
    }

    if let Some(req_id) = existing_request_id {
        return Ok((raw_head[..head_end + 4].to_vec(), req_id));
    }

    if header_count + 1 > MAX_HEADER_COUNT {
        return Err(HttpError::TooManyHeaders(header_count + 1).into());
    }
    let req_id = generate_request_id();
    let injected = format!("\r\n{REQUEST_ID_HEADER}: {req_id}\r\n\r\n");
    let new_len = head_end + injected.len();
    if new_len > MAX_HEADER_BYTES {
        return Err(HttpError::HeadersTooLarge(new_len).into());
    }
    let mut out = Vec::with_capacity(new_len);
    out.extend_from_slice(&raw_head[..head_end]);
    out.extend_from_slice(injected.as_bytes());
    Ok((out, req_id))
}

/// Minimal HTTP/1.x response parser: status line, headers, then `Content-Length`, chunked,
/// or read-to-EOF body. Enforces strict bounds on status line length (8 KiB), header count
/// (100), total header bytes (64 KiB), body size (`MAX_RESPONSE_BYTES`), and chunk framing.
pub fn parse_response(raw: &[u8], alpn: String) -> Result<IrohHttpResponse> {
    if raw.len() > MAX_RESPONSE_BYTES {
        return Err(HttpError::ResponseTooLarge.into());
    }
    let search_window = &raw[..raw.len().min(MAX_HEADER_BYTES)];
    let head_end = match find_head_end(search_window) {
        Some(pos) => pos,
        None => {
            if raw.len() > MAX_HEADER_BYTES {
                return Err(HttpError::HeadersTooLarge(raw.len()).into());
            }
            return Err(HttpError::EmptyResponse.into());
        }
    };
    if head_end + 4 > MAX_HEADER_BYTES {
        return Err(HttpError::HeadersTooLarge(head_end + 4).into());
    }
    let head = std::str::from_utf8(&raw[..head_end])
        .map_err(|_| HttpError::BadStatusLine("non-utf8 head".into()))?;
    let mut lines = head.split("\r\n");
    let status_line = lines.next().ok_or(HttpError::EmptyResponse)?;
    if status_line.len() > MAX_REQUEST_LINE_BYTES {
        return Err(HttpError::RequestLineTooLong(status_line.len()).into());
    }
    if status_line.contains('\r') || status_line.contains('\n') || status_line.contains('\0') {
        return Err(HttpError::BadStatusLine(status_line.chars().take(64).collect()).into());
    }
    let mut parts = status_line.splitn(3, ' ');
    let version = parts.next().unwrap_or("");
    if version != "HTTP/1.0" && version != "HTTP/1.1" {
        return Err(HttpError::BadStatusLine(status_line.chars().take(64).collect()).into());
    }
    let status_str = parts.next().unwrap_or("");
    if status_str.len() != 3 || !status_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err(HttpError::BadStatusLine(status_line.chars().take(64).collect()).into());
    }
    let status: u16 = status_str
        .parse()
        .ok()
        .filter(|s| (100..=599).contains(s))
        .ok_or_else(|| HttpError::BadStatusLine(status_line.chars().take(64).collect()))?;
    let reason = parts.next().unwrap_or("").trim().to_string();

    let mut headers = Vec::new();
    let mut content_length: Option<usize> = None;
    let mut chunked = false;

    for line in lines {
        if line.is_empty() {
            continue;
        }
        if line.contains('\r') || line.contains('\n') || line.contains('\0') {
            return Err(HttpError::BadHeader(line.chars().take(64).collect()).into());
        }
        if headers.len() >= MAX_HEADER_COUNT {
            return Err(HttpError::TooManyHeaders(headers.len() + 1).into());
        }
        let Some((k, v)) = line.split_once(':') else {
            return Err(HttpError::BadHeader(line.chars().take(64).collect()).into());
        };
        validate_header_name(k)?;
        let val = v.trim();
        validate_header_value(val)?;

        if k.eq_ignore_ascii_case("transfer-encoding") {
            let lowered = val.to_ascii_lowercase();
            if lowered.split(',').any(|t| t.trim() == "chunked") {
                chunked = true;
            }
        } else if k.eq_ignore_ascii_case("content-length") {
            let parsed = parse_content_length_strict(val)?;
            if parsed > MAX_RESPONSE_BYTES {
                return Err(HttpError::ResponseTooLarge.into());
            }
            if let Some(prev) = content_length {
                if prev != parsed {
                    return Err(HttpError::BadHeader("conflicting content-length".into()).into());
                }
            }
            content_length = Some(parsed);
        }

        headers.push((k.to_string(), val.to_string()));
    }

    if chunked && content_length.is_some() {
        return Err(
            HttpError::BadHeader("conflicting transfer-encoding and content-length".into()).into(),
        );
    }

    let body = &raw[(head_end + 4).min(raw.len())..];
    let content = if chunked {
        decode_chunked(body)?
    } else if let Some(want) = content_length {
        if body.len() < want {
            return Err(HttpError::LengthMismatch(want, body.len()).into());
        }
        body[..want].to_vec()
    } else {
        if body.len() > MAX_RESPONSE_BYTES {
            return Err(HttpError::ResponseTooLarge.into());
        }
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

fn parse_content_length_strict(val: &str) -> std::result::Result<usize, HttpError> {
    let trimmed = val.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return Err(HttpError::BadHeader(format!(
            "invalid content-length {:?}",
            trimmed.chars().take(32).collect::<String>()
        )));
    }
    trimmed.parse::<usize>().map_err(|_| {
        HttpError::BadHeader(format!(
            "content-length overflow {:?}",
            trimmed.chars().take(32).collect::<String>()
        ))
    })
}

fn decode_chunked(mut input: &[u8]) -> std::result::Result<Vec<u8>, HttpError> {
    let mut out = Vec::new();
    let mut chunk_count: usize = 0;
    loop {
        let search_len = input.len().min(MAX_REQUEST_LINE_BYTES.saturating_add(2));
        let nl = input[..search_len]
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or(HttpError::BadChunked)?;
        if nl > MAX_REQUEST_LINE_BYTES {
            return Err(HttpError::BadChunked);
        }
        let size_line = std::str::from_utf8(&input[..nl]).map_err(|_| HttpError::BadChunked)?;
        let (size_part, ext_part) = match size_line.split_once(';') {
            Some((s, ext)) => (s, Some(ext)),
            None => (size_line, None),
        };
        let size_hex = size_part.trim_matches(|c| c == ' ' || c == '\t');
        // Reject empty sizes, leading +/- signs, non-hex characters, or > 64-bit hex lengths.
        if size_hex.is_empty()
            || size_hex.len() > 16
            || !size_hex.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(HttpError::BadChunked);
        }
        if let Some(ext) = ext_part {
            if ext.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0) {
                return Err(HttpError::BadChunked);
            }
        }
        let size = usize::from_str_radix(size_hex, 16).map_err(|_| HttpError::BadChunked)?;
        input = &input[nl + 2..];
        if size == 0 {
            // Validate optional trailers and required terminal CRLF, with no trailing garbage.
            let mut trailer_count: usize = 0;
            let mut trailer_bytes: usize = 0;
            loop {
                if input.starts_with(b"\r\n") {
                    input = &input[2..];
                    if !input.is_empty() {
                        return Err(HttpError::BadChunked);
                    }
                    return Ok(out);
                }
                let line_end = input
                    .windows(2)
                    .position(|w| w == b"\r\n")
                    .ok_or(HttpError::BadChunked)?;
                trailer_count += 1;
                if trailer_count > MAX_TRAILER_HEADERS {
                    return Err(HttpError::TooManyHeaders(trailer_count));
                }
                trailer_bytes = trailer_bytes.saturating_add(line_end + 2);
                if trailer_bytes > MAX_HEADER_BYTES {
                    return Err(HttpError::HeadersTooLarge(trailer_bytes));
                }
                let line =
                    std::str::from_utf8(&input[..line_end]).map_err(|_| HttpError::BadChunked)?;
                let Some((k, v)) = line.split_once(':') else {
                    return Err(HttpError::BadChunked);
                };
                if validate_header_name(k).is_err() || validate_header_value(v.trim()).is_err() {
                    return Err(HttpError::BadChunked);
                }
                input = &input[line_end + 2..];
            }
        }
        chunk_count += 1;
        if chunk_count > MAX_CHUNK_COUNT {
            return Err(HttpError::BadChunked);
        }
        if size > MAX_CHUNK_SIZE {
            return Err(HttpError::ChunkTooLarge(size));
        }
        if out
            .len()
            .checked_add(size)
            .is_none_or(|total| total > MAX_RESPONSE_BYTES)
        {
            return Err(HttpError::ResponseTooLarge);
        }
        let needed = size.checked_add(2).ok_or(HttpError::ChunkTooLarge(size))?;
        if input.len() < needed {
            return Err(HttpError::BadChunked);
        }
        if &input[size..size + 2] != b"\r\n" {
            return Err(HttpError::BadChunked);
        }
        out.extend_from_slice(&input[..size]);
        input = &input[needed..];
    }
}

/// RFC 9110 token character check for HTTP header field names.
fn is_tchar(b: u8) -> bool {
    matches!(
        b,
        b'!' | b'#' | b'$' | b'%' | b'&' | b'\'' | b'*' | b'+' | b'-' | b'.' | b'^' | b'_' | b'`' | b'|' | b'~'
            | b'0'..=b'9'
            | b'A'..=b'Z'
            | b'a'..=b'z'
    )
}

fn validate_header_name(name: &str) -> Result<()> {
    if name.is_empty() || !name.bytes().all(is_tchar) {
        return Err(HttpError::InvalidHeader(name.chars().take(32).collect(), "name").into());
    }
    Ok(())
}

fn validate_header_value(value: &str) -> Result<()> {
    if value
        .bytes()
        .any(|b| b == b'\r' || b == b'\n' || b == 0 || (b < 0x20 && b != b'\t') || b == 0x7f)
    {
        return Err(HttpError::InvalidHeader(value.chars().take(32).collect(), "value").into());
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

    #[test]
    fn rejects_oversized_request_line_header_count_and_header_bytes() {
        // Request line > 8 KiB
        let long_path = format!("/{}", "a".repeat(MAX_REQUEST_LINE_BYTES));
        let err = IrohHttpRequest::get(long_path.clone()).to_wire().unwrap_err();
        assert!(matches!(err, MeshError::Http(HttpError::RequestLineTooLong(_))));

        let raw_long_req = format!("GET {long_path} HTTP/1.1\r\nhost: iroh\r\n\r\n");
        assert!(matches!(
            rewrite_proxied_http_request_head(raw_long_req.as_bytes()),
            Err(MeshError::Http(HttpError::RequestLineTooLong(_)))
        ));

        let raw_long_status = format!("HTTP/1.1 200 {}\r\n\r\n", "X".repeat(MAX_REQUEST_LINE_BYTES));
        assert!(matches!(
            parse_response(raw_long_status.as_bytes(), "x".into()),
            Err(MeshError::Http(HttpError::RequestLineTooLong(_)))
        ));

        // Header count > 100
        let mut req_many = IrohHttpRequest::get("/health");
        for i in 0..=MAX_HEADER_COUNT {
            req_many = req_many.header(format!("x-h-{i}"), "v");
        }
        assert!(matches!(
            req_many.to_wire(),
            Err(MeshError::Http(HttpError::TooManyHeaders(_)))
        ));

        let mut resp_many = String::from("HTTP/1.1 200 OK\r\n");
        for i in 0..=MAX_HEADER_COUNT {
            resp_many.push_str(&format!("x-h-{i}: v\r\n"));
        }
        resp_many.push_str("\r\n");
        assert!(matches!(
            parse_response(resp_many.as_bytes(), "x".into()),
            Err(MeshError::Http(HttpError::TooManyHeaders(_)))
        ));

        // Total header bytes > 64 KiB
        let mut req_big_headers = IrohHttpRequest::get("/health");
        let big_val = "x".repeat(4096);
        for i in 0..20 {
            req_big_headers = req_big_headers.header(format!("x-big-{i}"), big_val.clone());
        }
        assert!(matches!(
            req_big_headers.to_wire(),
            Err(MeshError::Http(HttpError::HeadersTooLarge(_)))
        ));

        let mut resp_big_headers = String::from("HTTP/1.1 200 OK\r\n");
        for i in 0..20 {
            resp_big_headers.push_str(&format!("x-big-{i}: {big_val}\r\n"));
        }
        resp_big_headers.push_str("\r\n");
        assert!(matches!(
            parse_response(resp_big_headers.as_bytes(), "x".into()),
            Err(MeshError::Http(HttpError::HeadersTooLarge(_)))
        ));

        // Oversized Content-Length on proxied request (> MAX_REQUEST_BYTES)
        let huge_cl = format!(
            "POST /public/submit HTTP/1.1\r\nhost: iroh\r\ncontent-length: {}\r\n\r\n",
            MAX_REQUEST_BYTES + 1
        );
        assert!(matches!(
            rewrite_proxied_http_request_head(huge_cl.as_bytes()),
            Err(MeshError::Http(HttpError::RequestTooLarge(_)))
        ));
    }

    #[test]
    fn rejects_malformed_and_oversized_chunked_encoding() {
        let cases: &[&[u8]] = &[
            // Missing CRLF after chunk payload
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhelloXX0\r\n\r\n",
            // Missing terminal CRLF after 0-chunk
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n",
            // Trailing smuggled bytes after terminal chunk
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\nsmuggled",
            // Leading '+' sign on hex chunk size
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n+5\r\nhello\r\n0\r\n\r\n",
            // Non-hex chunk size
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\nhello\r\n0\r\n\r\n",
            // Truncated payload
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n10\r\nshort\r\n0\r\n\r\n",
        ];
        for raw in cases {
            assert!(
                matches!(parse_response(raw, "x".into()), Err(MeshError::Http(HttpError::BadChunked))),
                "expected BadChunked for {:?}",
                String::from_utf8_lossy(raw)
            );
        }

        // Oversized chunk (> MAX_CHUNK_SIZE = 16 MiB = 0x1000000)
        let oversized = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1000001\r\nabc\r\n0\r\n\r\n";
        assert!(matches!(
            parse_response(oversized, "x".into()),
            Err(MeshError::Http(HttpError::ChunkTooLarge(_)))
        ));

        // Conflicting Transfer-Encoding and Content-Length
        let conflicting = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Length: 5\r\n\r\n5\r\nhello\r\n0\r\n\r\n";
        assert!(matches!(
            parse_response(conflicting, "x".into()),
            Err(MeshError::Http(HttpError::BadHeader(_)))
        ));

        // Invalid non-numeric Content-Length must error instead of defaulting to 0
        let bad_cl = b"HTTP/1.1 200 OK\r\nContent-Length: notanumber\r\n\r\nhello";
        assert!(matches!(
            parse_response(bad_cl, "x".into()),
            Err(MeshError::Http(HttpError::BadHeader(_)))
        ));

        // Valid multi-chunk with extension and trailer passes
        let valid = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5;ext=1\r\nhello\r\n6\r\n world\r\n0\r\nx-checksum: abc\r\n\r\n";
        let resp = parse_response(valid, "x".into()).unwrap();
        assert_eq!(resp.text(), "hello world");
    }

    #[test]
    fn x_request_id_generated_and_propagated() {
        // Generated when absent in IrohHttpRequest::to_wire
        let wire = String::from_utf8(IrohHttpRequest::get("/health").to_wire().unwrap()).unwrap();
        let id_line = wire
            .lines()
            .find(|l| l.to_ascii_lowercase().starts_with("x-request-id:"))
            .expect("x-request-id header must be generated");
        let generated = id_line.split_once(':').unwrap().1.trim();
        assert_eq!(generated.len(), 32);
        assert!(generated.bytes().all(|b| b.is_ascii_hexdigit()));

        // Propagated unchanged when explicitly supplied
        let custom = IrohHttpRequest::get("/health").with_request_id("trace-42-abc");
        assert_eq!(custom.request_id(), Some("trace-42-abc"));
        let wire2 = String::from_utf8(custom.to_wire().unwrap()).unwrap();
        let id_lines: Vec<&str> = wire2
            .lines()
            .filter(|l| l.to_ascii_lowercase().starts_with("x-request-id:"))
            .collect();
        assert_eq!(id_lines, vec!["x-request-id: trace-42-abc"]);

        // Proxied request head without X-Request-Id gets one injected
        let raw_without = b"GET /public/info HTTP/1.1\r\nhost: 127.0.0.1\r\n\r\n";
        let (rewritten, id) = rewrite_proxied_http_request_head(raw_without).unwrap();
        assert_eq!(id.len(), 32);
        let rewritten_str = String::from_utf8(rewritten).unwrap();
        assert!(rewritten_str.contains(&format!("x-request-id: {id}\r\n\r\n")));

        // Proxied request head with existing X-Request-Id propagates it verbatim
        let raw_with = b"GET /public/info HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Request-Id: upstream-999\r\n\r\n";
        let (propagated, id2) = rewrite_proxied_http_request_head(raw_with).unwrap();
        assert_eq!(id2, "upstream-999");
        assert_eq!(propagated, raw_with);
    }

    #[tokio::test]
    async fn half_open_stream_times_out_in_bounded_response_reader() {
        use tokio::io::AsyncWriteExt;

        // Half-open writer sends partial headers and stalls without closing
        let (mut client_read, mut server_write) = tokio::io::duplex(1024);
        server_write
            .write_all(b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n")
            .await
            .unwrap();
        let err = read_bounded_response(&mut client_read, Duration::from_millis(25))
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            MeshError::Http(HttpError::StreamIdleTimeout(_))
        ));
        drop(server_write);

        // Oversized header stream (> 64 KiB without \r\n\r\n) aborts immediately
        let (mut client_read2, mut server_write2) = tokio::io::duplex(128 * 1024);
        let spam = vec![b'A'; MAX_HEADER_BYTES + 1024];
        tokio::spawn(async move {
            let _ = server_write2.write_all(&spam).await;
        });
        let err2 = read_bounded_response(&mut client_read2, Duration::from_secs(2))
            .await
            .unwrap_err();
        assert!(matches!(
            err2,
            MeshError::Http(HttpError::HeadersTooLarge(_))
        ));
    }
}
