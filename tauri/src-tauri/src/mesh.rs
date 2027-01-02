//! Iroh mesh service embedded in the app.
//!
//! Owns a small dedicated tokio runtime (iroh's endpoint spawns its own tasks) and exposes:
//!   * a persistent-identity client node ([`MeshService::ensure_node`]),
//!   * a loopback TCP tunnel to the hub over Iroh ([`MeshService::connect`]) so every existing
//!     HTTP client keeps working against `http://127.0.0.1:17420`,
//!   * direct HTTP-over-Iroh for the frontend's `fetchFn` adapter ([`MeshService::http`]),
//!   * an optional in-app gateway ([`MeshService::start_gateway`]) when the desktop app hosts
//!     `iroh_cluster_hub.py` itself.
//!
//! Tickets are never logged in full; status carries the redacted form only.

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use iroh_mesh::http::{http_request, IrohHttpRequest, IrohHttpResponse, WireMode};
use iroh_mesh::node::{load_or_create_secret, MeshNode};
use iroh_mesh::ticket::{parse_ticket, redact, relay_urls};
use iroh_mesh::tunnel::{serve_gateway, TcpTunnel, DEFAULT_HUB_TARGET, DEFAULT_TUNNEL_BIND};
use iroh_mesh::MeshError;
use tokio_util::sync::CancellationToken;

#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct MeshStatus {
    pub node_id: Option<String>,
    pub relay_urls: Vec<String>,
    pub online: bool,
    pub connected: bool,
    pub ticket_redacted: Option<String>,
    pub mode: Option<String>,
    pub tunnel_local: Option<String>,
    pub gateway_ticket: Option<String>,
    pub gateway_target: Option<String>,
    pub last_latency_ms: Option<u64>,
    pub last_error: Option<String>,
}

/// JSON-friendly request for the Tauri command (body as text / JSON, not base64).
#[derive(Clone, Debug, serde::Deserialize)]
pub struct IrohHttpCall {
    pub method: String,
    pub target: String,
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub bearer: Option<String>,
    #[serde(default = "default_timeout")]
    pub timeout_sec: u64,
}

fn default_timeout() -> u64 {
    45
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct IrohHttpResult {
    pub status: u16,
    pub reason: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
    pub alpn: String,
    pub elapsed_ms: u64,
}

impl From<IrohHttpResponse> for IrohHttpResult {
    fn from(r: IrohHttpResponse) -> Self {
        let body = r.text();
        Self {
            status: r.status,
            reason: r.reason,
            headers: r.headers,
            body,
            alpn: r.alpn,
            elapsed_ms: r.elapsed_ms,
        }
    }
}

pub struct MeshService {
    runtime: tokio::runtime::Runtime,
    // All frontend calls share one initialization future. Failed/cancelled
    // initializations may be retried without keeping an unused endpoint alive.
    node: tokio::sync::OnceCell<MeshNode>,
    ticket: Mutex<Option<iroh_tickets::endpoint::EndpointTicket>>,
    mode: Mutex<WireMode>,
    tunnel_stop: Mutex<Option<CancellationToken>>,
    tunnel_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    connection_action: tokio::sync::Mutex<()>,
    gateway_stop: Mutex<Option<CancellationToken>>,
    gateway_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    gateway_action: tokio::sync::Mutex<()>,
    status: Mutex<MeshStatus>,
    identity_path: PathBuf,
}

impl MeshService {
    pub fn new(identity_path: PathBuf) -> Result<Self, String> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .thread_name("lafto-iroh")
            .build()
            .map_err(|e| format!("iroh runtime: {e}"))?;
        Ok(Self {
            runtime,
            node: tokio::sync::OnceCell::new(),
            ticket: Mutex::new(None),
            mode: Mutex::new(WireMode::Lafto),
            tunnel_stop: Mutex::new(None),
            tunnel_task: Mutex::new(None),
            connection_action: tokio::sync::Mutex::new(()),
            gateway_stop: Mutex::new(None),
            gateway_task: Mutex::new(None),
            gateway_action: tokio::sync::Mutex::new(()),
            status: Mutex::new(MeshStatus::default()),
            identity_path,
        })
    }

    pub fn status(&self) -> MeshStatus {
        self.status.lock().unwrap().clone()
    }

    fn update(&self, f: impl FnOnce(&mut MeshStatus)) {
        if let Ok(mut s) = self.status.lock() {
            f(&mut s);
        }
    }

    /// Bind (once) the client endpoint with the persistent identity file, then wait up to 5 s
    /// for relay / address discovery so direct connections work as early as possible.
    pub async fn ensure_node(&self) -> Result<MeshNode, String> {
        self.node
            .get_or_try_init(|| async {
                let path = self.identity_path.clone();
                let node = self
                    .run(async move {
                        let secret = load_or_create_secret(Some(&path))?;
                        let node = MeshNode::bind_client(secret).await?;
                        node.wait_online().await;
                        Ok::<_, MeshError>(node)
                    })
                    .await?;
                self.update(|s| {
                    s.node_id = Some(node.id_hex());
                    s.relay_urls = node
                        .endpoint()
                        .addr()
                        .relay_urls()
                        .map(|u| u.to_string())
                        .collect();
                });
                Ok(node)
            })
            .await
            .cloned()
    }

    /// Open (or re-open) the loopback TCP tunnel to the hub behind `ticket`.
    /// `mode = "auto"` tries our native ALPN first and falls back to dumbpipe's.
    /// Errors are also recorded in `status.last_error` for the script-free Iroh page.
    pub async fn connect(
        &self,
        ticket_str: &str,
        mode: &str,
        bind: Option<String>,
    ) -> Result<MeshStatus, String> {
        // Validate first so a malformed invite does not tear down a good tunnel.
        parse_ticket(ticket_str).map_err(|e| e.to_string())?;
        let _action = self.connection_action.lock().await;
        self.stop_tunnel();
        self.wait_tunnel_closed().await;
        let attempt = CancellationToken::new();
        // A caller may abandon connect after the listener has started but
        // before its health request finishes. Do not leave that listener live.
        let cancel_on_drop = attempt.clone().drop_guard();
        *self.tunnel_stop.lock().unwrap() = Some(attempt.clone());
        let result = tokio::select! {
            biased;
            _ = attempt.cancelled() => Err("Iroh connection cancelled".into()),
            result = self.connect_inner(ticket_str, mode, bind, attempt.clone()) => result,
        };
        match result {
            Ok(s) => {
                cancel_on_drop.disarm();
                Ok(s)
            }
            Err(e) => {
                self.stop_tunnel();
                self.update(|s| {
                    s.connected = false;
                    s.last_error = Some(e.clone());
                });
                Err(e)
            }
        }
    }

    async fn connect_inner(
        &self,
        ticket_str: &str,
        mode: &str,
        bind: Option<String>,
        attempt: CancellationToken,
    ) -> Result<MeshStatus, String> {
        let ticket = parse_ticket(ticket_str).map_err(|e| e.to_string())?;
        let node = self.ensure_node().await?;
        let bind = bind.unwrap_or_else(|| DEFAULT_TUNNEL_BIND.to_string());
        let (resolved, probe_health) = match mode {
            "dumbpipe" => (WireMode::Dumbpipe, None),
            "lafto" => (WireMode::Lafto, None),
            _ => {
                // auto: whichever ALPN the remote answers /health on
                let probe = IrohHttpRequest::get("/health");
                match self
                    .roundtrip(&node, &ticket, &probe, WireMode::Lafto, 15)
                    .await
                {
                    Ok(health) => (WireMode::Lafto, Some(health)),
                    Err(_) => (WireMode::Dumbpipe, None),
                }
            }
        };
        let ep = node.endpoint().clone();
        let t = ticket.clone();
        let bind2 = bind.clone();
        let (tunnel, local) = self
            .run(async move {
                let tunnel = TcpTunnel::bind(ep, &t, &bind2, resolved).await?;
                let local = tunnel.local_addr()?;
                Ok::<_, MeshError>((tunnel, local))
            })
            .await?;
        let t = attempt;
        let task = self.runtime.spawn(async move {
            if let Err(e) = tunnel.serve(t).await {
                tracing::warn!("iroh tunnel ended: {e}");
            }
        });
        *self.tunnel_task.lock().unwrap() = Some(task);
        let health = if let Some(health) = probe_health {
            Ok(health)
        } else {
            self.roundtrip(
                &node,
                &ticket,
                &IrohHttpRequest::get("/health"),
                resolved,
                20,
            )
            .await
        };
        // Serialize the final connected-state publication with synchronous Stop.
        let control = self.tunnel_stop.lock().unwrap();
        if control.as_ref().is_none_or(CancellationToken::is_cancelled) {
            return Err("Iroh connection cancelled".into());
        }
        *self.ticket.lock().unwrap() = Some(ticket.clone());
        *self.mode.lock().unwrap() = resolved;
        let red = redact(&ticket.to_string());
        let relays = relay_urls(&ticket);
        let mode_name = format!("{resolved:?}").to_lowercase();
        self.update(|s| {
            s.connected = true;
            s.ticket_redacted = Some(red);
            s.relay_urls = relays;
            s.mode = Some(mode_name);
            s.tunnel_local = Some(local.to_string());
            match &health {
                Ok(h) => {
                    s.online = true;
                    s.last_latency_ms = Some(h.elapsed_ms);
                    s.last_error = None;
                }
                Err(e) => {
                    s.online = false;
                    s.last_error = Some(format!("tunnel open but hub /health failed: {e}"));
                }
            }
        });
        Ok(self.status())
    }

    pub fn stop_tunnel(&self) {
        let mut control = self.tunnel_stop.lock().unwrap();
        if let Some(t) = control.take() {
            t.cancel();
        }
        if let Some(task) = self.tunnel_task.lock().unwrap().as_ref() {
            task.abort();
        }
        *self.ticket.lock().unwrap() = None;
        self.update(|s| {
            s.connected = false;
            s.online = false;
            s.tunnel_local = None;
        });
    }

    async fn wait_tunnel_closed(&self) {
        let task = self.tunnel_task.lock().unwrap().take();
        if let Some(task) = task {
            let _ = task.await;
        }
    }

    pub async fn disconnect(&self) -> MeshStatus {
        let _action = self.connection_action.lock().await;
        self.stop_tunnel();
        self.wait_tunnel_closed().await;
        self.status()
    }

    /// Accept Iroh connections on this device and forward them to a local hub HTTP target.
    /// Errors are also recorded in `status.last_error`.
    pub async fn start_gateway(&self, target: Option<String>) -> Result<MeshStatus, String> {
        let _action = self.gateway_action.lock().await;
        match self.start_gateway_inner(target).await {
            Ok(s) => Ok(s),
            Err(e) => {
                self.update(|s| s.last_error = Some(e.clone()));
                Err(e)
            }
        }
    }

    async fn start_gateway_inner(&self, target: Option<String>) -> Result<MeshStatus, String> {
        let target = target.unwrap_or_else(|| DEFAULT_HUB_TARGET.to_string());
        self.stop_gateway_task().await;
        let path = self.identity_path.clone();
        let node = self
            .run(async move {
                let secret = load_or_create_secret(Some(&path))?;
                let node = MeshNode::bind_gateway(secret).await?;
                node.wait_online().await;
                Ok::<_, MeshError>(node)
            })
            .await?;
        let ticket = node.ticket();
        let ep = node.endpoint().clone();
        let token = CancellationToken::new();
        let t = token.clone();
        let tgt = target.clone();
        let task = self.runtime.spawn(async move {
            if let Err(e) = serve_gateway(ep, &tgt, t).await {
                tracing::warn!("iroh gateway ended: {e}");
            }
        });
        *self.gateway_task.lock().unwrap() = Some(task);
        *self.gateway_stop.lock().unwrap() = Some(token);
        self.update(|s| {
            s.node_id = Some(node.id_hex());
            s.gateway_ticket = Some(ticket.to_string());
            s.gateway_target = Some(target);
            s.relay_urls = node
                .endpoint()
                .addr()
                .relay_urls()
                .map(|u| u.to_string())
                .collect();
        });
        Ok(self.status())
    }

    async fn stop_gateway_task(&self) {
        if let Some(t) = self.gateway_stop.lock().unwrap().take() {
            t.cancel();
        }
        let task = self.gateway_task.lock().unwrap().take();
        self.update(|s| {
            s.gateway_ticket = None;
            s.gateway_target = None;
        });
        // Abort before awaiting: even cancellation of this replacement cannot
        // detach the old gateway while it holds endpoint/session resources.
        if let Some(task) = task {
            task.abort();
            let _ = task.await;
        }
    }

    /// One HTTP request over Iroh to the currently connected hub.
    pub async fn http(&self, call: IrohHttpCall) -> Result<IrohHttpResult, String> {
        let node = self.ensure_node().await?;
        let ticket = self
            .ticket
            .lock()
            .unwrap()
            .clone()
            .ok_or("not connected to a hub over Iroh yet")?;
        let mode = *self.mode.lock().unwrap();
        // A caller-supplied timeout wins; otherwise the ledger endpoints get a longer budget.
        let timeout_override = call.timeout_sec;
        let req = self.build_request(call);
        let timeout = if timeout_override > 0 {
            timeout_override
        } else {
            call_timeout(&req)
        };
        let r = self.roundtrip(&node, &ticket, &req, mode, timeout).await?;
        self.update(|s| {
            s.last_latency_ms = Some(r.elapsed_ms);
            if r.status == 502 || r.status == 503 {
                s.last_error = Some(format!("hub returned HTTP {}", r.status));
            }
        });
        Ok(r.into())
    }

    /// Probe a ticket without opening the tunnel (used by the UI before connecting).
    pub async fn probe(&self, ticket_str: &str) -> Result<MeshStatus, String> {
        let ticket = parse_ticket(ticket_str).map_err(|e| e.to_string())?;
        let node = self.ensure_node().await?;
        for mode in [WireMode::Lafto, WireMode::Dumbpipe] {
            if let Ok(h) = self
                .roundtrip(&node, &ticket, &IrohHttpRequest::get("/health"), mode, 12)
                .await
            {
                let red = redact(&ticket.to_string());
                let relays = relay_urls(&ticket);
                self.update(|s| {
                    s.online = true;
                    s.ticket_redacted = Some(red);
                    s.relay_urls = relays;
                    s.mode = Some(format!("{mode:?}").to_lowercase());
                    s.last_latency_ms = Some(h.elapsed_ms);
                    s.last_error = None;
                });
                return Ok(self.status());
            }
        }
        self.update(|s| {
            s.online = false;
            s.last_error =
                Some("hub did not answer /health over Iroh (is the gateway running?)".into());
        });
        Err(self.status().last_error.clone().unwrap_or_default())
    }

    fn build_request(&self, call: IrohHttpCall) -> IrohHttpRequest {
        let mut req = IrohHttpRequest::new(call.method.to_uppercase(), call.target);
        for (k, v) in call.headers {
            if k.eq_ignore_ascii_case("content-length")
                || k.eq_ignore_ascii_case("host")
                || k.eq_ignore_ascii_case("connection")
            {
                continue;
            }
            req = req.header(k, v);
        }
        if let Some(b) = call.body {
            req.body = b.into_bytes();
        }
        if let Some(t) = call.bearer {
            req = req.bearer(&t);
        }
        req
    }

    async fn roundtrip(
        &self,
        node: &MeshNode,
        ticket: &iroh_tickets::endpoint::EndpointTicket,
        req: &IrohHttpRequest,
        mode: WireMode,
        timeout: u64,
    ) -> Result<IrohHttpResponse, String> {
        let ep = node.endpoint().clone();
        let t = ticket.clone();
        let r = req.clone();
        self.run(async move { http_request(&ep, &t, &r, mode, Duration::from_secs(timeout)).await })
            .await
    }

    /// Run a future on the dedicated mesh runtime; the join handle is awaited from whichever
    /// runtime the caller (Tauri) is on.
    async fn run<F, T>(&self, fut: F) -> Result<T, String>
    where
        F: std::future::Future<Output = Result<T, MeshError>> + Send + 'static,
        T: Send + 'static,
    {
        let task = self.runtime.handle().spawn(fut);
        // Dropping a JoinHandle alone detaches it. Frontend cancellation must
        // stop the request/init work instead of leaving it to its full timeout.
        let _abort_on_drop = AbortOnDrop(task.abort_handle());
        task.await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())
    }
}

struct AbortOnDrop(tokio::task::AbortHandle);
impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn call_timeout(req: &IrohHttpRequest) -> u64 {
    // /public/ledger and /public/submissions can be slow on a big ledger
    if req.target.starts_with("/public/ledger") {
        90
    } else {
        45
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_releases_tunnel_task_before_reconnect() {
        stop_releases_task_before_replacement(false);
    }

    #[test]
    fn replacement_releases_gateway_task() {
        stop_releases_task_before_replacement(true);
    }

    fn stop_releases_task_before_replacement(gateway: bool) {
        let dir = tempfile::tempdir().unwrap();
        let svc = MeshService::new(dir.path().join("id.key")).unwrap();
        let caller = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let ready = std::sync::Arc::new(tokio::sync::Notify::new());
        let dropped = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        struct Released(std::sync::Arc<std::sync::atomic::AtomicBool>);
        impl Drop for Released {
            fn drop(&mut self) {
                self.0.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }
        let ready2 = ready.clone();
        let dropped2 = dropped.clone();
        let task = svc.runtime.spawn(async move {
            let _guard = Released(dropped2);
            ready2.notify_one();
            std::future::pending::<()>().await;
        });
        let attempt = CancellationToken::new();
        let (stop, retained_task) = if gateway {
            (&svc.gateway_stop, &svc.gateway_task)
        } else {
            (&svc.tunnel_stop, &svc.tunnel_task)
        };
        *stop.lock().unwrap() = Some(attempt.clone());
        *retained_task.lock().unwrap() = Some(task);
        svc.update(|s| {
            s.connected = true;
            s.online = true;
            s.gateway_ticket = Some("fixture".into());
            s.gateway_target = Some("127.0.0.1:1".into());
        });
        caller.block_on(async {
            ready.notified().await;
            if gateway {
                svc.stop_gateway_task().await;
            } else {
                svc.stop_tunnel();
                svc.wait_tunnel_closed().await;
            }
        });
        assert!(attempt.is_cancelled());
        assert!(dropped.load(std::sync::atomic::Ordering::SeqCst));
        if gateway {
            assert!(svc.status().gateway_ticket.is_none());
            assert!(svc.status().gateway_target.is_none());
        } else {
            assert!(!svc.status().connected && !svc.status().online);
        }
        assert!(retained_task.lock().unwrap().is_none());
    }

    #[test]
    fn cancelled_frontend_request_stops_mesh_task() {
        let dir = tempfile::tempdir().unwrap();
        let svc = MeshService::new(dir.path().join("id.key")).unwrap();
        let caller = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let ready = std::sync::Arc::new(tokio::sync::Notify::new());
        let dropped = std::sync::Arc::new(tokio::sync::Notify::new());
        struct SignalDrop(std::sync::Arc<tokio::sync::Notify>);
        impl Drop for SignalDrop {
            fn drop(&mut self) {
                self.0.notify_one();
            }
        }
        caller.block_on(async {
            {
                let ready2 = ready.clone();
                let dropped2 = dropped.clone();
                let pending = svc.run(async move {
                    let _guard = SignalDrop(dropped2);
                    ready2.notify_one();
                    std::future::pending::<Result<(), MeshError>>().await
                });
                tokio::pin!(pending);
                tokio::select! {
                    _ = ready.notified() => {},
                    _ = &mut pending => panic!("pending fixture finished"),
                }
            }
            tokio::time::timeout(Duration::from_secs(1), dropped.notified())
                .await
                .expect("mesh task must stop when caller drops");
        });
        assert!(
            !dir.path().join("id.key").exists(),
            "test must not initialize an endpoint or identity"
        );
    }

    #[test]
    fn builds_request_without_hop_by_hop_headers() {
        let dir = tempfile::tempdir().unwrap();
        let svc = MeshService::new(dir.path().join("id.key")).unwrap();
        let call = IrohHttpCall {
            method: "post".into(),
            target: "/public/register".into(),
            headers: vec![
                ("host".into(), "evil".into()),
                ("content-type".into(), "application/json".into()),
                ("content-length".into(), "999".into()),
            ],
            body: Some("{\"handle\":\"a\"}".into()),
            bearer: Some("lafto_x".into()),
            timeout_sec: 5,
        };
        let req = svc.build_request(call);
        let names: Vec<&str> = req.headers.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(names, vec!["content-type", "authorization"]);
        assert_eq!(req.method, "POST");
        assert_eq!(String::from_utf8_lossy(&req.body), "{\"handle\":\"a\"}");
    }
}
