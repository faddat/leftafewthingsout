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

use std::fmt;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use iroh_mesh::http::{http_request, IrohHttpRequest, IrohHttpResponse, WireMode};
use iroh_mesh::node::{load_or_create_secret, MeshNode, TransportDiagnostics, TransportKind};
use iroh_mesh::ticket::{parse_ticket, redact, relay_urls};
use iroh_mesh::tunnel::{
    serve_gateway, TcpTunnel, TunnelDiagnosticsHandle, DEFAULT_HUB_TARGET, DEFAULT_TUNNEL_BIND,
};
use iroh_mesh::MeshError;
use serde::Serializer;
use tokio_util::sync::CancellationToken;

fn lock_or_recover<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn is_base32_body(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| matches!(b, b'a'..=b'z' | b'2'..=b'7'))
}

fn redact_ticket_value(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with("endpoint") && trimmed.contains('…') && trimmed.len() <= 32 {
        return trimmed.to_string();
    }
    if let Some(body) = trimmed.strip_prefix("endpoint") {
        if trimmed.len() >= 36 && is_base32_body(body) {
            return redact(trimmed);
        }
    }
    "[redacted]".to_string()
}

fn is_secret_token(tok: &str) -> bool {
    let lower = tok.to_ascii_lowercase();
    (lower.starts_with("lafto_") && tok.len() >= 10)
        || (lower.starts_with("sk-") && tok.len() >= 8)
        || (lower.starts_with("sk_") && tok.len() >= 8)
        || (lower.starts_with("ghp_") && tok.len() >= 10)
        || (lower.starts_with("gho_") && tok.len() >= 10)
        || (lower.starts_with("glpat-") && tok.len() >= 10)
        || (lower.starts_with("xoxb-") && tok.len() >= 10)
        || (lower.starts_with("xoxp-") && tok.len() >= 10)
}

fn is_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')
}

fn is_sensitive_kv_key(key: &str) -> bool {
    matches!(
        key.to_ascii_lowercase().as_str(),
        "token" | "api_key" | "apikey" | "secret" | "ticket" | "authorization" | "bearer"
    )
}

fn is_sensitive_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "authorization"
            | "proxy-authorization"
            | "cookie"
            | "set-cookie"
            | "x-api-key"
            | "api-key"
            | "x-auth-token"
    )
}

/// Redact raw Iroh tickets, bearer credentials, API keys, and sensitive `key=value` tokens
/// from free-form text (errors, targets, debug strings) without panicking on UTF-8 boundaries.
fn sanitize_error_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut iter = text.char_indices().peekable();
    let mut expect_bearer_secret = false;
    let mut expect_kv_secret = false;

    while let Some(&(start, ch)) = iter.peek() {
        if is_token_char(ch) {
            let mut end = start + ch.len_utf8();
            iter.next();
            while let Some(&(idx, next_ch)) = iter.peek() {
                if is_token_char(next_ch) {
                    end = idx + next_ch.len_utf8();
                    iter.next();
                } else {
                    break;
                }
            }
            let tok = &text[start..end];
            if expect_bearer_secret || expect_kv_secret {
                if let Some(body) = tok.strip_prefix("endpoint") {
                    if tok.len() >= 36 && is_base32_body(body) {
                        out.push_str(&redact(tok));
                    } else {
                        out.push_str("[redacted]");
                    }
                } else {
                    out.push_str("[redacted]");
                }
                expect_bearer_secret = false;
                expect_kv_secret = false;
            } else if let Some(body) = tok.strip_prefix("endpoint") {
                if tok.len() >= 36 && is_base32_body(body) {
                    out.push_str(&redact(tok));
                } else {
                    out.push_str(tok);
                }
            } else if let Some(body) = tok.strip_prefix("node") {
                if tok.len() >= 36 && is_base32_body(body) {
                    out.push_str("[redacted-ticket]");
                } else {
                    out.push_str(tok);
                }
            } else if is_secret_token(tok) {
                out.push_str("[redacted]");
            } else {
                out.push_str(tok);
                if tok.eq_ignore_ascii_case("bearer") {
                    expect_bearer_secret = true;
                } else if is_sensitive_kv_key(tok) {
                    if let Some(&(_, '=')) = iter.peek() {
                        expect_kv_secret = true;
                    }
                }
            }
        } else {
            iter.next();
            out.push(ch);
            if !ch.is_whitespace() {
                expect_bearer_secret = false;
            }
            if ch != '=' {
                expect_kv_secret = false;
            }
        }
    }
    out
}

fn serialize_redacted_opt_ticket<S>(
    value: &Option<String>,
    serializer: S,
) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    match value {
        Some(raw) => serializer.serialize_some(&redact_ticket_value(raw)),
        None => serializer.serialize_none(),
    }
}

fn serialize_sanitized_opt_text<S>(
    value: &Option<String>,
    serializer: S,
) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    match value {
        Some(raw) => serializer.serialize_some(&sanitize_error_text(raw)),
        None => serializer.serialize_none(),
    }
}

fn has_observed_transport(diag: &TransportDiagnostics) -> bool {
    diag.transport != TransportKind::Unknown
        || diag.rtt_ms.is_some()
        || diag.remote_addr.is_some()
}

fn merge_transport_diagnostics(
    fallback: Option<&TransportDiagnostics>,
    live: Option<TransportDiagnostics>,
) -> Option<TransportDiagnostics> {
    match (fallback, live) {
        (None, None) => None,
        (Some(fb), None) => Some(fb.clone()),
        (None, Some(live)) => Some(live),
        (Some(fb), Some(mut live)) => {
            if has_observed_transport(&live) {
                if live.remote_id.is_none() {
                    live.remote_id = fb.remote_id.clone();
                }
                Some(live)
            } else {
                let mut merged = fb.clone();
                if merged.remote_id.is_none() {
                    merged.remote_id = live.remote_id;
                }
                merged.reconnect_count = merged.reconnect_count.max(live.reconnect_count);
                Some(merged)
            }
        }
    }
}

#[derive(Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MeshStatus {
    pub node_id: Option<String>,
    pub relay_urls: Vec<String>,
    pub online: bool,
    pub connected: bool,
    #[serde(serialize_with = "serialize_redacted_opt_ticket")]
    pub ticket_redacted: Option<String>,
    pub mode: Option<String>,
    pub tunnel_local: Option<String>,
    #[serde(serialize_with = "serialize_redacted_opt_ticket")]
    pub gateway_ticket: Option<String>,
    pub gateway_target: Option<String>,
    pub last_latency_ms: Option<u64>,
    #[serde(serialize_with = "serialize_sanitized_opt_text")]
    pub last_error: Option<String>,
    /// Live (or last-observed) Iroh transport diagnostics: direct UDP vs relay,
    /// RTT in milliseconds, selected remote address, remote endpoint ID, and
    /// cumulative tunnel reconnect count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport_diagnostics: Option<TransportDiagnostics>,
}

impl MeshStatus {
    /// Return live/recorded transport diagnostics, falling back to a disconnected
    /// [`TransportDiagnostics`] snapshot when none have been observed yet.
    pub fn transport_diagnostics_or_default(&self) -> TransportDiagnostics {
        self.transport_diagnostics.clone().unwrap_or_default()
    }
}

impl fmt::Debug for MeshStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted_ticket = self.ticket_redacted.as_deref().map(redact_ticket_value);
        let redacted_gateway = self.gateway_ticket.as_deref().map(redact_ticket_value);
        let sanitized_error = self.last_error.as_deref().map(sanitize_error_text);
        f.debug_struct("MeshStatus")
            .field("node_id", &self.node_id)
            .field("relay_urls", &self.relay_urls)
            .field("online", &self.online)
            .field("connected", &self.connected)
            .field("ticket_redacted", &redacted_ticket)
            .field("mode", &self.mode)
            .field("tunnel_local", &self.tunnel_local)
            .field("gateway_ticket", &redacted_gateway)
            .field("gateway_target", &self.gateway_target)
            .field("last_latency_ms", &self.last_latency_ms)
            .field("last_error", &sanitized_error)
            .field("transport_diagnostics", &self.transport_diagnostics)
            .finish()
    }
}

/// JSON-friendly request for the Tauri command (body as text / JSON, not base64).
#[derive(Clone, serde::Deserialize)]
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

impl fmt::Debug for IrohHttpCall {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let safe_headers: Vec<(&str, String)> = self
            .headers
            .iter()
            .map(|(k, v)| {
                if is_sensitive_header(k) {
                    (k.as_str(), "[redacted]".to_string())
                } else {
                    (k.as_str(), sanitize_error_text(v))
                }
            })
            .collect();
        let body_summary = self.body.as_ref().map(|b| format!("<{} bytes>", b.len()));
        let bearer_summary = self.bearer.as_ref().map(|_| "[redacted]");
        f.debug_struct("IrohHttpCall")
            .field("method", &self.method)
            .field("target", &sanitize_error_text(&self.target))
            .field("headers", &safe_headers)
            .field("body", &body_summary)
            .field("bearer", &bearer_summary)
            .field("timeout_sec", &self.timeout_sec)
            .finish()
    }
}

fn default_timeout() -> u64 {
    45
}

#[derive(Clone, serde::Serialize)]
pub struct IrohHttpResult {
    pub status: u16,
    pub reason: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
    pub alpn: String,
    pub elapsed_ms: u64,
}

impl fmt::Debug for IrohHttpResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let safe_headers: Vec<(&str, String)> = self
            .headers
            .iter()
            .map(|(k, v)| {
                if is_sensitive_header(k) {
                    (k.as_str(), "[redacted]".to_string())
                } else {
                    (k.as_str(), sanitize_error_text(v))
                }
            })
            .collect();
        let body_summary = format!("<{} bytes>", self.body.len());
        f.debug_struct("IrohHttpResult")
            .field("status", &self.status)
            .field("reason", &self.reason)
            .field("headers", &safe_headers)
            .field("body", &body_summary)
            .field("alpn", &self.alpn)
            .field("elapsed_ms", &self.elapsed_ms)
            .finish()
    }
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
    tunnel_diagnostics: Mutex<Option<TunnelDiagnosticsHandle>>,
    connection_action: tokio::sync::Mutex<()>,
    gateway_stop: Mutex<Option<CancellationToken>>,
    gateway_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    gateway_action: tokio::sync::Mutex<()>,
    status: Mutex<MeshStatus>,
    identity_path: PathBuf,
}

impl fmt::Debug for MeshService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let has_ticket = lock_or_recover(&self.ticket).is_some();
        let mode = *lock_or_recover(&self.mode);
        let status = self.status();
        f.debug_struct("MeshService")
            .field("node_initialized", &self.node.initialized())
            .field("has_ticket", &has_ticket)
            .field("mode", &mode)
            .field("status", &status)
            .field("identity_path", &self.identity_path)
            .finish()
    }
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
            tunnel_diagnostics: Mutex::new(None),
            connection_action: tokio::sync::Mutex::new(()),
            gateway_stop: Mutex::new(None),
            gateway_task: Mutex::new(None),
            gateway_action: tokio::sync::Mutex::new(()),
            status: Mutex::new(MeshStatus::default()),
            identity_path,
        })
    }

    pub fn status(&self) -> MeshStatus {
        let live = lock_or_recover(&self.tunnel_diagnostics)
            .as_ref()
            .map(TunnelDiagnosticsHandle::snapshot);
        let mut status = lock_or_recover(&self.status).clone();
        status.transport_diagnostics =
            merge_transport_diagnostics(status.transport_diagnostics.as_ref(), live);
        status
    }

    /// Return the current live (or disconnected fallback) transport diagnostics snapshot.
    pub fn transport_diagnostics(&self) -> TransportDiagnostics {
        self.status().transport_diagnostics_or_default()
    }

    fn update(&self, f: impl FnOnce(&mut MeshStatus)) {
        let mut s = lock_or_recover(&self.status);
        f(&mut s);
    }

    async fn remote_diagnostics(
        &self,
        node: &MeshNode,
        ticket: &iroh_tickets::endpoint::EndpointTicket,
        reconnect_count: u64,
    ) -> TransportDiagnostics {
        let node = node.clone();
        let remote_id = ticket.endpoint_addr().id;
        self.run(async move { Ok(node.remote_diagnostics(remote_id, reconnect_count).await) })
            .await
            .unwrap_or_else(|_| TransportDiagnostics::disconnected(Some(remote_id), reconnect_count))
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
        *lock_or_recover(&self.tunnel_stop) = Some(attempt.clone());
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
                let sanitized = sanitize_error_text(&e);
                self.stop_tunnel();
                self.update(|s| {
                    s.connected = false;
                    s.last_error = Some(sanitized.clone());
                });
                Err(sanitized)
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
        let (tunnel, local, diagnostics) = self
            .run(async move {
                let tunnel = TcpTunnel::bind(ep, &t, &bind2, resolved).await?;
                let local = tunnel.local_addr()?;
                let diagnostics = tunnel.diagnostics_handle();
                Ok::<_, MeshError>((tunnel, local, diagnostics))
            })
            .await?;
        let t = attempt;
        let task = self.runtime.spawn(async move {
            if let Err(e) = tunnel.serve(t).await {
                tracing::warn!("iroh tunnel ended: {e}");
            }
        });
        *lock_or_recover(&self.tunnel_task) = Some(task);
        *lock_or_recover(&self.tunnel_diagnostics) = Some(diagnostics.clone());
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
        let observed_diag = self
            .remote_diagnostics(&node, &ticket, diagnostics.reconnect_count())
            .await;
        // Serialize the final connected-state publication with synchronous Stop.
        let control = lock_or_recover(&self.tunnel_stop);
        if control.as_ref().is_none_or(CancellationToken::is_cancelled) {
            return Err("Iroh connection cancelled".into());
        }
        *lock_or_recover(&self.ticket) = Some(ticket.clone());
        *lock_or_recover(&self.mode) = resolved;
        let red = redact(&ticket.to_string());
        let relays = relay_urls(&ticket);
        let mode_name = format!("{resolved:?}").to_lowercase();
        let initial_transport =
            merge_transport_diagnostics(Some(&observed_diag), Some(diagnostics.snapshot()));
        self.update(|s| {
            s.connected = true;
            s.ticket_redacted = Some(red);
            s.relay_urls = relays;
            s.mode = Some(mode_name);
            s.tunnel_local = Some(local.to_string());
            s.transport_diagnostics = initial_transport;
            match &health {
                Ok(h) => {
                    s.online = true;
                    s.last_latency_ms = Some(h.elapsed_ms);
                    s.last_error = None;
                }
                Err(e) => {
                    s.online = false;
                    s.last_error = Some(sanitize_error_text(&format!(
                        "tunnel open but hub /health failed: {e}"
                    )));
                }
            }
        });
        drop(control);
        Ok(self.status())
    }

    pub fn stop_tunnel(&self) {
        let mut control = lock_or_recover(&self.tunnel_stop);
        if let Some(t) = control.take() {
            t.cancel();
        }
        if let Some(task) = lock_or_recover(&self.tunnel_task).as_ref() {
            task.abort();
        }
        *lock_or_recover(&self.tunnel_diagnostics) = None;
        *lock_or_recover(&self.ticket) = None;
        self.update(|s| {
            s.connected = false;
            s.online = false;
            s.tunnel_local = None;
            s.transport_diagnostics = None;
        });
    }

    async fn wait_tunnel_closed(&self) {
        let task = lock_or_recover(&self.tunnel_task).take();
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
                let sanitized = sanitize_error_text(&e);
                self.update(|s| s.last_error = Some(sanitized.clone()));
                Err(sanitized)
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
        *lock_or_recover(&self.gateway_task) = Some(task);
        *lock_or_recover(&self.gateway_stop) = Some(token);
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
        if let Some(t) = lock_or_recover(&self.gateway_stop).take() {
            t.cancel();
        }
        let task = lock_or_recover(&self.gateway_task).take();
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
        let ticket = lock_or_recover(&self.ticket)
            .clone()
            .ok_or("not connected to a hub over Iroh yet")?;
        let mode = *lock_or_recover(&self.mode);
        // A caller-supplied timeout wins; otherwise the ledger endpoints get a longer budget.
        let timeout_override = call.timeout_sec;
        let req = self.build_request(call);
        let timeout = if timeout_override > 0 {
            timeout_override
        } else {
            call_timeout(&req)
        };
        let r = self.roundtrip(&node, &ticket, &req, mode, timeout).await?;
        let reconnect_count = lock_or_recover(&self.tunnel_diagnostics)
            .as_ref()
            .map(TunnelDiagnosticsHandle::reconnect_count)
            .unwrap_or(0);
        let observed = self
            .remote_diagnostics(&node, &ticket, reconnect_count)
            .await;
        self.update(|s| {
            s.last_latency_ms = Some(r.elapsed_ms);
            if has_observed_transport(&observed) || s.transport_diagnostics.is_none() {
                s.transport_diagnostics = Some(observed);
            }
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
                let diag = self.remote_diagnostics(&node, &ticket, 0).await;
                self.update(|s| {
                    s.online = true;
                    s.ticket_redacted = Some(red);
                    s.relay_urls = relays;
                    s.mode = Some(format!("{mode:?}").to_lowercase());
                    s.last_latency_ms = Some(h.elapsed_ms);
                    s.last_error = None;
                    s.transport_diagnostics = Some(diag);
                });
                return Ok(self.status());
            }
        }
        let remote_id = ticket.endpoint_addr().id;
        self.update(|s| {
            s.online = false;
            s.transport_diagnostics = Some(TransportDiagnostics::disconnected(Some(remote_id), 0));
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

    #[test]
    fn transport_diagnostics_default_and_legacy_json_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let svc = MeshService::new(dir.path().join("id.key")).unwrap();

        let status = svc.status();
        assert!(status.transport_diagnostics.is_none());
        let fallback = svc.transport_diagnostics();
        assert_eq!(fallback.transport, TransportKind::Unknown);
        assert!(!fallback.is_direct);
        assert!(!fallback.is_relay);
        assert_eq!(fallback.rtt_ms, None);
        assert_eq!(fallback.remote_addr, None);
        assert_eq!(fallback.remote_id, None);
        assert_eq!(fallback.reconnect_count, 0);

        // When unset, transport_diagnostics is omitted so fallback consumers work cleanly.
        let serialized = serde_json::to_value(&status).unwrap();
        assert!(serialized.get("transport_diagnostics").is_none());

        // Legacy snapshots without transport_diagnostics deserialize cleanly and fall back.
        let legacy_json = r#"{
            "node_id": null,
            "relay_urls": [],
            "online": false,
            "connected": false,
            "ticket_redacted": null,
            "mode": null,
            "tunnel_local": null,
            "gateway_ticket": null,
            "gateway_target": null,
            "last_latency_ms": null,
            "last_error": null
        }"#;
        let parsed: MeshStatus = serde_json::from_str(legacy_json).unwrap();
        assert!(parsed.transport_diagnostics.is_none());
        assert_eq!(
            parsed.transport_diagnostics_or_default(),
            TransportDiagnostics::default()
        );
    }

    #[test]
    fn transport_diagnostics_serialization_direct_and_relay() {
        let direct = TransportDiagnostics {
            transport: TransportKind::Direct,
            is_direct: true,
            is_relay: false,
            rtt_ms: Some(14),
            remote_addr: Some("203.0.113.10:41234".into()),
            remote_id: Some("a".repeat(64)),
            reconnect_count: 2,
        };
        let status = MeshStatus {
            connected: true,
            online: true,
            transport_diagnostics: Some(direct.clone()),
            ..MeshStatus::default()
        };
        let val = serde_json::to_value(&status).unwrap();
        let td = val.get("transport_diagnostics").expect("transport_diagnostics present");
        assert_eq!(td["transport"], "direct");
        assert_eq!(td["is_direct"], true);
        assert_eq!(td["is_relay"], false);
        assert_eq!(td["rtt_ms"], 14);
        assert_eq!(td["remote_addr"], "203.0.113.10:41234");
        assert_eq!(td["reconnect_count"], 2);
        let roundtrip: MeshStatus = serde_json::from_value(val).unwrap();
        assert_eq!(roundtrip.transport_diagnostics, Some(direct));

        let relay = TransportDiagnostics {
            transport: TransportKind::Relay,
            is_direct: false,
            is_relay: true,
            rtt_ms: Some(89),
            remote_addr: Some("relay:https://relay.example/".into()),
            remote_id: Some("b".repeat(64)),
            reconnect_count: 5,
        };
        let relay_status = MeshStatus {
            connected: true,
            online: true,
            transport_diagnostics: Some(relay.clone()),
            ..MeshStatus::default()
        };
        let relay_val = serde_json::to_value(&relay_status).unwrap();
        let relay_td = relay_val
            .get("transport_diagnostics")
            .expect("transport_diagnostics present");
        assert_eq!(relay_td["transport"], "relay");
        assert_eq!(relay_td["is_direct"], false);
        assert_eq!(relay_td["is_relay"], true);
        assert_eq!(relay_td["rtt_ms"], 89);
        assert_eq!(relay_td["remote_addr"], "relay:https://relay.example/");
        assert_eq!(relay_td["reconnect_count"], 5);
        let relay_roundtrip: MeshStatus = serde_json::from_value(relay_val).unwrap();
        assert_eq!(relay_roundtrip.transport_diagnostics, Some(relay));
    }

    #[test]
    fn merge_transport_diagnostics_prefers_live_and_preserves_fallback() {
        let fb = TransportDiagnostics {
            transport: TransportKind::Relay,
            is_direct: false,
            is_relay: true,
            rtt_ms: None,
            remote_addr: Some("relay:https://relay.example/".into()),
            remote_id: Some("c".repeat(64)),
            reconnect_count: 1,
        };
        // No live tunnel snapshot yet -> keep fallback.
        assert_eq!(
            merge_transport_diagnostics(Some(&fb), None),
            Some(fb.clone())
        );

        // Live tunnel still in initial Unknown state, but reconnect_count increased -> preserve
        // fallback path info while surfacing updated reconnect_count.
        let initial_live = TransportDiagnostics {
            transport: TransportKind::Unknown,
            is_direct: false,
            is_relay: false,
            rtt_ms: None,
            remote_addr: None,
            remote_id: Some("c".repeat(64)),
            reconnect_count: 3,
        };
        let merged_initial =
            merge_transport_diagnostics(Some(&fb), Some(initial_live)).unwrap();
        assert_eq!(merged_initial.transport, TransportKind::Relay);
        assert!(merged_initial.is_relay);
        assert_eq!(merged_initial.reconnect_count, 3);

        // Live tunnel upgrades to direct UDP with measured RTT -> live snapshot wins.
        let live_direct = TransportDiagnostics {
            transport: TransportKind::Direct,
            is_direct: true,
            is_relay: false,
            rtt_ms: Some(9),
            remote_addr: Some("198.51.100.7:50000".into()),
            remote_id: None,
            reconnect_count: 3,
        };
        let merged_live = merge_transport_diagnostics(Some(&fb), Some(live_direct)).unwrap();
        assert_eq!(merged_live.transport, TransportKind::Direct);
        assert!(merged_live.is_direct);
        assert_eq!(merged_live.rtt_ms, Some(9));
        assert_eq!(
            merged_live.remote_addr.as_deref(),
            Some("198.51.100.7:50000")
        );
        assert_eq!(merged_live.remote_id, fb.remote_id);
        assert_eq!(merged_live.reconnect_count, 3);
    }

    #[test]
    fn debug_and_status_snapshots_redact_tickets_and_secrets() {
        let ephemeral = load_or_create_secret(None).unwrap();
        let addr: std::net::SocketAddr = "127.0.0.1:41234".parse().unwrap();
        let ticket = iroh_mesh::ticket::loopback_ticket(ephemeral.public(), addr);
        let raw_ticket = ticket.to_string();
        let expected_redacted = redact(&raw_ticket);
        let bearer_secret = "lafto_super_secret_token_987654321";
        let api_key_secret = concat!("sk-or-v1-", "neverleakthiskey12345");
        let query_secret = "my_private_query_secret_value";

        let status = MeshStatus {
            node_id: Some("node-id-public".into()),
            relay_urls: vec!["https://relay.example/".into()],
            online: true,
            connected: true,
            ticket_redacted: Some(raw_ticket.clone()),
            mode: Some("lafto".into()),
            tunnel_local: Some("127.0.0.1:17420".into()),
            gateway_ticket: Some(raw_ticket.clone()),
            gateway_target: Some("127.0.0.1:7420".into()),
            last_latency_ms: Some(11),
            last_error: Some(format!(
                "connect failed for {raw_ticket} with Bearer {bearer_secret} and {api_key_secret} token={query_secret}"
            )),
            transport_diagnostics: Some(TransportDiagnostics {
                transport: TransportKind::Direct,
                is_direct: true,
                is_relay: false,
                rtt_ms: Some(11),
                remote_addr: Some("127.0.0.1:41234".into()),
                remote_id: Some(data_encoding::HEXLOWER.encode(ephemeral.public().as_bytes())),
                reconnect_count: 1,
            }),
        };

        let debug_out = format!("{status:?}");
        assert!(!debug_out.contains(&raw_ticket), "Debug leaked raw ticket");
        assert!(!debug_out.contains(bearer_secret), "Debug leaked bearer secret");
        assert!(!debug_out.contains(api_key_secret), "Debug leaked API key");
        assert!(!debug_out.contains(query_secret), "Debug leaked query token");
        assert!(debug_out.contains(&expected_redacted));

        let json_out = serde_json::to_string(&status).unwrap();
        assert!(!json_out.contains(&raw_ticket), "JSON snapshot leaked raw ticket");
        assert!(!json_out.contains(bearer_secret), "JSON snapshot leaked bearer secret");
        assert!(!json_out.contains(api_key_secret), "JSON snapshot leaked API key");
        assert!(!json_out.contains(query_secret), "JSON snapshot leaked query token");
        assert!(json_out.contains(&expected_redacted));

        // Verify IrohHttpCall Debug redacts bearer, sensitive headers, body, and target ticket.
        let call = IrohHttpCall {
            method: "POST".into(),
            target: format!("/public/connect?ticket={raw_ticket}"),
            headers: vec![
                ("Authorization".into(), format!("Bearer {bearer_secret}")),
                ("X-Api-Key".into(), api_key_secret.into()),
                ("Content-Type".into(), "application/json".into()),
            ],
            body: Some(format!("{{\"secret\":\"{api_key_secret}\"}}")),
            bearer: Some(bearer_secret.into()),
            timeout_sec: 15,
        };
        let call_debug = format!("{call:?}");
        assert!(!call_debug.contains(&raw_ticket), "IrohHttpCall Debug leaked raw ticket");
        assert!(!call_debug.contains(bearer_secret), "IrohHttpCall Debug leaked bearer");
        assert!(!call_debug.contains(api_key_secret), "IrohHttpCall Debug leaked api key");
        assert!(call_debug.contains("[redacted]"));

        // Verify MeshService Debug never exposes its stored EndpointTicket.
        let dir = tempfile::tempdir().unwrap();
        let svc = MeshService::new(dir.path().join("id.key")).unwrap();
        *lock_or_recover(&svc.ticket) = Some(ticket);
        svc.update(|s| {
            s.gateway_ticket = Some(raw_ticket.clone());
            s.ticket_redacted = Some(expected_redacted.clone());
        });
        let svc_debug = format!("{svc:?}");
        assert!(!svc_debug.contains(&raw_ticket), "MeshService Debug leaked raw ticket");
        assert!(svc_debug.contains(&expected_redacted));
    }

    #[test]
    fn poisoned_mutex_recovers_without_panicking() {
        let dir = tempfile::tempdir().unwrap();
        let svc = std::sync::Arc::new(MeshService::new(dir.path().join("id.key")).unwrap());
        let svc_clone = svc.clone();
        let _ = std::thread::spawn(move || {
            let _guard = svc_clone.status.lock().unwrap();
            panic!("intentional poison for recovery test");
        })
        .join();
        assert!(svc.status.lock().is_err(), "status mutex should be poisoned");

        // All public accessors/mutators recover cleanly without panicking.
        svc.update(|s| {
            s.connected = true;
            s.online = true;
        });
        assert!(svc.status().connected);
        assert_eq!(svc.transport_diagnostics().transport, TransportKind::Unknown);
        svc.stop_tunnel();
        assert!(!svc.status().connected);
        assert!(!svc.status().online);
    }
}
