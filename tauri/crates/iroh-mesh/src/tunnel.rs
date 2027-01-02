//! TCP tunnels over Iroh — in-process replacements for `dumbpipe connect-tcp` / `listen-tcp`.
//!
//! ```text
//!   Tauri app / public_node_client ──TCP──▶ 127.0.0.1:17420 ──┐
//!                                                              │ TcpTunnel (connect side)
//!   hub process ◀──TCP── 127.0.0.1:7420 ◀──┐                  │
//!                                          │ serve_gateway    │
//!                                      (listen side) ◀════════╡  Iroh QUIC (relay or direct)
//! ```
//!
//! Both directions bind to loopback only. Nothing here ever listens on a public interface:
//! the whole point of the mesh is that the hub stays behind NAT/firewall and is reached
//! solely through its Iroh endpoint ticket.

use std::net::{SocketAddr, ToSocketAddrs};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc, RwLock,
};
use std::time::Duration;

use iroh::endpoint::{Connection, Endpoint, RecvStream, SendStream};
use iroh_tickets::endpoint::EndpointTicket;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use crate::http::{
    rewrite_proxied_http_request_head, WireMode, MAX_HEADER_BYTES, MAX_REQUEST_BYTES,
    STREAM_IO_TIMEOUT,
};
use crate::node::{diagnostics_from_connection, TransportDiagnostics};
use crate::{Result, DUMBPIPE_ALPN, DUMBPIPE_HANDSHAKE};

/// Loopback address the Tauri app exposes the hub on when tunneling (`7420` is the hub's own
/// port; `17420` avoids colliding with a hub running on the same machine).
pub const DEFAULT_TUNNEL_BIND: &str = "127.0.0.1:17420";
/// Default hub HTTP address on the coordinator host.
pub const DEFAULT_HUB_TARGET: &str = "127.0.0.1:7420";
/// Hard cap on a single tunnelled TCP connection (the hub's ledger dump is < 8 MiB).
pub const TUNNEL_IO_TIMEOUT: Duration = Duration::from_secs(120);
/// Default initial reconnect backoff delay.
pub const DEFAULT_BACKOFF_INITIAL: Duration = Duration::from_millis(200);
/// Default maximum reconnect backoff delay.
pub const DEFAULT_BACKOFF_MAX: Duration = Duration::from_secs(30);
/// Default maximum connection retry attempts per session before failing.
pub const DEFAULT_BACKOFF_MAX_ATTEMPTS: u32 = 5;
/// Default jitter range in basis points (2500 = ±25%).
pub const DEFAULT_BACKOFF_JITTER_BPS: u16 = 2_500;

#[derive(Debug, thiserror::Error)]
pub enum TunnelError {
    #[error("tunnel address {0:?} is not loopback (refusing to expose the hub publicly)")]
    NotLoopback(String),
    #[error("invalid address {0:?}: {1}")]
    BadAddress(String, std::io::Error),
    #[error("tunnel listener failed: {0}")]
    Listener(std::io::Error),
    #[error("dumbpipe handshake mismatch from peer")]
    BadHandshake,
    #[error("hub target unreachable: {0}")]
    HubUnreachable(std::io::Error),
    #[error("tunnel operation cancelled")]
    Cancelled,
}

/// Exponential backoff policy with bounded random jitter for reconnecting dropped Iroh
/// QUIC sessions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReconnectBackoff {
    /// Delay before the first retry (`attempt == 0`).
    pub initial: Duration,
    /// Upper bound for any computed backoff delay.
    pub max: Duration,
    /// Total connect attempts (including the initial attempt; clamped to at least 1).
    pub max_attempts: u32,
    /// Symmetric jitter fraction in basis points (0..=10_000, e.g. `2_500` for ±25%).
    pub jitter_bps: u16,
}

impl Default for ReconnectBackoff {
    fn default() -> Self {
        Self {
            initial: DEFAULT_BACKOFF_INITIAL,
            max: DEFAULT_BACKOFF_MAX,
            max_attempts: DEFAULT_BACKOFF_MAX_ATTEMPTS,
            jitter_bps: DEFAULT_BACKOFF_JITTER_BPS,
        }
    }
}

impl ReconnectBackoff {
    /// Deterministic exponential delay for 0-indexed `attempt`: `initial * 2^attempt`,
    /// capped at `self.max` without overflowing.
    pub fn base_delay(&self, attempt: u32) -> Duration {
        let shift = attempt.min(31);
        let factor = 1u128 << shift;
        let base_ms = self.initial.as_millis().saturating_mul(factor);
        let max_ms = self.max.as_millis();
        let capped_ms = base_ms.min(max_ms);
        Duration::from_millis(capped_ms.min(u64::MAX as u128) as u64)
    }

    /// Compute jittered delay from a caller-provided unit sample in `[0.0, 1.0]`.
    /// Maps `unit_sample` linearly across `[1 - jitter, 1 + jitter]` around `base_delay`,
    /// clamped to `[1ms, self.max]` when `base_delay > 0`.
    pub fn delay_with_sample(&self, attempt: u32, unit_sample: f64) -> Duration {
        let base = self.base_delay(attempt);
        let base_ms = base.as_millis() as f64;
        if base_ms <= 0.0 || self.jitter_bps == 0 {
            return base;
        }
        let sample = if unit_sample.is_finite() {
            unit_sample.clamp(0.0, 1.0)
        } else {
            0.5
        };
        let frac = (self.jitter_bps.min(10_000) as f64) / 10_000.0;
        let mult = 1.0 + (sample * 2.0 - 1.0) * frac;
        let max_ms = (self.max.as_millis() as f64).max(1.0);
        let jittered_ms = (base_ms * mult).round().clamp(1.0, max_ms);
        Duration::from_millis(jittered_ms as u64)
    }

    /// Compute a jittered delay for `attempt` using thread-local randomness.
    pub fn delay(&self, attempt: u32) -> Duration {
        self.delay_with_sample(attempt, rand::random::<f64>())
    }
}

/// Thread-safe handle for observing a running [`TcpTunnel`]'s live [`TransportDiagnostics`]
/// and cumulative reconnect count.
#[derive(Clone, Debug)]
pub struct TunnelDiagnosticsHandle {
    state: Arc<RwLock<TransportDiagnostics>>,
    reconnect_count: Arc<AtomicU64>,
}

impl TunnelDiagnosticsHandle {
    fn new(initial: TransportDiagnostics, reconnect_count: Arc<AtomicU64>) -> Self {
        Self {
            state: Arc::new(RwLock::new(initial)),
            reconnect_count,
        }
    }

    /// Latest recorded transport diagnostics snapshot (direct vs relay, RTT, remote addr, reconnect count).
    pub fn snapshot(&self) -> TransportDiagnostics {
        let mut diag = match self.state.read() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        };
        diag.reconnect_count = self.reconnect_count.load(Ordering::Relaxed);
        diag
    }

    /// Total number of reconnect attempts performed so far.
    pub fn reconnect_count(&self) -> u64 {
        self.reconnect_count.load(Ordering::Relaxed)
    }

    fn record_connection(&self, conn: &Connection) {
        let count = self.reconnect_count.load(Ordering::Relaxed);
        let diag = diagnostics_from_connection(conn, count);
        match self.state.write() {
            Ok(mut guard) => *guard = diag,
            Err(poisoned) => *poisoned.into_inner() = diag,
        }
    }
}

/// Establish an Iroh QUIC connection with exponential backoff and random jitter on transient
/// failure. Cancels promptly when `token` fires and increments `reconnect_count` on retries.
pub async fn connect_with_backoff(
    endpoint: &Endpoint,
    remote: iroh_base::EndpointAddr,
    alpn: &[u8],
    backoff: ReconnectBackoff,
    token: &CancellationToken,
    reconnect_count: &AtomicU64,
) -> Result<Connection> {
    let attempts = backoff.max_attempts.max(1);
    for attempt in 0..attempts {
        let outcome = tokio::select! {
            biased;
            _ = token.cancelled() => return Err(TunnelError::Cancelled.into()),
            res = endpoint.connect(remote.clone(), alpn) => res,
        };
        match outcome {
            Ok(conn) => return Ok(conn),
            Err(err) => {
                if attempt + 1 >= attempts {
                    return Err(err.into());
                }
                let retries = reconnect_count.fetch_add(1, Ordering::Relaxed) + 1;
                let delay = backoff.delay(attempt);
                warn!(
                    attempt = attempt + 1,
                    retries,
                    delay_ms = delay.as_millis() as u64,
                    "iroh connect failed, backing off: {err}"
                );
                tokio::select! {
                    biased;
                    _ = token.cancelled() => return Err(TunnelError::Cancelled.into()),
                    _ = tokio::time::sleep(delay) => {}
                }
            }
        }
    }
    Err(TunnelError::Cancelled.into())
}

/// Resolve `host:port` and accept it only when every address is loopback, so the tunnel can
/// never be misconfigured into exposing the hub on a LAN interface.
fn loopback_addrs(spec: &str) -> Result<Vec<SocketAddr>> {
    let addrs: Vec<SocketAddr> = spec
        .to_socket_addrs()
        .map_err(|e| TunnelError::BadAddress(spec.to_string(), e))?
        .collect();
    if addrs.is_empty() {
        return Err(TunnelError::BadAddress(
            spec.to_string(),
            std::io::Error::other("no addresses"),
        )
        .into());
    }
    if addrs.iter().any(|a| !a.ip().is_loopback()) {
        return Err(TunnelError::NotLoopback(spec.to_string()).into());
    }
    Ok(addrs)
}

fn tunnel_timeout() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::TimedOut, "tunnel io timeout")
}

type IoResult<T> = std::result::Result<T, std::io::Error>;

/// Read an HTTP/1.x request head (up to `\r\n\r\n`) under a bounded header byte cap and
/// half-open idle timeout, validate it, and ensure `X-Request-Id` is propagated or injected.
///
/// Returns `Ok(None)` when the peer closes cleanly before sending any bytes, or
/// `Ok(Some((rewritten_head, trailing_body_bytes, request_id)))`.
async fn read_and_rewrite_http_head<R: AsyncRead + Unpin>(
    from: &mut R,
    idle_timeout: Duration,
) -> IoResult<Option<(Vec<u8>, Vec<u8>, String)>> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        if buf.len() > MAX_HEADER_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("HTTP request headers exceed {MAX_HEADER_BYTES} bytes"),
            ));
        }
        let n = match tokio::time::timeout(idle_timeout, from.read(&mut chunk)).await {
            Ok(res) => res?,
            Err(_) => return Err(tunnel_timeout()),
        };
        if n == 0 {
            if buf.is_empty() {
                return Ok(None);
            }
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "incomplete HTTP request headers before EOF",
            ));
        }
        buf.extend_from_slice(&chunk[..n]);
    };

    let head = &buf[..head_end + 4];
    let remainder = &buf[head_end + 4..];
    if remainder.len() > MAX_REQUEST_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("HTTP request body exceeds {MAX_REQUEST_BYTES} bytes"),
        ));
    }
    let (rewritten, request_id) = rewrite_proxied_http_request_head(head)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))?;
    Ok(Some((rewritten, remainder.to_vec(), request_id)))
}

/// Forward remaining request body bytes while enforcing `MAX_REQUEST_BYTES`.
async fn copy_bounded_request_body<R, W>(
    from: &mut R,
    to: &mut W,
    initial_body_bytes: usize,
) -> IoResult<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut total = initial_body_bytes;
    let mut buf = [0u8; 8192];
    loop {
        let n = from.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n);
        if total > MAX_REQUEST_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("HTTP request body exceeds {MAX_REQUEST_BYTES} bytes"),
            ));
        }
        to.write_all(&buf[..n]).await?;
    }
    Ok(())
}

/// Copy TCP → Iroh until the local side EOFs, then `finish()` and wait for the remote ack.
async fn copy_up(
    mut from: impl AsyncRead + Unpin,
    mut send: SendStream,
    token: CancellationToken,
) -> IoResult<()> {
    tokio::select! {
        r = tokio::time::timeout(TUNNEL_IO_TIMEOUT, async {
            tokio::io::copy(&mut from, &mut send).await?;
            send.finish().map_err(std::io::Error::other)?;
            // Don't let a close drop bytes still in flight (same as dumbpipe's copy_to_noq).
            send.stopped().await.map_err(std::io::Error::other).map(|_| ())
        }) => match r {
            Ok(inner) => inner,
            Err(_) => Err(tunnel_timeout()),
        },
        _ = token.cancelled() => {
            let _ = send.reset(0u8.into());
            Ok(())
        }
    }
}

/// Copy client HTTP request (TCP → Iroh), validating HTTP bounds and ensuring `X-Request-Id`
/// is present on the proxied request.
async fn copy_http_request_to_iroh(
    mut from: impl AsyncRead + Unpin,
    mut send: SendStream,
    token: CancellationToken,
) -> IoResult<()> {
    tokio::select! {
        r = tokio::time::timeout(TUNNEL_IO_TIMEOUT, async {
            let Some((head, remainder, req_id)) =
                read_and_rewrite_http_head(&mut from, STREAM_IO_TIMEOUT).await?
            else {
                send.finish().map_err(std::io::Error::other)?;
                return send.stopped().await.map_err(std::io::Error::other).map(|_| ());
            };
            debug!(request_id = %req_id, "tunnel proxying HTTP request");
            send.write_all(&head).await?;
            if !remainder.is_empty() {
                send.write_all(&remainder).await?;
            }
            copy_bounded_request_body(&mut from, &mut send, remainder.len()).await?;
            send.finish().map_err(std::io::Error::other)?;
            send.stopped().await.map_err(std::io::Error::other).map(|_| ())
        }) => match r {
            Ok(inner) => inner,
            Err(_) => Err(tunnel_timeout()),
        },
        _ = token.cancelled() => {
            let _ = send.reset(0u8.into());
            Ok(())
        }
    }
}

/// Copy Iroh → TCP until the remote EOFs, then shut the local write side down.
async fn copy_down(
    mut recv: RecvStream,
    mut to: impl AsyncWrite + Unpin,
    token: CancellationToken,
) -> IoResult<()> {
    tokio::select! {
        r = tokio::time::timeout(TUNNEL_IO_TIMEOUT, async {
            tokio::io::copy(&mut recv, &mut to).await?;
            to.shutdown().await
        }) => match r {
            Ok(inner) => inner,
            Err(_) => Err(tunnel_timeout()),
        },
        _ = token.cancelled() => {
            let _ = recv.stop(0u8.into());
            Ok(())
        }
    }
}

/// Copy incoming gateway HTTP request (Iroh → local hub TCP), validating HTTP bounds and
/// propagating (or injecting) `X-Request-Id` before forwarding to the local hub.
async fn copy_http_request_to_tcp(
    mut recv: RecvStream,
    mut to: impl AsyncWrite + Unpin,
    token: CancellationToken,
) -> IoResult<()> {
    tokio::select! {
        r = tokio::time::timeout(TUNNEL_IO_TIMEOUT, async {
            let Some((head, remainder, req_id)) =
                read_and_rewrite_http_head(&mut recv, STREAM_IO_TIMEOUT).await?
            else {
                return to.shutdown().await;
            };
            debug!(request_id = %req_id, "gateway forwarding HTTP request");
            to.write_all(&head).await?;
            if !remainder.is_empty() {
                to.write_all(&remainder).await?;
            }
            to.flush().await?;
            copy_bounded_request_body(&mut recv, &mut to, remainder.len()).await?;
            to.shutdown().await
        }) => match r {
            Ok(inner) => inner,
            Err(_) => Err(tunnel_timeout()),
        },
        _ = token.cancelled() => {
            let _ = recv.stop(0u8.into());
            Ok(())
        }
    }
}

/// Both halves belong to the session future: failure or cancellation drops the
/// sibling immediately, while a successful half-close still allows its response.
async fn join_directions(
    up: impl std::future::Future<Output = IoResult<()>>,
    down: impl std::future::Future<Output = IoResult<()>>,
) -> IoResult<()> {
    tokio::try_join!(up, down)?;
    Ok(())
}

/// Bidirectionally forward a client tunnel session (TCP request → Iroh, Iroh response → TCP).
async fn forward_client_tunnel(tcp: TcpStream, send: SendStream, recv: RecvStream) -> IoResult<()> {
    let (tcp_read, tcp_write) = tcp.into_split();
    let token = CancellationToken::new();
    join_directions(
        copy_http_request_to_iroh(tcp_read, send, token.clone()),
        copy_down(recv, tcp_write, token),
    )
    .await
}

/// Bidirectionally forward a gateway session (Iroh request → hub TCP, hub TCP response → Iroh).
async fn forward_gateway_tunnel(
    tcp: TcpStream,
    send: SendStream,
    recv: RecvStream,
) -> IoResult<()> {
    let (tcp_read, tcp_write) = tcp.into_split();
    let token = CancellationToken::new();
    join_directions(
        copy_up(tcp_read, send, token.clone()),
        copy_http_request_to_tcp(recv, tcp_write, token),
    )
    .await
}

/// **Connect side** (replaces `dumbpipe connect-tcp`). A loopback TCP listener whose
/// connections are forwarded over Iroh QUIC to the hub ticket, with exponential-backoff
/// reconnects, `X-Request-Id` propagation, and live [`TransportDiagnostics`].
pub struct TcpTunnel {
    listener: TcpListener,
    endpoint: Endpoint,
    remote: iroh_base::EndpointAddr,
    alpn: Vec<u8>,
    mode: WireMode,
    backoff: ReconnectBackoff,
    reconnect_count: Arc<AtomicU64>,
    diagnostics: TunnelDiagnosticsHandle,
}

impl TcpTunnel {
    /// Bind the loopback listener. Call [`TcpTunnel::serve`] afterwards (e.g. in a spawned
    /// task) so callers can learn [`TcpTunnel::local_addr`] without waiting on the accept loop.
    pub async fn bind(
        endpoint: Endpoint,
        ticket: &EndpointTicket,
        bind: &str,
        mode: WireMode,
    ) -> Result<Self> {
        let addrs = loopback_addrs(bind)?;
        let listener = TcpListener::bind(addrs.as_slice())
            .await
            .map_err(TunnelError::Listener)?;
        let remote = ticket.endpoint_addr().clone();
        let reconnect_count = Arc::new(AtomicU64::new(0));
        let initial_diag = TransportDiagnostics::disconnected(Some(remote.id), 0);
        let diagnostics = TunnelDiagnosticsHandle::new(initial_diag, reconnect_count.clone());
        info!(local = %listener.local_addr().map_err(TunnelError::Listener)?, ?mode, remote = %remote.id.fmt_short(), "iroh tcp tunnel listening");
        Ok(Self {
            listener,
            endpoint,
            remote,
            alpn: mode.alpn().to_vec(),
            mode,
            backoff: ReconnectBackoff::default(),
            reconnect_count,
            diagnostics,
        })
    }

    /// Customize the exponential-backoff reconnect policy before calling [`Self::serve`].
    pub fn with_backoff(mut self, backoff: ReconnectBackoff) -> Self {
        self.backoff = backoff;
        self
    }

    pub fn local_addr(&self) -> Result<SocketAddr> {
        self.listener
            .local_addr()
            .map_err(TunnelError::Listener)
            .map_err(Into::into)
    }

    /// Return a clonable handle to inspect live [`TransportDiagnostics`] while serving.
    pub fn diagnostics_handle(&self) -> TunnelDiagnosticsHandle {
        self.diagnostics.clone()
    }

    /// Current snapshot of this tunnel's [`TransportDiagnostics`].
    pub fn diagnostics(&self) -> TransportDiagnostics {
        self.diagnostics.snapshot()
    }

    /// Run the accept loop until `token` is cancelled.
    pub async fn serve(self, token: CancellationToken) -> Result<()> {
        let mut sessions = tokio::task::JoinSet::new();
        let shared_conn: Arc<tokio::sync::Mutex<Option<Connection>>> =
            Arc::new(tokio::sync::Mutex::new(None));
        let mut accept_error_streak: u32 = 0;

        loop {
            let accepted = tokio::select! {
                biased;
                _ = token.cancelled() => break,
                Some(_) = sessions.join_next(), if !sessions.is_empty() => continue,
                r = self.listener.accept() => r,
            };
            let (tcp, peer) = match accepted {
                Ok(x) => {
                    accept_error_streak = 0;
                    x
                }
                Err(e) => {
                    let delay = self.backoff.delay(accept_error_streak);
                    accept_error_streak = accept_error_streak.saturating_add(1);
                    warn!(delay_ms = delay.as_millis() as u64, "tunnel accept error: {e}");
                    tokio::select! {
                        _ = token.cancelled() => break,
                        _ = tokio::time::sleep(delay) => {},
                    }
                    continue;
                }
            };
            let endpoint = self.endpoint.clone();
            let remote = self.remote.clone();
            let alpn = self.alpn.clone();
            let mode = self.mode;
            let backoff = self.backoff;
            let reconnect_count = self.reconnect_count.clone();
            let diagnostics = self.diagnostics.clone();
            let session_token = token.clone();
            let shared_conn = shared_conn.clone();

            sessions.spawn(async move {
                match mode {
                    WireMode::Dumbpipe => {
                        let conn = match connect_with_backoff(
                            &endpoint,
                            remote,
                            &alpn,
                            backoff,
                            &session_token,
                            &reconnect_count,
                        )
                        .await
                        {
                            Ok(c) => c,
                            Err(e) => {
                                warn!("tunnel connect failed for {peer}: {e}");
                                return;
                            }
                        };
                        diagnostics.record_connection(&conn);
                        let (mut send, recv) = match conn.open_bi().await {
                            Ok(s) => s,
                            Err(e) => {
                                warn!("tunnel open_bi failed for {peer}: {e}");
                                conn.close(0u8.into(), b"done");
                                return;
                            }
                        };
                        if send.write_all(&DUMBPIPE_HANDSHAKE).await.is_err() {
                            conn.close(0u8.into(), b"done");
                            return;
                        }
                        if let Err(e) = forward_client_tunnel(tcp, send, recv).await {
                            debug!("tunnel session {peer} ended: {e}");
                        }
                        conn.close(0u8.into(), b"done");
                    }
                    WireMode::Lafto => {
                        let (conn, send, recv) = match open_lafto_stream_with_reconnect(
                            &shared_conn,
                            &endpoint,
                            &remote,
                            &alpn,
                            backoff,
                            &session_token,
                            &reconnect_count,
                            &diagnostics,
                        )
                        .await
                        {
                            Ok(parts) => parts,
                            Err(e) => {
                                warn!("tunnel lafto connect/open_bi failed for {peer}: {e}");
                                return;
                            }
                        };
                        diagnostics.record_connection(&conn);
                        if let Err(e) = forward_client_tunnel(tcp, send, recv).await {
                            debug!("tunnel session {peer} ended: {e}");
                        }
                    }
                }
            });
        }
        sessions.abort_all();
        while sessions.join_next().await.is_some() {}
        if let Some(conn) = shared_conn.lock().await.take() {
            conn.close(0u8.into(), b"done");
        }
        Ok(())
    }
}

/// Reuse an existing `/lafto/hub/1` QUIC connection when healthy; if missing or dropped,
/// reconnect using exponential backoff with jitter and update diagnostics.
#[allow(clippy::too_many_arguments)]
async fn open_lafto_stream_with_reconnect(
    shared_conn: &tokio::sync::Mutex<Option<Connection>>,
    endpoint: &Endpoint,
    remote: &iroh_base::EndpointAddr,
    alpn: &[u8],
    backoff: ReconnectBackoff,
    token: &CancellationToken,
    reconnect_count: &AtomicU64,
    diagnostics: &TunnelDiagnosticsHandle,
) -> Result<(Connection, SendStream, RecvStream)> {
    let existing = { shared_conn.lock().await.clone() };
    if let Some(conn) = existing {
        if conn.close_reason().is_none() {
            if let Ok((send, recv)) = conn.open_bi().await {
                return Ok((conn, send, recv));
            }
        }
        // Cached connection died; drop it and count this as a reconnect.
        let mut guard = shared_conn.lock().await;
        if guard
            .as_ref()
            .is_some_and(|c| c.stable_id() == conn.stable_id())
        {
            *guard = None;
        }
        reconnect_count.fetch_add(1, Ordering::Relaxed);
    }

    let conn = connect_with_backoff(
        endpoint,
        remote.clone(),
        alpn,
        backoff,
        token,
        reconnect_count,
    )
    .await?;
    diagnostics.record_connection(&conn);
    {
        let mut guard = shared_conn.lock().await;
        *guard = Some(conn.clone());
    }
    let (send, recv) = conn.open_bi().await?;
    Ok((conn, send, recv))
}

/// **Listen side** (replaces `dumbpipe listen-tcp`). Accept Iroh connections on
/// [`crate::LAFTO_HUB_ALPN`] (stream-per-request, many per connection) and
/// [`crate::DUMBPIPE_ALPN`] (handshake + one stream per connection, exactly what
/// `dumbpipe connect-tcp` clients do), forwarding each stream to the local hub `target`.
pub async fn serve_gateway(
    endpoint: Endpoint,
    target: &str,
    token: CancellationToken,
) -> Result<()> {
    let addrs = loopback_addrs(target)?;
    info!(target = %target, id = %endpoint.id().fmt_short(), "iroh hub gateway listening");
    let mut sessions = tokio::task::JoinSet::new();
    loop {
        let incoming = tokio::select! {
            biased;
            _ = token.cancelled() => break,
            Some(_) = sessions.join_next(), if !sessions.is_empty() => continue,
            r = endpoint.accept() => r,
        };
        let Some(incoming) = incoming else { break };
        let accepting = match incoming.accept() {
            Ok(a) => a,
            Err(e) => {
                warn!("gateway: refusing connection: {e}");
                continue;
            }
        };
        let addrs = addrs.clone();
        sessions.spawn(async move {
            if let Err(e) = handle_gateway_connection(accepting, addrs).await {
                warn!("gateway session ended: {e}");
            }
        });
    }
    sessions.abort_all();
    while sessions.join_next().await.is_some() {}
    Ok(())
}

async fn handle_gateway_connection(
    accepting: iroh::endpoint::Accepting,
    addrs: Vec<SocketAddr>,
) -> Result<()> {
    let conn: Connection = accepting.await?;
    let remote = conn.remote_id();
    let alpn = conn.alpn().to_vec();
    let is_dumbpipe = alpn == DUMBPIPE_ALPN;
    let diag = diagnostics_from_connection(&conn, 0);
    info!(
        remote = %remote.fmt_short(),
        alpn = %String::from_utf8_lossy(&alpn),
        transport = ?diag.transport,
        rtt_ms = ?diag.rtt_ms,
        "gateway accepted connection"
    );
    let mut streams = tokio::task::JoinSet::new();
    loop {
        let accepted = tokio::select! {
            Some(_) = streams.join_next(), if !streams.is_empty() => continue,
            stream = conn.accept_bi() => stream,
        };
        let (mut send, mut recv) = match accepted {
            Ok(s) => s,
            Err(e) => {
                debug!("gateway {remote}: no more streams: {e}");
                break;
            }
        };
        if is_dumbpipe {
            let mut buf = [0u8; DUMBPIPE_HANDSHAKE.len()];
            let handshake_ok = matches!(
                tokio::time::timeout(STREAM_IO_TIMEOUT, recv.read_exact(&mut buf)).await,
                Ok(Ok(())) if buf == DUMBPIPE_HANDSHAKE
            );
            if !handshake_ok {
                warn!("gateway {remote}: bad or timed-out dumbpipe handshake");
                return Err(TunnelError::BadHandshake.into());
            }
        }
        let tcp = match TcpStream::connect(addrs.as_slice()).await {
            Ok(t) => t,
            Err(e) => {
                warn!("gateway {remote}: hub target unreachable: {e}");
                let _ = send.reset(1u8.into());
                if is_dumbpipe {
                    return Err(TunnelError::HubUnreachable(e).into());
                }
                continue;
            }
        };
        if is_dumbpipe {
            // dumbpipe's own listener serves exactly one stream per connection (its clients
            // open one QUIC connection per TCP session). Serve it inline and only then close,
            // otherwise the close would cut the response off mid-flight.
            if let Err(e) = forward_gateway_tunnel(tcp, send, recv).await {
                debug!("gateway stream {remote} ended: {e}");
            }
            break;
        }
        streams.spawn(async move {
            if let Err(e) = forward_gateway_tunnel(tcp, send, recv).await {
                debug!("gateway stream {remote} ended: {e}");
            }
        });
    }
    streams.abort_all();
    while streams.join_next().await.is_some() {}
    conn.close(0u8.into(), b"done");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MeshError;

    struct DropFlag(std::sync::Arc<std::sync::atomic::AtomicBool>);
    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    #[tokio::test]
    async fn direction_failure_drops_pending_sibling() {
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        };
        let dropped = Arc::new(AtomicBool::new(false));
        let marker = dropped.clone();
        let result = join_directions(
            async {
                tokio::task::yield_now().await;
                Err(std::io::Error::other("fixture failure"))
            },
            async move {
                let _guard = DropFlag(marker);
                std::future::pending::<IoResult<()>>().await
            },
        )
        .await;
        assert!(result.is_err());
        assert!(dropped.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn successful_half_close_waits_for_response() {
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        let (finish_tx, finish_rx) = tokio::sync::oneshot::channel();
        let response = async {
            ready_rx.await.unwrap();
            tokio::task::yield_now().await;
            finish_tx.send(()).unwrap();
            Ok(())
        };
        join_directions(
            async {
                ready_tx.send(()).unwrap();
                Ok(())
            },
            response,
        )
        .await
        .unwrap();
        finish_rx.await.unwrap();
    }

    #[tokio::test]
    async fn dropping_session_drops_both_directions() {
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        };
        let a = Arc::new(AtomicBool::new(false));
        let b = Arc::new(AtomicBool::new(false));
        let pending = |flag| async move {
            let _guard = DropFlag(flag);
            std::future::pending::<IoResult<()>>().await
        };
        let result = tokio::time::timeout(
            Duration::from_millis(5),
            join_directions(pending(a.clone()), pending(b.clone())),
        )
        .await;
        assert!(result.is_err());
        assert!(a.load(Ordering::SeqCst) && b.load(Ordering::SeqCst));
    }

    /// Scheduler-only microbenchmark; no sockets, Iroh endpoints or external services.
    #[tokio::test]
    #[ignore = "explicit local scheduler profiling only"]
    async fn profile_forwarding_task_overhead() {
        async fn half() -> IoResult<()> {
            tokio::task::yield_now().await;
            Ok(())
        }
        let loops = 10_000;
        let started = std::time::Instant::now();
        for _ in 0..loops {
            let (a, b) = tokio::join!(tokio::spawn(half()), tokio::spawn(half()));
            a.unwrap().unwrap();
            b.unwrap().unwrap();
        }
        let spawned = started.elapsed();
        let started = std::time::Instant::now();
        for _ in 0..loops {
            join_directions(half(), half()).await.unwrap();
        }
        eprintln!("{loops} synthetic half-close pairs: detached_tasks={spawned:?}, structured={:?}; task allocations removed={}", started.elapsed(), loops*2);
    }

    #[test]
    fn refuses_non_loopback_targets() {
        assert!(loopback_addrs("127.0.0.1:7420").is_ok());
        assert!(loopback_addrs("[::1]:7420").is_ok());
        assert!(matches!(
            loopback_addrs("0.0.0.0:7420"),
            Err(MeshError::Tunnel(TunnelError::NotLoopback(_)))
        ));
        assert!(matches!(
            loopback_addrs("192.168.1.10:7420"),
            Err(MeshError::Tunnel(TunnelError::NotLoopback(_)))
        ));
    }

    #[test]
    fn backoff_calculation_exponential_jitter_and_cap() {
        let policy = ReconnectBackoff {
            initial: Duration::from_millis(200),
            max: Duration::from_secs(30),
            max_attempts: 5,
            jitter_bps: 2_500, // ±25%
        };

        // Pure exponential progression, capped at max without overflow.
        assert_eq!(policy.base_delay(0), Duration::from_millis(200));
        assert_eq!(policy.base_delay(1), Duration::from_millis(400));
        assert_eq!(policy.base_delay(2), Duration::from_millis(800));
        assert_eq!(policy.base_delay(3), Duration::from_millis(1_600));
        assert_eq!(policy.base_delay(8), Duration::from_secs(30));
        assert_eq!(policy.base_delay(100), Duration::from_secs(30));
        assert_eq!(policy.base_delay(u32::MAX), Duration::from_secs(30));

        // Deterministic symmetric ±25% jitter bounds.
        assert_eq!(policy.delay_with_sample(0, 0.0), Duration::from_millis(150));
        assert_eq!(policy.delay_with_sample(0, 0.5), Duration::from_millis(200));
        assert_eq!(policy.delay_with_sample(0, 1.0), Duration::from_millis(250));
        // Non-finite samples fall back safely to midpoint (no panic).
        assert_eq!(
            policy.delay_with_sample(1, f64::NAN),
            Duration::from_millis(400)
        );
        // Upper jitter at max is clamped to max.
        assert_eq!(policy.delay_with_sample(20, 1.0), Duration::from_secs(30));

        // Random jitter stays strictly within bounds.
        for _ in 0..100 {
            let d = policy.delay(0);
            assert!(
                d >= Duration::from_millis(150) && d <= Duration::from_millis(250),
                "unexpected jittered delay: {d:?}"
            );
            assert!(policy.delay(20) <= policy.max);
        }
    }

    #[tokio::test]
    async fn tunnel_http_head_reader_propagates_request_id_and_enforces_bounds() {
        // 1. Missing X-Request-Id is generated and trailing body bytes are preserved.
        let (mut r, mut w) = tokio::io::duplex(4096);
        w.write_all(b"POST /public/submit HTTP/1.1\r\nhost: 127.0.0.1\r\ncontent-length: 4\r\n\r\nbody")
            .await
            .unwrap();
        let (head, rem, id) = read_and_rewrite_http_head(&mut r, Duration::from_secs(1))
            .await
            .unwrap()
            .expect("head present");
        assert_eq!(id.len(), 32);
        assert_eq!(rem, b"body");
        let head_str = String::from_utf8(head).unwrap();
        assert!(head_str.contains(&format!("x-request-id: {id}\r\n\r\n")));
        drop(w);

        // 2. Existing X-Request-Id is propagated unchanged.
        let (mut r2, mut w2) = tokio::io::duplex(4096);
        let orig = b"GET /health HTTP/1.1\r\nX-Request-Id: peer-trace-7\r\n\r\n";
        w2.write_all(orig).await.unwrap();
        let (head2, rem2, id2) = read_and_rewrite_http_head(&mut r2, Duration::from_secs(1))
            .await
            .unwrap()
            .expect("head present");
        assert_eq!(id2, "peer-trace-7");
        assert_eq!(head2, orig);
        assert!(rem2.is_empty());
        drop(w2);

        // 3. Oversized headers (> 64 KiB) are rejected.
        let (mut r3, mut w3) = tokio::io::duplex(128 * 1024);
        let spam = vec![b'B'; MAX_HEADER_BYTES + 1024];
        tokio::spawn(async move {
            let _ = w3.write_all(&spam).await;
        });
        let err = read_and_rewrite_http_head(&mut r3, Duration::from_secs(1))
            .await
            .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);

        // 4. Half-open stream without \r\n\r\n times out cleanly.
        let (mut r4, mut w4) = tokio::io::duplex(1024);
        w4.write_all(b"GET /health HTTP/1.1\r\n").await.unwrap();
        let err4 = read_and_rewrite_http_head(&mut r4, Duration::from_millis(25))
            .await
            .unwrap_err();
        assert_eq!(err4.kind(), std::io::ErrorKind::TimedOut);
        drop(w4);
    }
}
