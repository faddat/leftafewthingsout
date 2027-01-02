//! Public contributor protocol only. Never forward unparsed HTTP or arbitrary TCP.

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

pub mod doctor;
pub mod manifest;

pub use doctor::{run_doctor, CheckStatus, DoctorCheck, DoctorOptions, DoctorReport};
pub use manifest::{
    sha256_hex, GatewayManifest, ManifestError, DEFAULT_FEE_BPS, DEFAULT_MIN_CLIENT_VERSION,
    FEE_RECIPIENT, MANIFEST_SCHEMA_VERSION, PROTOCOL_VERSION,
};

use http_body_util::{BodyExt, Full, Limited};
use hyper::{
    body::{Bytes, Incoming},
    header::{HeaderName, HeaderValue},
    server::conn::http1,
    service::service_fn,
    HeaderMap, Request, Response, StatusCode,
};
use hyper_util::rt::TokioIo;
use iroh::{endpoint::Connection, Endpoint, SecretKey, TransportAddr};
use iroh_tickets::endpoint::EndpointTicket;
use std::{
    convert::Infallible,
    fs,
    future::Future,
    io::{self, Write},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::{sync::Semaphore, time::timeout};

pub type Reply = Response<Full<Bytes>>;
pub type ResultBox<T> = Result<T, Box<dyn std::error::Error>>;

/// Primary public contributor ALPN (strictly separated from private control ALPNs).
pub const PUBLIC_ALPN_STR: &str = "lafto/public/v1";
/// Primary public contributor ALPN bytes.
pub const PUBLIC_ALPN: &[u8] = b"lafto/public/v1";
/// Legacy public native ALPN retained for backwards compatibility with older clients.
pub const LEGACY_NATIVE_ALPN: &[u8] = b"/lafto/hub/1";
/// Legacy dumbpipe compatibility ALPN.
pub const DUMBPIPE_ALPN: &[u8] = b"DUMBPIPEV0";
/// Canonical private control ALPN that public gateways must NEVER serve or dial.
pub const PRIVATE_CONTROL_ALPN: &[u8] = b"lafto/control/v1";
/// Known private control/admin ALPN prefixes and identifiers.
pub const PRIVATE_CONTROL_ALPNS: &[&[u8]] = &[
    b"lafto/control/v1",
    b"/lafto/control/1",
    b"/lafto/admin/1",
    b"lafto/private/v1",
];

/// Correlation header propagated end-to-end through the public HTTP proxy.
pub const REQUEST_ID_HEADER: &str = "x-request-id";
const INFO: &str = "/public/info";
static REQUEST_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Return `true` if `alpn` belongs to a private control/admin plane.
pub fn is_private_control_alpn(alpn: &[u8]) -> bool {
    if PRIVATE_CONTROL_ALPNS.contains(&alpn) {
        return true;
    }
    let lowered = String::from_utf8_lossy(alpn).to_ascii_lowercase();
    lowered.contains("control") || lowered.contains("admin") || lowered.contains("private")
}

/// Return `true` only for explicitly permitted public contributor ALPNs.
pub fn is_public_alpn(alpn: &[u8]) -> bool {
    !is_private_control_alpn(alpn)
        && matches!(
            alpn,
            PUBLIC_ALPN | LEGACY_NATIVE_ALPN | DUMBPIPE_ALPN | iroh_ping::ALPN
        )
}

/// Return the ordered list of ALPNs bound by the public contributor gateway.
pub fn public_gateway_alpns() -> Vec<Vec<u8>> {
    vec![
        PUBLIC_ALPN.to_vec(),
        LEGACY_NATIVE_ALPN.to_vec(),
        DUMBPIPE_ALPN.to_vec(),
        iroh_ping::ALPN.to_vec(),
    ]
}

/// Validate that an outbound ALPN is an allowed public contributor protocol
/// and never a private control ALPN.
pub fn validate_outbound_public_alpn(alpn: &[u8]) -> Result<(), &'static str> {
    if is_private_control_alpn(alpn) {
        return Err("refusing to dial private control ALPN from public client");
    }
    if !is_public_alpn(alpn) {
        return Err("refusing to dial non-public ALPN from public client");
    }
    Ok(())
}

/// Generate a unique, header-safe correlation ID for `X-Request-Id`.
pub fn generate_request_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = REQUEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let key_bytes = SecretKey::generate().to_bytes();
    let rand_hex = data_encoding::HEXLOWER.encode(&key_bytes[..6]);
    format!("req-{nanos:x}-{seq:x}-{rand_hex}")
}

/// Extract a valid `X-Request-Id` from `headers` or generate a fresh one.
pub fn resolve_request_id(headers: &HeaderMap) -> String {
    if let Some(raw) = headers.get(REQUEST_ID_HEADER) {
        if let Ok(text) = raw.to_str() {
            let trimmed = text.trim();
            if !trimmed.is_empty()
                && trimmed.len() <= 128
                && trimmed
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
            {
                return trimmed.to_owned();
            }
        }
    }
    generate_request_id()
}

fn reply(code: u16, request_id: &str, data: impl Into<Bytes>) -> Reply {
    let mut response = Response::new(Full::new(data.into()));
    *response.status_mut() =
        StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let headers = response.headers_mut();
    headers.insert(
        hyper::header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    headers.insert(
        hyper::header::CACHE_CONTROL,
        HeaderValue::from_static("no-store"),
    );
    if let Ok(value) = HeaderValue::from_str(request_id) {
        headers.insert(HeaderName::from_static(REQUEST_ID_HEADER), value);
    }
    response
}

fn error(code: u16, request_id: &str) -> Reply {
    reply(code, request_id, format!(r#"{{"ok":false,"status":{code}}}"#))
}

/// Return `true` only for the strict allowlist of public contributor HTTP routes.
pub fn is_allowed_public_path(method: &str, path: &str) -> bool {
    match (method, path) {
        ("GET", "/health" | INFO | "/public/leaderboard")
        | ("POST", "/public/register" | "/public/lease" | "/public/submit") => true,
        ("GET", p) => p
            .strip_prefix("/public/node/pub_")
            .is_some_and(|s| s.len() == 12 && s.bytes().all(|b| b.is_ascii_hexdigit())),
        _ => false,
    }
}

/// Normalized upstream request produced by [`PublicGateway`] after enforcing
/// route allowlists, auth checks, body limits, and `X-Request-Id` resolution.
#[derive(Clone, Debug)]
pub struct UpstreamRequest {
    pub method: String,
    pub path: String,
    pub request_id: String,
    pub authorization: Option<String>,
    pub body: Bytes,
}

/// Normalized upstream response returned to [`PublicGateway`].
#[derive(Clone, Debug)]
pub struct UpstreamResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

type UpstreamFuture = Pin<Box<dyn Future<Output = Result<UpstreamResponse, String>> + Send>>;
type UpstreamHandler = Arc<dyn Fn(UpstreamRequest) -> UpstreamFuture + Send + Sync>;

enum Upstream {
    Http {
        client: reqwest::Client,
        port: u16,
    },
    Custom(UpstreamHandler),
}

/// Public contributor HTTP proxy enforcing route allowlists, body/rate limits,
/// and `X-Request-Id` correlation header propagation.
pub struct PublicGateway {
    upstream: Upstream,
    registrations: Mutex<(Instant, u32)>,
    requests: Semaphore,
}

impl PublicGateway {
    pub fn new(port: u16) -> ResultBox<Self> {
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .build()?;
        Ok(Self {
            upstream: Upstream::Http { client, port },
            registrations: Mutex::new((Instant::now(), 0)),
            requests: Semaphore::new(16),
        })
    }

    /// Construct a [`PublicGateway`] backed by a custom async upstream handler
    /// (useful for deterministic in-process loopback HTTP proxy tests).
    pub fn with_upstream_handler<F, Fut>(handler: F) -> Self
    where
        F: Fn(UpstreamRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<UpstreamResponse, String>> + Send + 'static,
    {
        let wrapped: UpstreamHandler = Arc::new(move |req| Box::pin(handler(req)));
        Self {
            upstream: Upstream::Custom(wrapped),
            registrations: Mutex::new((Instant::now(), 0)),
            requests: Semaphore::new(16),
        }
    }

    async fn forward_upstream(&self, req: UpstreamRequest) -> Result<UpstreamResponse, ()> {
        match &self.upstream {
            Upstream::Http { client, port } => {
                let Ok(method) = reqwest::Method::from_bytes(req.method.as_bytes()) else {
                    return Err(());
                };
                let mut call = client
                    .request(method, format!("http://127.0.0.1:{port}{}", req.path))
                    .header(REQUEST_ID_HEADER, &req.request_id);
                if let Some(auth) = req.authorization {
                    call = call.header("authorization", auth);
                }
                if req.method == "POST" {
                    call = call
                        .header("content-type", "application/json")
                        .body(req.body);
                }
                let Ok(mut upstream) = call.send().await else {
                    return Err(());
                };
                let status = upstream.status();
                if status.is_redirection() || status.is_server_error() {
                    return Err(());
                }
                let mut data = Vec::new();
                loop {
                    match upstream.chunk().await {
                        Ok(Some(chunk)) if data.len() + chunk.len() <= 4 * 1024 * 1024 => {
                            data.extend_from_slice(&chunk)
                        }
                        Ok(None) => break,
                        _ => return Err(()),
                    }
                }
                Ok(UpstreamResponse {
                    status: status.as_u16(),
                    body: data,
                })
            }
            Upstream::Custom(handler) => {
                let resp = handler(req).await.map_err(|_| ())?;
                if (300..400).contains(&resp.status)
                    || resp.status >= 500
                    || resp.body.len() > 4 * 1024 * 1024
                {
                    return Err(());
                }
                Ok(resp)
            }
        }
    }

    pub async fn handle(&self, req: Request<Incoming>) -> Reply {
        let request_id = resolve_request_id(req.headers());
        let uri = req.uri();
        let path = uri.path().to_owned();
        if uri.authority().is_some()
            || uri.scheme().is_some()
            || uri.query().is_some()
            || !is_allowed_public_path(req.method().as_str(), &path)
        {
            return error(404, &request_id);
        }
        let Ok(_permit) = self.requests.try_acquire() else {
            return error(503, &request_id);
        };
        let health = path == "/health";
        let target = if health { INFO } else { &path }.to_owned();
        let method = req.method().as_str().to_owned();
        let mut authorization = None;
        let mut body_bytes = Bytes::new();

        if method == "POST" {
            if path != "/public/register" {
                let Some(auth) = req.headers().get("authorization") else {
                    return error(401, &request_id);
                };
                if !auth.as_bytes().starts_with(b"Bearer ") || auth.len() > 256 {
                    return error(401, &request_id);
                }
                let Ok(auth_str) = auth.to_str() else {
                    return error(401, &request_id);
                };
                authorization = Some(auth_str.to_owned());
            }
            let limit = if path == "/public/submit" {
                2_000_000
            } else {
                16_384
            };
            let Ok(body) = Limited::new(req.into_body(), limit).collect().await else {
                return error(413, &request_id);
            };
            let data = body.to_bytes();
            if !matches!(
                serde_json::from_slice::<serde_json::Value>(&data),
                Ok(serde_json::Value::Object(_))
            ) {
                return error(400, &request_id);
            }
            if path == "/public/register" {
                let mut window = self
                    .registrations
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if window.0.elapsed() >= Duration::from_secs(60) {
                    *window = (Instant::now(), 0);
                }
                if window.1 >= 30 {
                    return error(429, &request_id);
                }
                window.1 += 1;
            }
            body_bytes = data;
        }

        let Ok(upstream) = self
            .forward_upstream(UpstreamRequest {
                method,
                path: target,
                request_id: request_id.clone(),
                authorization,
                body: body_bytes,
            })
            .await
        else {
            return error(502, &request_id);
        };

        let Ok(value) = serde_json::from_slice::<serde_json::Value>(&upstream.body) else {
            return error(502, &request_id);
        };
        if health {
            let is_success = (200..300).contains(&upstream.status);
            if !is_success || value["protocol"] != PROTOCOL_VERSION || value["ok"] != true {
                return error(503, &request_id);
            }
            return reply(200, &request_id, r#"{"ok":true,"scope":"public"}"#);
        }
        reply(upstream.status, &request_id, upstream.body)
    }
}

/// Serve a single HTTP/1.1 connection over any async stream through [`PublicGateway`].
pub async fn serve_http1_stream<IO>(io: IO, gateway: Arc<PublicGateway>) -> Result<(), hyper::Error>
where
    IO: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let service = service_fn(|req| {
        let gw = gateway.clone();
        async move { Ok::<_, Infallible>(gw.handle(req).await) }
    });
    http1::Builder::new()
        .half_close(true)
        .keep_alive(false)
        .max_buf_size(32768)
        .serve_connection(TokioIo::new(io), service)
        .await
}

// The upstream example asserts on unexpected input. A public receiver must
// reject malformed streams without panicking or involving the HTTP hub.
async fn ping(conn: Connection) {
    let Ok((mut tx, mut rx)) = conn.accept_bi().await else {
        return;
    };
    if matches!(rx.read_to_end(4).await, Ok(data) if data == b"PING")
        && tx.write_all(b"PONG").await.is_ok()
        && tx.finish().is_ok()
    {
        conn.closed().await;
    }
}

/// Handle an accepted Iroh connection on the public gateway, strictly enforcing
/// ALPN separation before serving pings or HTTP/1.1 streams.
pub async fn serve_public_connection(conn: Connection, gateway: Arc<PublicGateway>) {
    let alpn = conn.alpn();
    if !is_public_alpn(alpn) || is_private_control_alpn(alpn) {
        conn.close(1u8.into(), b"forbidden alpn");
        return;
    }
    if alpn == iroh_ping::ALPN {
        let _ = timeout(Duration::from_secs(5), ping(conn)).await;
        return;
    }
    let dumb = alpn == DUMBPIPE_ALPN;
    loop {
        let Ok(Ok((send, mut recv))) = timeout(Duration::from_secs(30), conn.accept_bi()).await
        else {
            break;
        };
        let result = timeout(Duration::from_secs(20), async {
            if dumb {
                let mut hello = [0; 5];
                if recv.read_exact(&mut hello).await.is_err() || &hello != b"hello" {
                    return false;
                }
            }
            serve_http1_stream(tokio::io::join(recv, send), gateway.clone())
                .await
                .is_ok()
        })
        .await;
        if !matches!(result, Ok(true)) {
            break;
        }
        if dumb {
            let _ = timeout(Duration::from_secs(5), conn.closed()).await;
            break;
        }
    }
}

/// Exponential backoff configuration for outbound sender/tunnel connections.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BackoffPolicy {
    pub initial_delay: Duration,
    pub max_delay: Duration,
    pub max_attempts: u32,
    pub factor: u32,
}

impl Default for BackoffPolicy {
    fn default() -> Self {
        Self {
            initial_delay: Duration::from_millis(250),
            max_delay: Duration::from_secs(8),
            max_attempts: 4,
            factor: 2,
        }
    }
}

impl BackoffPolicy {
    /// Compute the capped exponential delay after failed `attempt` (0-indexed).
    pub fn delay_for_attempt(&self, attempt: u32) -> Duration {
        let factor = self.factor.max(1);
        let mut delay = self.initial_delay;
        for _ in 0..attempt {
            delay = delay.saturating_mul(factor);
            if delay >= self.max_delay {
                return self.max_delay;
            }
        }
        delay.min(self.max_delay)
    }
}

/// Retry an async operation with capped exponential backoff.
pub async fn retry_with_backoff<T, E, F, Fut>(policy: BackoffPolicy, mut op: F) -> Result<T, E>
where
    F: FnMut(u32) -> Fut,
    Fut: std::future::Future<Output = Result<T, E>>,
{
    let attempts = policy.max_attempts.max(1);
    for attempt in 0..attempts {
        match op(attempt).await {
            Ok(value) => return Ok(value),
            Err(err) if attempt + 1 >= attempts => return Err(err),
            Err(_) => {
                tokio::time::sleep(policy.delay_for_attempt(attempt)).await;
            }
        }
    }
    // Unreachable because `attempts >= 1` always returns inside the loop.
    op(0).await
}

/// Dial a public contributor endpoint using exponential backoff, strictly refusing
/// any private control or non-public ALPN before opening the socket.
pub async fn connect_public_with_backoff(
    ep: &Endpoint,
    addr: iroh::EndpointAddr,
    alpn: &[u8],
    policy: BackoffPolicy,
) -> ResultBox<Connection> {
    validate_outbound_public_alpn(alpn)?;
    let conn = retry_with_backoff(policy, |_| {
        let target = addr.clone();
        async move { ep.connect(target, alpn).await }
    })
    .await?;
    Ok(conn)
}

/// Snapshot of an observed Iroh transport path used for deterministic
/// IPv4/IPv6, link-local `fe80::`, LAN mDNS preference, and relay classification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransportPathSample {
    pub remote_addr: TransportAddr,
    pub selected: bool,
    pub rtt: Option<Duration>,
}

/// Live transport diagnostics surfaced in `status` output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransportDiagnostics {
    pub path_kind: String,
    pub direct_udp: bool,
    pub relay: bool,
    pub rtt_ms: Option<u64>,
    pub ipv4: bool,
    pub ipv6: bool,
    pub ipv4_global: bool,
    pub ipv6_global: bool,
    pub ipv6_link_local: bool,
    pub lan_mdns_preferred: bool,
    pub nat_traversal_note: String,
    pub mdns_enabled: bool,
    pub selected_alpn: String,
    pub open_paths: usize,
}

fn is_cgnat_ipv4(v4: Ipv4Addr) -> bool {
    let [a, b, ..] = v4.octets();
    a == 100 && (b & 0b1100_0000) == 64
}

fn is_global_v4(v4: Ipv4Addr) -> bool {
    !v4.is_private()
        && !v4.is_loopback()
        && !v4.is_link_local()
        && !v4.is_unspecified()
        && !v4.is_broadcast()
        && !v4.is_multicast()
        && !is_cgnat_ipv4(v4)
}

fn is_v6_link_local(v6: Ipv6Addr) -> bool {
    (v6.segments()[0] & 0xffc0) == 0xfe80
}

fn is_v6_unique_local(v6: Ipv6Addr) -> bool {
    (v6.segments()[0] & 0xfe00) == 0xfc00
}

fn is_global_v6(v6: Ipv6Addr) -> bool {
    if v6.to_ipv4_mapped().is_some() {
        return false;
    }
    !v6.is_unspecified()
        && !v6.is_loopback()
        && !v6.is_multicast()
        && !is_v6_link_local(v6)
        && !is_v6_unique_local(v6)
}

fn build_nat_traversal_note(
    selected_addr: Option<&TransportAddr>,
    ipv4_global: bool,
    ipv6_global: bool,
    ipv6_link_local: bool,
    remote_lan_ip: bool,
    mdns_enabled: bool,
) -> String {
    match selected_addr {
        Some(TransportAddr::Ip(sock)) => match sock.ip() {
            IpAddr::V4(v4) => {
                if v4.is_loopback() {
                    "direct loopback IPv4 UDP path active (local host only)".to_owned()
                } else if v4.is_private() {
                    if mdns_enabled {
                        "direct RFC1918 LAN IPv4 UDP path active with mDNS discovery enabled"
                            .to_owned()
                    } else {
                        "direct RFC1918 LAN IPv4 UDP path active; enable LAFTO_MDNS=1 or LAFTO_LAN_ONLY=1 to prefer LAN mDNS discovery"
                            .to_owned()
                    }
                } else if v4.is_link_local() {
                    if mdns_enabled {
                        "direct link-local IPv4 (169.254/16) LAN UDP path active with mDNS discovery enabled"
                            .to_owned()
                    } else {
                        "direct link-local IPv4 (169.254/16) LAN UDP path active; enable LAFTO_MDNS=1 for LAN discovery"
                            .to_owned()
                    }
                } else if is_cgnat_ipv4(v4) {
                    "direct CGNAT/shared-space IPv4 (100.64/10) UDP path active".to_owned()
                } else if is_global_v4(v4) {
                    if ipv6_link_local && !ipv6_global {
                        "direct global IPv4 UDP path active (IPv6 is link-local fe80:: only and non-routable over WAN)"
                            .to_owned()
                    } else {
                        "direct global IPv4 UDP path active (NAT traversal succeeded or host is publicly reachable)"
                            .to_owned()
                    }
                } else {
                    "direct IPv4 UDP path active".to_owned()
                }
            }
            IpAddr::V6(v6) => {
                if v6.is_loopback() {
                    "direct loopback IPv6 UDP path active (local host only)".to_owned()
                } else if is_v6_link_local(v6) {
                    if mdns_enabled {
                        "direct link-local IPv6 (fe80::) LAN UDP path active with mDNS discovery enabled; fe80:: is non-routable across routers/NAT"
                            .to_owned()
                    } else {
                        "direct link-local IPv6 (fe80::) LAN UDP path active; fe80:: is non-routable across routers/NAT—enable LAFTO_MDNS=1 for LAN discovery"
                            .to_owned()
                    }
                } else if is_v6_unique_local(v6) {
                    if mdns_enabled {
                        "direct unique-local IPv6 (ULA fc00::/7) LAN UDP path active with mDNS discovery enabled"
                            .to_owned()
                    } else {
                        "direct unique-local IPv6 (ULA fc00::/7) LAN UDP path active; enable LAFTO_MDNS=1 to prefer LAN mDNS discovery"
                            .to_owned()
                    }
                } else if is_global_v6(v6) {
                    "direct global IPv6 UDP path active (end-to-end routable without IPv4 NAT)"
                        .to_owned()
                } else {
                    "direct IPv6 UDP path active".to_owned()
                }
            }
        },
        Some(TransportAddr::Relay(_)) => {
            if ipv6_link_local && !ipv6_global {
                if remote_lan_ip || mdns_enabled {
                    "relay path active; only link-local IPv6 (fe80::) detected without global IPv6—prefer direct LAN mDNS (LAFTO_MDNS=1) for same-LAN peers or check UDP NAT traversal"
                        .to_owned()
                } else {
                    "relay path active; only link-local IPv6 (fe80::) detected without global IPv6—fe80:: cannot traverse routers/NAT, so traffic fell back to relay (enable LAFTO_MDNS=1 if peer is on the same LAN)"
                        .to_owned()
                }
            } else if remote_lan_ip {
                "relay path active despite observed LAN address; enable LAFTO_MDNS=1 or check local firewall rules for direct LAN UDP"
                    .to_owned()
            } else if ipv4_global || ipv6_global {
                "relay path active; direct UDP hole-punching has not upgraded yet (check symmetric NAT or UDP firewall rules)"
                    .to_owned()
            } else {
                "relay path active; NAT traversal fell back to relay (enable LAFTO_MDNS=1 for same-LAN peers or check UDP egress)"
                    .to_owned()
            }
        }
        Some(TransportAddr::Custom(_)) => "custom transport path active".to_owned(),
        _ => "no active transport paths reported".to_owned(),
    }
}

impl TransportDiagnostics {
    /// Return `true` if `addr` is a link-local IPv6 unicast address (`fe80::/10`).
    pub fn is_ipv6_link_local_addr(addr: IpAddr) -> bool {
        matches!(addr, IpAddr::V6(v6) if is_v6_link_local(v6))
    }

    /// Return `true` if `addr` is an RFC 1918 private IPv4 address
    /// (`10.0.0.0/8`, `172.16.0.0/12`, or `192.168.0.0/16`).
    pub fn is_rfc1918_ipv4_addr(addr: IpAddr) -> bool {
        match addr {
            IpAddr::V4(v4) => v4.is_private(),
            IpAddr::V6(v6) => v6.to_ipv4_mapped().is_some_and(|v4| v4.is_private()),
        }
    }

    /// Return `true` if `addr` is a non-global LAN address (RFC 1918 IPv4,
    /// IPv4 link-local `169.254.0.0/16`, IPv6 link-local `fe80::/10`, or
    /// IPv6 unique-local `fc00::/7`).
    pub fn is_lan_addr(addr: IpAddr) -> bool {
        match addr {
            IpAddr::V4(v4) => v4.is_private() || v4.is_link_local(),
            IpAddr::V6(v6) => {
                if let Some(mapped) = v6.to_ipv4_mapped() {
                    mapped.is_private() || mapped.is_link_local()
                } else {
                    is_v6_link_local(v6) || is_v6_unique_local(v6)
                }
            }
        }
    }

    /// Return `true` if `addr` is a globally routable IPv4 unicast address.
    pub fn is_global_ipv4_addr(addr: IpAddr) -> bool {
        matches!(addr, IpAddr::V4(v4) if is_global_v4(v4))
    }

    /// Return `true` if `addr` is a globally routable IPv6 unicast address
    /// (excluding loopback, unspecified, multicast, link-local `fe80::/10`,
    /// unique-local `fc00::/7`, and IPv4-mapped addresses).
    pub fn is_global_ipv6_addr(addr: IpAddr) -> bool {
        matches!(addr, IpAddr::V6(v6) if is_global_v6(v6))
    }

    /// Classify transport diagnostics from bound local sockets and observed
    /// connection paths (IPv4, global IPv6, link-local IPv6 `fe80::`, RFC 1918
    /// LAN mDNS preference, and relay fallback).
    pub fn classify(
        bound_sockets: &[SocketAddr],
        paths: &[TransportPathSample],
        ping_rtt: Option<Duration>,
        mdns_enabled: bool,
        selected_alpn: impl Into<String>,
    ) -> Self {
        let mut ipv4 = false;
        let mut ipv6 = false;
        let mut ipv4_global = false;
        let mut ipv6_global = false;
        let mut ipv6_link_local = false;

        let mut observe_ip = |ip: IpAddr| {
            ipv4 |= ip.is_ipv4();
            ipv6 |= ip.is_ipv6();
            ipv4_global |= Self::is_global_ipv4_addr(ip);
            ipv6_global |= Self::is_global_ipv6_addr(ip);
            ipv6_link_local |= Self::is_ipv6_link_local_addr(ip);
        };

        for sock in bound_sockets {
            observe_ip(sock.ip());
        }

        let open_paths = paths.len();
        let mut direct_udp = false;
        let mut relay = false;
        let mut remote_lan_ip = false;
        let mut selected_addr: Option<&TransportAddr> = None;
        let mut selected_rtt: Option<Duration> = None;

        for path in paths {
            match &path.remote_addr {
                TransportAddr::Ip(sock) => {
                    direct_udp = true;
                    observe_ip(sock.ip());
                    remote_lan_ip |= Self::is_lan_addr(sock.ip());
                }
                TransportAddr::Relay(_) => {
                    relay = true;
                }
                _ => {}
            }
            if path.selected || selected_addr.is_none() {
                selected_addr = Some(&path.remote_addr);
                selected_rtt = path.rtt;
            }
        }

        let path_kind = match selected_addr {
            Some(TransportAddr::Ip(_)) => "direct_udp",
            Some(TransportAddr::Relay(_)) => "relay",
            Some(TransportAddr::Custom(_)) => "custom",
            _ => "unknown",
        };

        let selected_is_global_ip = matches!(
            selected_addr,
            Some(TransportAddr::Ip(sock))
                if Self::is_global_ipv4_addr(sock.ip()) || Self::is_global_ipv6_addr(sock.ip())
        );
        let selected_is_lan_ip = matches!(
            selected_addr,
            Some(TransportAddr::Ip(sock)) if Self::is_lan_addr(sock.ip())
        );
        let lan_mdns_preferred = !selected_is_global_ip && (selected_is_lan_ip || remote_lan_ip);

        let nat_traversal_note = build_nat_traversal_note(
            selected_addr,
            ipv4_global,
            ipv6_global,
            ipv6_link_local,
            remote_lan_ip,
            mdns_enabled,
        );

        let rtt_ms = selected_rtt
            .or(ping_rtt)
            .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));

        Self {
            path_kind: path_kind.to_owned(),
            direct_udp,
            relay,
            rtt_ms,
            ipv4,
            ipv6,
            ipv4_global,
            ipv6_global,
            ipv6_link_local,
            lan_mdns_preferred,
            nat_traversal_note,
            mdns_enabled,
            selected_alpn: selected_alpn.into(),
            open_paths,
        }
    }

    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "path_kind": self.path_kind,
            "direct_udp": self.direct_udp,
            "relay": self.relay,
            "rtt_ms": self.rtt_ms,
            "ipv4": self.ipv4,
            "ipv6": self.ipv6,
            "ipv4_global": self.ipv4_global,
            "ipv6_global": self.ipv6_global,
            "ipv6_link_local": self.ipv6_link_local,
            "lan_mdns_preferred": self.lan_mdns_preferred,
            "nat_traversal_note": self.nat_traversal_note,
            "mdns_enabled": self.mdns_enabled,
            "selected_alpn": self.selected_alpn,
            "open_paths": self.open_paths,
        })
    }
}

/// Collect transport path diagnostics (direct UDP vs relay, RTT ms, IPv4/IPv6,
/// link-local IPv6 `fe80::`, LAN mDNS preference, NAT traversal note, selected ALPN)
/// for an active Iroh connection.
pub fn collect_transport_diagnostics(
    ep: &Endpoint,
    conn: &Connection,
    ping_rtt: Option<Duration>,
    mdns_enabled: bool,
) -> TransportDiagnostics {
    let bound_sockets = ep.bound_sockets();
    let samples: Vec<TransportPathSample> = conn
        .paths()
        .into_iter()
        .map(|path| TransportPathSample {
            remote_addr: path.remote_addr().clone(),
            selected: path.is_selected(),
            rtt: Some(path.rtt()),
        })
        .collect();

    TransportDiagnostics::classify(
        &bound_sockets,
        &samples,
        ping_rtt,
        mdns_enabled,
        String::from_utf8_lossy(conn.alpn()),
    )
}

/// Inspect `LAFTO_MDNS` / `LAFTO_LAN_ONLY` to determine whether mDNS discovery is enabled.
pub fn mdns_enabled_from_env() -> bool {
    std::env::var("LAFTO_LAN_ONLY").as_deref() == Ok("1")
        || std::env::var("LAFTO_MDNS").as_deref() == Ok("1")
}

fn identity(dir: &Path) -> io::Result<SecretKey> {
    let file = dir.join("public-gateway.key");
    match fs::read_to_string(&file) {
        Ok(s) => s
            .trim()
            .parse()
            .map_err(|_| io::Error::other("invalid gateway key")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let key = SecretKey::generate();
            let mut options = fs::OpenOptions::new();
            options.create_new(true).write(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut f = options.open(file)?;
            writeln!(f, "{}", data_encoding::HEXLOWER.encode(&key.to_bytes()))?;
            f.sync_all()?;
            Ok(key)
        }
        Err(e) => Err(e),
    }
}

/// Choose local discovery explicitly, since it advertises the endpoint on the LAN.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IpNetwork {
    Internet,
    InternetAndLan,
    LocalDiscovery,
}

impl IpNetwork {
    /// Return whether mDNS LAN discovery is active for this network profile.
    pub fn mdns_enabled(self) -> bool {
        self != Self::Internet
    }

    pub async fn bind(self, key: SecretKey, alpns: Vec<Vec<u8>>) -> ResultBox<Endpoint> {
        use iroh::endpoint::{presets, NetReportConfig, PortmapperConfig};
        let mut builder = Endpoint::builder(presets::N0).secret_key(key).alpns(alpns);
        if self == Self::LocalDiscovery {
            builder = builder
                .clear_relay_transports()
                .clear_address_lookup()
                .portmapper_config(PortmapperConfig::Disabled)
                .net_report_config(NetReportConfig::minimal());
        }
        if self.mdns_enabled() {
            builder =
                builder.address_lookup(iroh_mdns_address_lookup::MdnsAddressLookup::builder());
        }
        Ok(builder.bind().await?)
    }

    /// For clients embedding the Rust library, including Android and iOS.
    /// This makes a read-only request without files, a loopback listener or registration.
    pub async fn probe(self, ticket: &str) -> ResultBox<serde_json::Value> {
        let addr = parse_invite(ticket, self == Self::LocalDiscovery)?;
        let ep = self.bind(SecretKey::generate(), vec![]).await?;
        probe_once(ep, addr, self.mdns_enabled()).await
    }
}

fn parse_invite(raw: &str, isolated: bool) -> ResultBox<iroh::EndpointAddr> {
    if raw.len() > 16384 {
        return Err("oversize endpoint ticket".into());
    }
    let ticket: EndpointTicket = raw.trim().parse().map_err(|_| "invalid endpoint ticket")?;
    Ok(advertised(ticket.into(), isolated))
}

async fn probe_once(
    ep: Endpoint,
    addr: iroh::EndpointAddr,
    mdns_enabled: bool,
) -> ResultBox<serde_json::Value> {
    let result = timeout(
        Duration::from_secs(90),
        check_with_options(&ep, addr, mdns_enabled, BackoffPolicy::default()),
    )
    .await;
    ep.close().await;
    result?
}

async fn status_once(
    ep: Endpoint,
    addr: iroh::EndpointAddr,
    mdns_enabled: bool,
) -> ResultBox<serde_json::Value> {
    let result = timeout(
        Duration::from_secs(90),
        status_with_options(&ep, addr, mdns_enabled, BackoffPolicy::default()),
    )
    .await;
    ep.close().await;
    result?
}

fn extract_response_header(headers: &str, target_name: &str) -> Option<String> {
    for line in headers.lines().skip(1) {
        if let Some((name, value)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case(target_name) {
                return Some(value.trim().to_owned());
            }
        }
    }
    None
}

async fn connect_public_with_fallback(
    ep: &Endpoint,
    addr: iroh::EndpointAddr,
    policy: BackoffPolicy,
) -> ResultBox<Connection> {
    match connect_public_with_backoff(ep, addr.clone(), PUBLIC_ALPN, policy).await {
        Ok(conn) => Ok(conn),
        Err(primary_err) => {
            let legacy_policy = BackoffPolicy {
                max_attempts: 1,
                ..policy
            };
            connect_public_with_backoff(ep, addr, LEGACY_NATIVE_ALPN, legacy_policy)
                .await
                .map_err(|_| primary_err)
        }
    }
}

/// Quickstart ping confirms transport; then check `/public/info` over `lafto/public/v1`
/// (with legacy `/lafto/hub/1` fallback) and capture live transport diagnostics.
pub async fn check(ep: &Endpoint, addr: iroh::EndpointAddr) -> ResultBox<serde_json::Value> {
    check_with_options(ep, addr, mdns_enabled_from_env(), BackoffPolicy::default()).await
}

/// Configurable variant of [`check`] accepting explicit mDNS and backoff settings.
pub async fn check_with_options(
    ep: &Endpoint,
    addr: iroh::EndpointAddr,
    mdns_enabled: bool,
    policy: BackoffPolicy,
) -> ResultBox<serde_json::Value> {
    let rtt = iroh_ping::Ping::new()
        .ping(ep, addr.clone())
        .await
        .map_err(|e| io::Error::other(format!("Iroh ping failed: {e}")))?;
    eprintln!("Iroh ping took {rtt:?}");
    let conn = connect_public_with_fallback(ep, addr, policy).await?;
    let diagnostics = collect_transport_diagnostics(ep, &conn, Some(rtt), mdns_enabled);
    let request_id = generate_request_id();
    let (mut send, mut recv) = conn.open_bi().await?;
    let request = format!(
        "GET /public/info HTTP/1.1\r\nHost: public\r\nX-Request-Id: {request_id}\r\nConnection: close\r\n\r\n"
    );
    send.write_all(request.as_bytes()).await?;
    send.finish()?;
    let msg = recv.read_to_end(5_000_000).await?;
    conn.close(0u8.into(), b"done");
    // Our gateway always replies with one fixed-size JSON body and closes.
    let (headers, body) = std::str::from_utf8(&msg)?
        .split_once("\r\n\r\n")
        .ok_or("missing HTTP response")?;
    if headers.split_whitespace().nth(1) != Some("200") {
        return Err("Iroh connected but the public hub is unavailable".into());
    }
    let echoed_request_id =
        extract_response_header(headers, REQUEST_ID_HEADER).unwrap_or(request_id);
    let info: serde_json::Value = serde_json::from_str(body)?;
    if info["ok"] != true || info["protocol"] != PROTOCOL_VERSION {
        return Err("unexpected public hub protocol".into());
    }
    Ok(serde_json::json!({
        "protocol": info["protocol"],
        "public_queue_depth": info["public_queue_depth"],
        "current_fee_bps": info["economics"]["current_fee_bps"],
        "request_id": echoed_request_id,
        "transport": diagnostics.to_json(),
    }))
}

/// Produce a structured `status` JSON report combining hub probe info and
/// live transport diagnostics (direct UDP vs relay, RTT ms, IPv4/IPv6, mDNS).
pub async fn status_with_options(
    ep: &Endpoint,
    addr: iroh::EndpointAddr,
    mdns_enabled: bool,
    policy: BackoffPolicy,
) -> ResultBox<serde_json::Value> {
    let probe = check_with_options(ep, addr, mdns_enabled, policy).await?;
    Ok(serde_json::json!({
        "ok": true,
        "request_id": probe["request_id"],
        "hub": {
            "protocol": probe["protocol"],
            "public_queue_depth": probe["public_queue_depth"],
            "current_fee_bps": probe["current_fee_bps"],
        },
        "transport": probe["transport"],
    }))
}

fn advertised(mut addr: iroh::EndpointAddr, isolated: bool) -> iroh::EndpointAddr {
    addr.addrs.retain(|a| {
        if isolated {
            matches!(a, TransportAddr::Custom(_))
        } else {
            matches!(a, TransportAddr::Relay(_))
        }
    });
    addr
}

fn parse_doctor_args(args: impl Iterator<Item = String>) -> ResultBox<DoctorOptions> {
    let mut options = DoctorOptions::default();
    let mut iter = args.peekable();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--key" => {
                let path = iter.next().ok_or("expected path after --key")?;
                options.key_path = Some(PathBuf::from(path));
            }
            "--port" => {
                let port_str = iter.next().ok_or("expected port number after --port")?;
                options.port = port_str.parse::<u16>()?;
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown doctor flag: {other}").into());
            }
            positional => {
                if options.ticket_or_state_path.is_some() {
                    return Err(format!("unexpected extra doctor argument: {positional}").into());
                }
                options.ticket_or_state_path = Some(PathBuf::from(positional));
            }
        }
    }
    Ok(options)
}

pub async fn run<F, Fut>(bind: F, isolated: bool) -> ResultBox<()>
where
    F: FnOnce(SecretKey, Vec<Vec<u8>>) -> Fut,
    Fut: std::future::Future<Output = ResultBox<Endpoint>>,
{
    let mut args = std::env::args().skip(1);
    let first = args.next().ok_or(
        "expected sender TICKET_FILE, status TICKET_FILE, doctor [TICKET_PATH], or receiver STATE_DIRECTORY [HUB_PORT]",
    )?;
    if first == "doctor" {
        let options = parse_doctor_args(args)?;
        let report = run_doctor(&options);
        println!("{}", serde_json::to_string_pretty(&report.to_json())?);
        if !report.ok {
            return Err("doctor checks failed".into());
        }
        return Ok(());
    }
    let mdns_enabled = isolated || mdns_enabled_from_env();
    if first == "sender" {
        let path = args.next().ok_or("expected ticket file path")?;
        let addr = parse_invite(&fs::read_to_string(path)?, isolated)?;
        let ep = bind(SecretKey::generate(), vec![]).await?;
        println!("{}", probe_once(ep, addr, mdns_enabled).await?);
        return Ok(());
    }
    if first == "status" {
        let path = args.next().ok_or("expected ticket file path")?;
        let addr = parse_invite(&fs::read_to_string(path)?, isolated)?;
        let ep = bind(SecretKey::generate(), vec![]).await?;
        let status = status_once(ep, addr, mdns_enabled).await?;
        println!("{}", serde_json::to_string_pretty(&status)?);
        return Ok(());
    }
    let dir = PathBuf::from(if first == "receiver" {
        args.next().ok_or("expected state directory")?
    } else {
        first
    });
    let port = args
        .next()
        .unwrap_or_else(|| "7420".to_owned())
        .parse::<u16>()?;
    fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if fs::metadata(&dir)?.mode() & 0o077 != 0 {
            return Err("use a dedicated mode 0700 directory".into());
        }
    }
    let lock = fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("gateway.lock"))?;
    lock.try_lock()?;
    let gateway = Arc::new(PublicGateway::new(port)?);
    let key = identity(&dir)?;
    let endpoint = bind(key.clone(), public_gateway_alpns()).await?;
    if !isolated {
        timeout(Duration::from_secs(30), endpoint.online())
            .await
            .map_err(|_| "public relay unavailable")?;
    }
    let public = advertised(endpoint.addr(), isolated);
    if !isolated && public.relay_urls().next().is_none() {
        return Err("no public relay address available".into());
    }
    let ticket = EndpointTicket::new(public);
    let ticket_str = ticket.to_string();
    let issued_at_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let manifest = GatewayManifest::build_signed(
        &key,
        &ticket_str,
        DEFAULT_MIN_CLIENT_VERSION,
        issued_at_unix,
    )?;
    let manifest_json = format!("{}\n", manifest.to_json_string()?);

    for (name, contents) in [
        ("public.ticket", format!("{ticket_str}\n")),
        (
            "join.txt",
            format!("leftafewthingsout://connect?ticket={ticket_str}&label=Public%20Contributors\n"),
        ),
        ("manifest.json", manifest_json),
    ] {
        fs::write(dir.join("invite.tmp"), contents)?;
        fs::rename(dir.join("invite.tmp"), dir.join(name))?;
    }
    eprintln!("Public contributor gateway ready.");
    let capacity = Arc::new(Semaphore::new(64));
    loop {
        let incoming = tokio::select! {
            r = endpoint.accept() => r,
            _ = tokio::signal::ctrl_c() => break,
        };
        let Some(incoming) = incoming else { break };
        let Ok(permit) = capacity.clone().try_acquire_owned() else {
            incoming.refuse();
            continue;
        };
        let Ok(accepting) = incoming.accept() else {
            continue;
        };
        let gateway = gateway.clone();
        tokio::spawn(async move {
            let _permit = permit;
            if let Ok(Ok(conn)) = timeout(Duration::from_secs(10), accepting).await {
                serve_public_connection(conn, gateway).await
            }
        });
    }
    endpoint.close().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;

    #[test]
    fn public_invites_never_publish_lan_addresses_or_mix_networks() {
        let addr = iroh::EndpointAddr::new(SecretKey::generate().public())
            .with_ip_addr("192.168.1.42:3210".parse().expect("valid ipv4"))
            .with_ip_addr("[2001:db8::1]:3210".parse().expect("valid ipv6"))
            .with_relay_url("https://relay.example.org".parse().expect("valid url"));
        let public = advertised(addr.clone(), false);
        assert_eq!(public.id, addr.id);
        assert_eq!(public.addrs.len(), 1);
        assert_eq!(public.relay_urls().count(), 1);
        assert!(advertised(addr, true).addrs.is_empty());
    }

    #[test]
    fn contributor_only() {
        for path in [
            "/public/queue/sync",
            "/public/settle",
            "/public/submissions",
            "/heartbeat",
            "/work/lease",
            "/hit",
            "/hits",
            "/public/node/pub_123456789abc/../settle",
            "/public/%73ettle",
            "/control",
            "/",
        ] {
            for method in ["GET", "POST", "CONNECT"] {
                assert!(!is_allowed_public_path(method, path));
            }
        }
        assert!(is_allowed_public_path(
            "GET",
            "/public/node/pub_0123456789ab"
        ));
        for path in ["/public/register", "/public/lease", "/public/submit"] {
            assert!(is_allowed_public_path("POST", path));
            assert!(!is_allowed_public_path("GET", path));
        }
    }

    #[test]
    fn alpn_separation_rejects_private_control_alpns() {
        assert!(is_public_alpn(PUBLIC_ALPN));
        assert!(is_public_alpn(LEGACY_NATIVE_ALPN));
        assert!(is_public_alpn(DUMBPIPE_ALPN));
        assert!(is_public_alpn(iroh_ping::ALPN));
        assert!(validate_outbound_public_alpn(PUBLIC_ALPN).is_ok());

        for private_alpn in PRIVATE_CONTROL_ALPNS {
            assert!(is_private_control_alpn(private_alpn));
            assert!(!is_public_alpn(private_alpn));
            assert!(validate_outbound_public_alpn(private_alpn).is_err());
        }
        assert!(is_private_control_alpn(b"lafto/CONTROL/v2"));
        assert!(validate_outbound_public_alpn(b"lafto/admin/v9").is_err());
        assert!(validate_outbound_public_alpn(b"unknown/proto/1").is_err());

        let gateway_alpns = public_gateway_alpns();
        assert_eq!(gateway_alpns[0], PUBLIC_ALPN);
        assert!(gateway_alpns.iter().all(|a| is_public_alpn(a)));
        assert!(gateway_alpns.iter().all(|a| !is_private_control_alpn(a)));
    }

    #[test]
    fn request_id_preserves_valid_and_replaces_missing_or_unsafe() {
        let mut valid_headers = HeaderMap::new();
        valid_headers.insert(
            HeaderName::from_static(REQUEST_ID_HEADER),
            HeaderValue::from_static("trace-abc_123.45:6"),
        );
        assert_eq!(resolve_request_id(&valid_headers), "trace-abc_123.45:6");

        let empty = HeaderMap::new();
        let generated = resolve_request_id(&empty);
        assert!(generated.starts_with("req-"));

        let mut bad_headers = HeaderMap::new();
        bad_headers.insert(
            HeaderName::from_static(REQUEST_ID_HEADER),
            HeaderValue::from_static("bad id with spaces"),
        );
        let replaced = resolve_request_id(&bad_headers);
        assert!(replaced.starts_with("req-"));
        assert_ne!(replaced, "bad id with spaces");
    }

    #[test]
    fn backoff_policy_doubles_and_caps_without_overflow() {
        let policy = BackoffPolicy {
            initial_delay: Duration::from_millis(100),
            max_delay: Duration::from_millis(500),
            max_attempts: 5,
            factor: 2,
        };
        assert_eq!(policy.delay_for_attempt(0), Duration::from_millis(100));
        assert_eq!(policy.delay_for_attempt(1), Duration::from_millis(200));
        assert_eq!(policy.delay_for_attempt(2), Duration::from_millis(400));
        assert_eq!(policy.delay_for_attempt(3), Duration::from_millis(500));
        assert_eq!(policy.delay_for_attempt(20), Duration::from_millis(500));
    }

    #[tokio::test]
    async fn retry_with_backoff_succeeds_after_transient_failures() {
        let policy = BackoffPolicy {
            initial_delay: Duration::from_millis(1),
            max_delay: Duration::from_millis(4),
            max_attempts: 4,
            factor: 2,
        };
        let counter = AtomicU32::new(0);
        let result: Result<&str, &str> = retry_with_backoff(policy, |_| {
            let n = counter.fetch_add(1, Ordering::SeqCst);
            async move {
                if n < 2 {
                    Err("transient")
                } else {
                    Ok("connected")
                }
            }
        })
        .await;
        assert_eq!(result, Ok("connected"));
        assert_eq!(counter.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn retry_with_backoff_returns_last_error_when_exhausted() {
        let policy = BackoffPolicy {
            initial_delay: Duration::from_millis(1),
            max_delay: Duration::from_millis(2),
            max_attempts: 3,
            factor: 2,
        };
        let counter = AtomicU32::new(0);
        let result: Result<(), u32> = retry_with_backoff(policy, |attempt| {
            counter.fetch_add(1, Ordering::SeqCst);
            async move { Err(attempt) }
        })
        .await;
        assert_eq!(result, Err(2));
        assert_eq!(counter.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn ip_classification_helpers_distinguish_global_lan_and_link_local() {
        let global_v4: IpAddr = "203.0.113.10".parse().expect("valid ipv4");
        let rfc1918_10: IpAddr = "10.0.0.5".parse().expect("valid ipv4");
        let rfc1918_172: IpAddr = "172.16.4.2".parse().expect("valid ipv4");
        let rfc1918_192: IpAddr = "192.168.1.42".parse().expect("valid ipv4");
        let cgnat_v4: IpAddr = "100.64.0.1".parse().expect("valid ipv4");
        let link_local_v4: IpAddr = "169.254.1.2".parse().expect("valid ipv4");
        let loopback_v4: IpAddr = "127.0.0.1".parse().expect("valid ipv4");

        let global_v6: IpAddr = "2606:4700::1111".parse().expect("valid ipv6");
        let doc_v6: IpAddr = "2001:db8::1".parse().expect("valid ipv6");
        let link_local_v6: IpAddr = "fe80::1a2b:3c4d".parse().expect("valid ipv6");
        let link_local_v6_hi: IpAddr = "febf::1".parse().expect("valid ipv6");
        let ula_v6: IpAddr = "fd12:3456:789a::1".parse().expect("valid ipv6");
        let loopback_v6: IpAddr = "::1".parse().expect("valid ipv6");

        assert!(TransportDiagnostics::is_global_ipv4_addr(global_v4));
        assert!(!TransportDiagnostics::is_lan_addr(global_v4));
        assert!(!TransportDiagnostics::is_rfc1918_ipv4_addr(global_v4));

        for lan_v4 in [rfc1918_10, rfc1918_172, rfc1918_192] {
            assert!(TransportDiagnostics::is_rfc1918_ipv4_addr(lan_v4));
            assert!(TransportDiagnostics::is_lan_addr(lan_v4));
            assert!(!TransportDiagnostics::is_global_ipv4_addr(lan_v4));
        }
        assert!(TransportDiagnostics::is_lan_addr(link_local_v4));
        assert!(!TransportDiagnostics::is_global_ipv4_addr(cgnat_v4));
        assert!(!TransportDiagnostics::is_global_ipv4_addr(loopback_v4));
        assert!(!TransportDiagnostics::is_lan_addr(loopback_v4));

        for gv6 in [global_v6, doc_v6] {
            assert!(TransportDiagnostics::is_global_ipv6_addr(gv6));
            assert!(!TransportDiagnostics::is_ipv6_link_local_addr(gv6));
            assert!(!TransportDiagnostics::is_lan_addr(gv6));
        }
        for llv6 in [link_local_v6, link_local_v6_hi] {
            assert!(TransportDiagnostics::is_ipv6_link_local_addr(llv6));
            assert!(TransportDiagnostics::is_lan_addr(llv6));
            assert!(!TransportDiagnostics::is_global_ipv6_addr(llv6));
        }
        assert!(TransportDiagnostics::is_lan_addr(ula_v6));
        assert!(!TransportDiagnostics::is_global_ipv6_addr(ula_v6));
        assert!(!TransportDiagnostics::is_ipv6_link_local_addr(ula_v6));
        assert!(!TransportDiagnostics::is_global_ipv6_addr(loopback_v6));
    }

    #[test]
    fn transport_diagnostics_classifies_direct_global_ipv4() {
        let bound = ["0.0.0.0:50000".parse().expect("valid sock")];
        let paths = [TransportPathSample {
            remote_addr: TransportAddr::Ip("203.0.113.25:4433".parse().expect("valid sock")),
            selected: true,
            rtt: Some(Duration::from_millis(18)),
        }];

        let diag = TransportDiagnostics::classify(&bound, &paths, None, false, PUBLIC_ALPN_STR);
        assert_eq!(diag.path_kind, "direct_udp");
        assert!(diag.direct_udp);
        assert!(!diag.relay);
        assert_eq!(diag.rtt_ms, Some(18));
        assert!(diag.ipv4);
        assert!(diag.ipv4_global);
        assert!(!diag.ipv6);
        assert!(!diag.ipv6_global);
        assert!(!diag.ipv6_link_local);
        assert!(!diag.lan_mdns_preferred);
        assert!(diag.nat_traversal_note.contains("global IPv4"));

        let json = diag.to_json();
        assert_eq!(json["ipv4_global"], true);
        assert_eq!(json["ipv6_link_local"], false);
        assert_eq!(json["lan_mdns_preferred"], false);
        assert_eq!(json["nat_traversal_note"], diag.nat_traversal_note);
    }

    #[test]
    fn transport_diagnostics_classifies_direct_global_ipv6() {
        let bound = ["[::]:50000".parse().expect("valid sock")];
        let paths = [TransportPathSample {
            remote_addr: TransportAddr::Ip("[2001:db8::42]:4433".parse().expect("valid sock")),
            selected: true,
            rtt: Some(Duration::from_millis(12)),
        }];

        let diag = TransportDiagnostics::classify(&bound, &paths, None, false, PUBLIC_ALPN_STR);
        assert_eq!(diag.path_kind, "direct_udp");
        assert!(diag.direct_udp);
        assert!(!diag.relay);
        assert!(!diag.ipv4);
        assert!(!diag.ipv4_global);
        assert!(diag.ipv6);
        assert!(diag.ipv6_global);
        assert!(!diag.ipv6_link_local);
        assert!(!diag.lan_mdns_preferred);
        assert!(diag.nat_traversal_note.contains("global IPv6"));
    }

    #[test]
    fn transport_diagnostics_classifies_link_local_ipv6_direct_and_relay_cases() {
        // Direct LAN path over link-local IPv6 (`fe80::`)
        let bound_lan = ["[fe80::1]:50000".parse().expect("valid sock")];
        let direct_ll_paths = [TransportPathSample {
            remote_addr: TransportAddr::Ip("[fe80::2]:4433".parse().expect("valid sock")),
            selected: true,
            rtt: Some(Duration::from_millis(2)),
        }];
        let direct_ll =
            TransportDiagnostics::classify(&bound_lan, &direct_ll_paths, None, false, PUBLIC_ALPN_STR);
        assert_eq!(direct_ll.path_kind, "direct_udp");
        assert!(direct_ll.direct_udp);
        assert!(!direct_ll.relay);
        assert!(direct_ll.ipv6);
        assert!(!direct_ll.ipv6_global);
        assert!(direct_ll.ipv6_link_local);
        assert!(direct_ll.lan_mdns_preferred);
        assert!(direct_ll.nat_traversal_note.contains("fe80::"));
        assert!(direct_ll.nat_traversal_note.contains("LAFTO_MDNS=1"));

        // Jacob's case: only link-local IPv6 (`fe80::`) bound (no global IPv6), so WAN traffic
        // falls back to relay rather than global IPv6 direct UDP.
        let relay_url: iroh::RelayUrl = "https://relay.example.org"
            .parse()
            .expect("valid relay url");
        let relay_paths = [TransportPathSample {
            remote_addr: TransportAddr::Relay(relay_url),
            selected: true,
            rtt: Some(Duration::from_millis(64)),
        }];
        let relay_ll =
            TransportDiagnostics::classify(&bound_lan, &relay_paths, None, false, PUBLIC_ALPN_STR);
        assert_eq!(relay_ll.path_kind, "relay");
        assert!(!relay_ll.direct_udp);
        assert!(relay_ll.relay);
        assert!(relay_ll.ipv6);
        assert!(!relay_ll.ipv6_global);
        assert!(relay_ll.ipv6_link_local);
        assert!(!relay_ll.lan_mdns_preferred);
        assert!(relay_ll.nat_traversal_note.contains("fe80::"));
        assert!(relay_ll.nat_traversal_note.contains("relay"));
    }

    #[test]
    fn transport_diagnostics_prefers_lan_mdns_for_rfc1918_paths() {
        let bound = ["192.168.1.10:50000".parse().expect("valid sock")];
        let paths = [TransportPathSample {
            remote_addr: TransportAddr::Ip("192.168.1.42:4433".parse().expect("valid sock")),
            selected: true,
            rtt: Some(Duration::from_millis(1)),
        }];

        let without_mdns =
            TransportDiagnostics::classify(&bound, &paths, None, false, PUBLIC_ALPN_STR);
        assert_eq!(without_mdns.path_kind, "direct_udp");
        assert!(without_mdns.ipv4);
        assert!(!without_mdns.ipv4_global);
        assert!(without_mdns.lan_mdns_preferred);
        assert!(!without_mdns.mdns_enabled);
        assert!(without_mdns.nat_traversal_note.contains("RFC1918"));
        assert!(without_mdns.nat_traversal_note.contains("LAFTO_MDNS=1"));

        let with_mdns =
            TransportDiagnostics::classify(&bound, &paths, None, true, PUBLIC_ALPN_STR);
        assert!(with_mdns.lan_mdns_preferred);
        assert!(with_mdns.mdns_enabled);
        assert!(with_mdns.nat_traversal_note.contains("mDNS discovery enabled"));
    }

    #[test]
    fn transport_diagnostics_classifies_relay_fallback() {
        let bound = ["0.0.0.0:50000".parse().expect("valid sock")];
        let relay_url: iroh::RelayUrl = "https://relay.example.org"
            .parse()
            .expect("valid relay url");
        let paths = [TransportPathSample {
            remote_addr: TransportAddr::Relay(relay_url.clone()),
            selected: true,
            rtt: None,
        }];

        let diag = TransportDiagnostics::classify(
            &bound,
            &paths,
            Some(Duration::from_millis(85)),
            false,
            PUBLIC_ALPN_STR,
        );
        assert_eq!(diag.path_kind, "relay");
        assert!(!diag.direct_udp);
        assert!(diag.relay);
        assert_eq!(diag.rtt_ms, Some(85));
        assert!(diag.ipv4);
        assert!(!diag.ipv4_global);
        assert!(!diag.ipv6);
        assert!(!diag.ipv6_link_local);
        assert!(!diag.lan_mdns_preferred);
        assert!(diag.nat_traversal_note.contains("relay"));

        // Relay selected even though a LAN RFC1918 candidate path was also observed.
        let mixed_paths = [
            TransportPathSample {
                remote_addr: TransportAddr::Ip("10.0.0.8:4433".parse().expect("valid sock")),
                selected: false,
                rtt: Some(Duration::from_millis(3)),
            },
            TransportPathSample {
                remote_addr: TransportAddr::Relay(relay_url),
                selected: true,
                rtt: Some(Duration::from_millis(45)),
            },
        ];
        let mixed =
            TransportDiagnostics::classify(&bound, &mixed_paths, None, false, PUBLIC_ALPN_STR);
        assert_eq!(mixed.path_kind, "relay");
        assert!(mixed.direct_udp);
        assert!(mixed.relay);
        assert!(mixed.lan_mdns_preferred);
        assert_eq!(mixed.open_paths, 2);
        assert!(mixed.nat_traversal_note.contains("LAN"));
    }
}
