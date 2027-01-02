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
use std::time::Duration;

use iroh::endpoint::{Connection, Endpoint, RecvStream, SendStream};
use iroh_tickets::endpoint::EndpointTicket;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use crate::http::WireMode;
use crate::{Result, DUMBPIPE_ALPN, DUMBPIPE_HANDSHAKE};

/// Loopback address the Tauri app exposes the hub on when tunneling (`7420` is the hub's own
/// port; `17420` avoids colliding with a hub running on the same machine).
pub const DEFAULT_TUNNEL_BIND: &str = "127.0.0.1:17420";
/// Default hub HTTP address on the coordinator host.
pub const DEFAULT_HUB_TARGET: &str = "127.0.0.1:7420";
/// Hard cap on a single tunnelled TCP connection (the hub's ledger dump is < 8 MiB).
pub const TUNNEL_IO_TIMEOUT: Duration = Duration::from_secs(120);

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
        }) => r.unwrap_or(Err(tunnel_timeout())),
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
        }) => r.unwrap_or(Err(tunnel_timeout())),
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

/// Bidirectionally forward without spawning two detached tasks per session.
/// TCP request EOF must not cancel the still-in-flight HTTP response.
async fn forward_bidi(tcp: TcpStream, send: SendStream, recv: RecvStream) -> IoResult<()> {
    let (tcp_read, tcp_write) = tcp.into_split();
    let token = CancellationToken::new();
    join_directions(
        copy_up(tcp_read, send, token.clone()),
        copy_down(recv, tcp_write, token),
    )
    .await
}

/// **Connect side** (replaces `dumbpipe connect-tcp`). A loopback TCP listener whose every
/// connection becomes one Iroh connection + bidi stream to the hub ticket.
pub struct TcpTunnel {
    listener: TcpListener,
    endpoint: Endpoint,
    remote: iroh_base::EndpointAddr,
    alpn: Vec<u8>,
    mode: WireMode,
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
        info!(local = %listener.local_addr().map_err(TunnelError::Listener)?, ?mode, remote = %ticket.endpoint_addr().id.fmt_short(), "iroh tcp tunnel listening");
        Ok(Self {
            listener,
            endpoint,
            remote: ticket.endpoint_addr().clone(),
            alpn: mode.alpn().to_vec(),
            mode,
        })
    }

    pub fn local_addr(&self) -> Result<SocketAddr> {
        self.listener
            .local_addr()
            .map_err(TunnelError::Listener)
            .map_err(Into::into)
    }

    /// Run the accept loop until `token` is cancelled.
    pub async fn serve(self, token: CancellationToken) -> Result<()> {
        let mut sessions = tokio::task::JoinSet::new();
        loop {
            let accepted = tokio::select! {
                biased;
                _ = token.cancelled() => break,
                Some(_) = sessions.join_next(), if !sessions.is_empty() => continue,
                r = self.listener.accept() => r,
            };
            let (tcp, peer) = match accepted {
                Ok(x) => x,
                Err(e) => {
                    warn!("tunnel accept error: {e}");
                    tokio::select! {
                        _ = token.cancelled() => break,
                        _ = tokio::time::sleep(Duration::from_millis(100)) => {},
                    }
                    continue;
                }
            };
            let endpoint = self.endpoint.clone();
            let remote = self.remote.clone();
            let alpn = self.alpn.clone();
            let mode = self.mode;
            sessions.spawn(async move {
                let conn = match endpoint.connect(remote, &alpn).await {
                    Ok(c) => c,
                    Err(e) => {
                        warn!("tunnel connect failed for {peer}: {e}");
                        return;
                    }
                };
                let (mut send, recv) = match conn.open_bi().await {
                    Ok(s) => s,
                    Err(e) => {
                        warn!("tunnel open_bi failed for {peer}: {e}");
                        return;
                    }
                };
                if mode.handshake() && send.write_all(&DUMBPIPE_HANDSHAKE).await.is_err() {
                    return;
                }
                if let Err(e) = forward_bidi(tcp, send, recv).await {
                    debug!("tunnel session {peer} ended: {e}");
                }
                conn.close(0u8.into(), b"done");
            });
        }
        sessions.abort_all();
        while sessions.join_next().await.is_some() {}
        Ok(())
    }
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
    info!(remote = %remote.fmt_short(), alpn = %String::from_utf8_lossy(&alpn), "gateway accepted connection");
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
            if recv.read_exact(&mut buf).await.is_err() || buf != DUMBPIPE_HANDSHAKE {
                warn!("gateway {remote}: bad dumbpipe handshake");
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
            if let Err(e) = forward_bidi(tcp, send, recv).await {
                debug!("gateway stream {remote} ended: {e}");
            }
            break;
        }
        streams.spawn(async move {
            if let Err(e) = forward_bidi(tcp, send, recv).await {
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
}
