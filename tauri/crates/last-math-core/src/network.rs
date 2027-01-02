//! Shared hub and Iroh application actions. No GUI types, rendering, or event-loop assumptions.
#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

use crate::{
    hunter,
    mesh::{IrohHttpCall, IrohHttpResult, MeshStatus},
    state::{AppState, HubConfig, TUNNEL_BASE},
    swarm::{self, Invite, PublicNodeClient},
};
use std::{
    collections::{BTreeSet, HashMap},
    fmt,
    path::PathBuf,
    sync::{Mutex, OnceLock, Weak},
    time::Duration,
};

pub use iroh_mesh::{TransportDiagnostics, TransportKind, REQUEST_ID_HEADER};

/// Versioned discovery location. Only this reviewed asset digest is accepted.
pub const PUBLIC_TICKET_URL: &str =
    "https://github.com/faddat/leftafewthingsout/releases/download/public-iroh-v2/public.ticket";
const PUBLIC_TICKET_SHA256: &str =
    "8795914c71b5d7d624e651701e29b282ae523d06ff81b1095f1a26b155e83f2a";
const PUBLIC_TICKET_MAX_BYTES: usize = 8192;
const HUB_HEALTH_TIMEOUT: Duration = Duration::from_secs(12);
const HUB_HEALTH_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_HUB_HEALTH_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub enum PublicJoinStatus {
    #[default]
    Idle,
    Connecting,
    Joined,
    Failed(String),
}

fn public_joins() -> &'static Mutex<HashMap<PathBuf, PublicJoinStatus>> {
    static JOINS: OnceLock<Mutex<HashMap<PathBuf, PublicJoinStatus>>> = OnceLock::new();
    JOINS.get_or_init(Default::default)
}

fn last_request_ids() -> &'static Mutex<HashMap<PathBuf, String>> {
    static IDS: OnceLock<Mutex<HashMap<PathBuf, String>>> = OnceLock::new();
    IDS.get_or_init(Default::default)
}

fn transport_diagnostics_store() -> &'static Mutex<HashMap<PathBuf, TransportDiagnostics>> {
    static DIAGS: OnceLock<Mutex<HashMap<PathBuf, TransportDiagnostics>>> = OnceLock::new();
    DIAGS.get_or_init(Default::default)
}

/// Generate a fresh 128-bit lowercase hex `X-Request-Id` correlation token.
pub fn generate_request_id() -> String {
    iroh_mesh::http::generate_request_id()
}

/// Returns `true` when `value` is a safe, non-empty `X-Request-Id` header value.
pub fn is_valid_request_id(value: &str) -> bool {
    iroh_mesh::http::is_valid_request_id(value)
}

/// Propagate an existing valid `X-Request-Id`, or generate a new 128-bit hex ID if absent/invalid.
pub fn resolve_request_id(existing: Option<&str>) -> String {
    existing
        .map(str::trim)
        .filter(|id| is_valid_request_id(id))
        .map(str::to_owned)
        .unwrap_or_else(generate_request_id)
}

/// Attach a validated or freshly generated `X-Request-Id` header to an outbound `reqwest` request.
pub fn attach_request_id(
    request: reqwest::RequestBuilder,
    existing: Option<&str>,
) -> (reqwest::RequestBuilder, String) {
    let request_id = resolve_request_id(existing);
    (request.header(REQUEST_ID_HEADER, &request_id), request_id)
}

/// Extract a valid `X-Request-Id` value from a list of HTTP response/request header pairs.
pub fn extract_response_request_id(headers: &[(String, String)]) -> Option<String> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(REQUEST_ID_HEADER))
        .map(|(_, v)| v.trim())
        .filter(|v| is_valid_request_id(v))
        .map(str::to_owned)
}

fn extract_reqwest_request_id(headers: &reqwest::header::HeaderMap) -> Option<String> {
    headers
        .get(REQUEST_ID_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|v| is_valid_request_id(v))
        .map(str::to_owned)
}

/// Return the last outbound or server-echoed `X-Request-Id` observed for this profile.
pub fn last_request_id(state: &AppState) -> Option<String> {
    last_request_ids()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&state.data_dir)
        .cloned()
}

/// Record a validated `X-Request-Id` for status/diagnostics correlation on this profile.
pub fn record_request_id(state: &AppState, request_id: &str) {
    let trimmed = request_id.trim();
    if is_valid_request_id(trimmed) {
        last_request_ids()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(state.data_dir.clone(), trimmed.to_owned());
    }
}

/// Ensure an outbound [`IrohHttpCall`] carries a single valid `X-Request-Id` header.
///
/// Precedence: valid `existing_request_id` > valid header already present in `call.headers` >
/// freshly generated 128-bit hex ID. Returns the prepared call and the effective request ID.
pub fn prepare_mesh_http_call(
    mut call: IrohHttpCall,
    existing_request_id: Option<&str>,
) -> (IrohHttpCall, String) {
    let explicit = existing_request_id
        .map(str::trim)
        .filter(|id| is_valid_request_id(id))
        .map(str::to_owned);
    let from_headers = extract_response_request_id(&call.headers);
    let request_id = explicit
        .or(from_headers)
        .unwrap_or_else(generate_request_id);
    call.headers
        .retain(|(k, _)| !k.eq_ignore_ascii_case(REQUEST_ID_HEADER));
    call.headers
        .push((REQUEST_ID_HEADER.to_owned(), request_id.clone()));
    (call, request_id)
}

/// Execute an outbound HTTP call over the connected Iroh mesh, propagating and returning `X-Request-Id`.
pub async fn mesh_http(
    state: &AppState,
    call: IrohHttpCall,
    request_id: Option<&str>,
) -> Result<(IrohHttpResult, String), String> {
    let (prepared, outbound_id) = prepare_mesh_http_call(call, request_id);
    record_request_id(state, &outbound_id);
    if !state.mesh.status().connected {
        let err = "Not connected to a hub over Iroh yet.".to_owned();
        tracing::warn!(
            request_id = %outbound_id,
            method = %prepared.method,
            target = %prepared.target,
            "cannot send hub request over disconnected Iroh mesh"
        );
        return Err(err);
    }
    tracing::debug!(
        request_id = %outbound_id,
        method = %prepared.method,
        target = %prepared.target,
        "sending hub request over Iroh mesh"
    );
    match state.mesh.http(prepared).await {
        Ok(result) => {
            let effective_id =
                extract_response_request_id(&result.headers).unwrap_or(outbound_id);
            record_request_id(state, &effective_id);
            Ok((result, effective_id))
        }
        Err(err) => {
            tracing::warn!(
                request_id = %outbound_id,
                error = %err,
                "hub request over Iroh mesh failed"
            );
            Err(err)
        }
    }
}

fn hub_http_client() -> Result<&'static reqwest::Client, String> {
    static CLIENT: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            let builder = reqwest::Client::builder();
            #[cfg(test)]
            let builder = builder.no_proxy();
            builder
                .user_agent(concat!("last-math-hub/", env!("CARGO_PKG_VERSION")))
                .connect_timeout(HUB_HEALTH_CONNECT_TIMEOUT)
                .timeout(HUB_HEALTH_TIMEOUT)
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|e| format!("unable to initialize hub HTTP client: {e}"))
        })
        .as_ref()
        .map_err(Clone::clone)
}

/// Request `GET /health` from a hub URL while propagating and returning `X-Request-Id`.
pub async fn fetch_health_with_request_id(
    hub_url: &str,
    request_id: Option<&str>,
) -> Result<(serde_json::Value, String), String> {
    let validated = PublicNodeClient::new(hub_url)?;
    let url = format!("{}/health", validated.base());
    let client = hub_http_client()?;
    let req_id = resolve_request_id(request_id);
    tracing::debug!(request_id = %req_id, "requesting hub health");

    let operation = async {
        for attempt in 0..=1usize {
            let (request, _) = attach_request_id(client.get(&url), Some(&req_id));
            let mut response = match request.send().await {
                Ok(resp) => resp,
                Err(error) if attempt == 0 && (error.is_connect() || error.is_timeout()) => {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
                Err(error) => return Err(format!("hub unreachable: {error}")),
            };
            let status = response.status();
            if attempt == 0
                && matches!(status.as_u16(), 502..=504)
                && !response.headers().contains_key(reqwest::header::RETRY_AFTER)
            {
                drop(response);
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
            let effective_id =
                extract_reqwest_request_id(response.headers()).unwrap_or_else(|| req_id.clone());
            if response
                .content_length()
                .is_some_and(|size| size > MAX_HUB_HEALTH_BYTES as u64)
            {
                return Err("Hub response exceeds 4 MiB".into());
            }
            let mut bytes = Vec::new();
            while let Some(chunk) = response
                .chunk()
                .await
                .map_err(|_| "Unable to read hub response")?
            {
                if chunk.len() > MAX_HUB_HEALTH_BYTES.saturating_sub(bytes.len()) {
                    return Err("Hub response exceeds 4 MiB".into());
                }
                bytes.extend_from_slice(&chunk);
            }
            let parsed: serde_json::Value = serde_json::from_slice(&bytes)
                .map_err(|_| format!("Hub returned non-JSON HTTP {}", status.as_u16()))?;
            let object = parsed.as_object().ok_or_else(|| {
                format!(
                    "Hub returned a non-object JSON payload (HTTP {})",
                    status.as_u16()
                )
            })?;
            if !status.is_success()
                || object.get("ok").and_then(serde_json::Value::as_bool) == Some(false)
            {
                let message = object
                    .get("error")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("HTTP {}", status.as_u16()));
                return Err(message);
            }
            return Ok((parsed, effective_id));
        }
        Err("Hub request attempts exhausted".into())
    };

    tokio::time::timeout(HUB_HEALTH_TIMEOUT, operation)
        .await
        .map_err(|_| "Hub request exceeded 12-second deadline".to_owned())?
}

/// Record live [`TransportDiagnostics`] observed for this profile's Iroh transport.
pub fn record_transport_diagnostics(state: &AppState, diagnostics: TransportDiagnostics) {
    transport_diagnostics_store()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(state.data_dir.clone(), diagnostics);
}

/// Clear any cached [`TransportDiagnostics`] for this profile (e.g. when switching to direct HTTP).
pub fn clear_transport_diagnostics(state: &AppState) {
    transport_diagnostics_store()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&state.data_dir);
}

/// Derive best-effort [`TransportDiagnostics`] from cached [`MeshStatus`] and [`HubConfig`]
/// without performing network or disk I/O.
pub fn derive_transport_diagnostics(
    mesh: &MeshStatus,
    config: &HubConfig,
    reconnect_count: u64,
) -> TransportDiagnostics {
    let parsed_ticket = config
        .iroh_ticket
        .as_deref()
        .and_then(|raw| iroh_mesh::parse_ticket(raw).ok());
    let remote_id = parsed_ticket.as_ref().map(|t| t.endpoint_addr().id);

    if !mesh.connected {
        return TransportDiagnostics::disconnected(remote_id, reconnect_count);
    }

    let ip_addrs = parsed_ticket
        .as_ref()
        .map(iroh_mesh::ticket::ip_addrs)
        .unwrap_or_default();
    let (transport, remote_addr) = if !mesh.relay_urls.is_empty() {
        (TransportKind::Relay, mesh.relay_urls.first().cloned())
    } else if let Some(ip) = ip_addrs.first() {
        (TransportKind::Direct, Some(ip.to_string()))
    } else {
        (TransportKind::Unknown, mesh.tunnel_local.clone())
    };

    TransportDiagnostics {
        transport,
        is_direct: transport == TransportKind::Direct,
        is_relay: transport == TransportKind::Relay,
        rtt_ms: mesh.last_latency_ms,
        remote_addr,
        remote_id: remote_id.map(|id| hex::encode(id.as_bytes())),
        reconnect_count,
    }
}

/// Return the latest [`TransportDiagnostics`] for this profile without performing I/O.
pub fn transport_diagnostics(state: &AppState) -> TransportDiagnostics {
    let mesh = state.mesh.status();
    let config = state.hub_config();
    if let Some(mut stored) = transport_diagnostics_store()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&state.data_dir)
        .cloned()
    {
        if stored.rtt_ms.is_none() {
            stored.rtt_ms = mesh.last_latency_ms;
        }
        return stored;
    }
    derive_transport_diagnostics(&mesh, &config, 0)
}

async fn capture_mesh_diagnostics(state: &AppState, ticket: &str, mesh_status: &MeshStatus) {
    let parsed = iroh_mesh::parse_ticket(ticket).ok();
    let target_id = parsed.as_ref().map(|t| t.endpoint_addr().id);
    let target_hex = target_id.map(|id| hex::encode(id.as_bytes()));

    let reconnect_count = transport_diagnostics_store()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&state.data_dir)
        .map(|prev| {
            if prev.remote_id == target_hex && target_hex.is_some() {
                prev.reconnect_count.saturating_add(1)
            } else {
                0
            }
        })
        .unwrap_or(0);

    let mut config = state.hub_config();
    config.iroh_ticket = Some(ticket.to_owned());
    let fallback = derive_transport_diagnostics(mesh_status, &config, reconnect_count);

    let diag = match (target_id, state.mesh.ensure_node().await) {
        (Some(id), Ok(node)) => {
            let mut live = node.remote_diagnostics(id, reconnect_count).await;
            if live.rtt_ms.is_none() {
                live.rtt_ms = mesh_status.last_latency_ms;
            }
            if live.transport == TransportKind::Unknown && fallback.transport != TransportKind::Unknown
            {
                live.transport = fallback.transport;
                live.is_direct = fallback.is_direct;
                live.is_relay = fallback.is_relay;
                if live.remote_addr.is_none() {
                    live.remote_addr = fallback.remote_addr;
                }
            }
            live
        }
        _ => fallback,
    };
    record_transport_diagnostics(state, diag);
}

/// Structured network status summary combining hub configuration, Iroh mesh state,
/// live [`TransportDiagnostics`], and the last outbound `X-Request-Id`.
///
/// Never includes raw Iroh tickets, node tokens, or API keys.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct NetworkStatusSummary {
    pub hub_url: Option<String>,
    pub hub_label: Option<String>,
    pub registered: bool,
    pub public_join: PublicJoinStatus,
    pub mesh_connected: bool,
    pub mesh_online: bool,
    pub mesh_mode: Option<String>,
    pub ticket_redacted: Option<String>,
    pub tunnel_local: Option<String>,
    pub relay_urls: Vec<String>,
    pub transport_diagnostics: TransportDiagnostics,
    pub last_request_id: Option<String>,
    pub last_error: Option<String>,
}

impl NetworkStatusSummary {
    /// Format this status summary as a single-line human-readable diagnostic string.
    pub fn format_summary(&self) -> String {
        format_network_status_summary(self)
    }
}

impl fmt::Display for NetworkStatusSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&format_network_status_summary(self))
    }
}

/// Build a [`NetworkStatusSummary`] from in-memory state without touching the network or disk.
pub fn network_status_summary(state: &AppState) -> NetworkStatusSummary {
    let config = state.hub_config();
    let snapshot = state.hub_snapshot();
    let mesh = state.mesh.status();
    let public_join = public_join_status(state);
    let transport_diagnostics = transport_diagnostics(state);
    let last_request_id = last_request_id(state);
    let ticket_redacted = mesh.ticket_redacted.clone().or_else(|| {
        config
            .iroh_ticket
            .as_deref()
            .filter(|t| !t.trim().is_empty())
            .map(iroh_mesh::redact)
    });
    let last_error = mesh
        .last_error
        .clone()
        .or_else(|| snapshot.last_error.clone())
        .or_else(|| match &public_join {
            PublicJoinStatus::Failed(err) => Some(err.clone()),
            _ => None,
        });

    NetworkStatusSummary {
        hub_url: config.hub_url.filter(|u| !u.trim().is_empty()),
        hub_label: config.label.filter(|l| !l.trim().is_empty()),
        registered: config.node_id.is_some(),
        public_join,
        mesh_connected: mesh.connected,
        mesh_online: mesh.online,
        mesh_mode: mesh.mode,
        ticket_redacted,
        tunnel_local: mesh.tunnel_local,
        relay_urls: mesh.relay_urls,
        transport_diagnostics,
        last_request_id,
        last_error,
    }
}

fn transport_kind_label(kind: TransportKind) -> &'static str {
    match kind {
        TransportKind::Direct => "direct",
        TransportKind::Relay => "relay",
        TransportKind::Custom => "custom",
        TransportKind::Unknown => "unknown",
    }
}

fn short_peer_id(id: &str) -> String {
    let trimmed = id.trim();
    if trimmed.is_empty() {
        return "none".to_owned();
    }
    if trimmed.chars().count() <= 12 {
        return trimmed.to_owned();
    }
    let prefix: String = trimmed.chars().take(12).collect();
    format!("{prefix}…")
}

/// Format [`TransportDiagnostics`] into a concise single-line summary safe for logs and UIs.
pub fn format_transport_diagnostics(diag: &TransportDiagnostics) -> String {
    let rtt = diag
        .rtt_ms
        .map(|ms| format!("{ms}ms"))
        .unwrap_or_else(|| "n/a".to_owned());
    let remote = diag
        .remote_addr
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("none");
    let peer = diag
        .remote_id
        .as_deref()
        .map(short_peer_id)
        .unwrap_or_else(|| "none".to_owned());
    format!(
        "transport={} rtt={} remote={} peer={} reconnects={}",
        transport_kind_label(diag.transport),
        rtt,
        remote,
        peer,
        diag.reconnect_count,
    )
}

/// Format a [`NetworkStatusSummary`] into a concise human-readable line with diagnostics and `X-Request-Id`.
pub fn format_network_status_summary(summary: &NetworkStatusSummary) -> String {
    let state_label = if summary.mesh_connected && summary.mesh_online {
        "online"
    } else if summary.mesh_connected {
        "connected (hub offline)"
    } else if summary.hub_url.is_some() {
        "configured"
    } else {
        "unconfigured"
    };
    let mut parts = vec![format!("state={state_label}")];
    if let Some(hub) = summary.hub_url.as_deref() {
        parts.push(format!("hub={hub}"));
    }
    if let Some(mode) = summary.mesh_mode.as_deref() {
        parts.push(format!("mode={mode}"));
    }
    if let Some(ticket) = summary.ticket_redacted.as_deref() {
        parts.push(format!("ticket={ticket}"));
    }
    parts.push(format_transport_diagnostics(&summary.transport_diagnostics));
    let req_id = summary.last_request_id.as_deref().unwrap_or("none");
    parts.push(format!("request_id={req_id}"));
    if let Some(err) = summary.last_error.as_deref() {
        parts.push(format!("error={err}"));
    }
    parts.join(" | ")
}

pub fn public_join_status(state: &AppState) -> PublicJoinStatus {
    public_joins()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&state.data_dir)
        .cloned()
        .unwrap_or_default()
}

/// Reservation is synchronous so double-clicks cannot launch concurrent downloads/tunnels.
pub struct PublicJoinAttempt {
    profile: std::path::PathBuf,
    mesh: std::sync::Arc<crate::mesh::MeshService>,
    owns_tunnel: bool,
    finished: bool,
}
impl Drop for PublicJoinAttempt {
    fn drop(&mut self) {
        if !self.finished {
            if self.owns_tunnel {
                self.mesh.stop_tunnel();
            }
            public_joins()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(
                    self.profile.clone(),
                    PublicJoinStatus::Failed("Public join was cancelled. You can retry.".into()),
                );
        }
    }
}

pub fn begin_public_join(state: &AppState) -> Result<PublicJoinAttempt, String> {
    let mut joins = public_joins().lock().unwrap_or_else(|e| e.into_inner());
    if joins.get(&state.data_dir) == Some(&PublicJoinStatus::Connecting) {
        return Err("A public join is already in progress.".into());
    }
    let config = state.hub_config();
    if config.node_id.is_some()
        || config.hub_url.is_some()
        || config.iroh_ticket.is_some()
        || state.mesh.status().connected
    {
        return Err(
            "A hub is already configured. Use the existing hub or manual connection settings."
                .into(),
        );
    }
    joins.insert(state.data_dir.clone(), PublicJoinStatus::Connecting);
    Ok(PublicJoinAttempt {
        profile: state.data_dir.clone(),
        mesh: state.mesh.clone(),
        owns_tunnel: false,
        finished: false,
    })
}

fn checked_public_ticket(bytes: &[u8], expected_sha256: &str) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    if bytes.is_empty() || bytes.len() > PUBLIC_TICKET_MAX_BYTES {
        return Err("Public ticket download has an invalid size.".into());
    }
    if hex::encode(Sha256::digest(bytes)) != expected_sha256 {
        return Err("Public gateway identity check failed. The release asset does not match this app's pin.".into());
    }
    let ticket = std::str::from_utf8(bytes)
        .map_err(|_| "Public ticket is not valid text.")?
        .trim();
    // Accept an actual endpoint ticket only, never a hub URL, deep link, or JSON response.
    iroh_mesh::parse_ticket(ticket)
        .map_err(|_| "Public ticket is not a supported Iroh endpoint ticket.")?;
    Ok(ticket.to_owned())
}

async fn download_public_ticket(request_id: Option<&str>) -> Result<(String, String), String> {
    let client = reqwest::Client::builder()
        .https_only(true)
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(25))
        .redirect(reqwest::redirect::Policy::limited(5))
        .build()
        .map_err(|_| "Could not initialize public gateway discovery.")?;
    let (request, outbound_id) = attach_request_id(client.get(PUBLIC_TICKET_URL), request_id);
    tracing::debug!(request_id = %outbound_id, "downloading pinned public gateway ticket");
    let mut response = request
        .send()
        .await
        .map_err(|_| {
            "Could not download the public gateway ticket. Check your connection and retry."
        })?
        .error_for_status()
        .map_err(|_| "The public gateway release is unavailable. Retry later.")?;
    let effective_id =
        extract_reqwest_request_id(response.headers()).unwrap_or(outbound_id);
    if response
        .content_length()
        .is_some_and(|size| size > PUBLIC_TICKET_MAX_BYTES as u64)
    {
        return Err("Public ticket download is too large.".into());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "Public ticket download was interrupted.")?
    {
        if bytes.len().saturating_add(chunk.len()) > PUBLIC_TICKET_MAX_BYTES {
            return Err("Public ticket download is too large.".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    let ticket = checked_public_ticket(&bytes, PUBLIC_TICKET_SHA256)?;
    Ok((ticket, effective_id))
}

/// Explicit first-run connection only: does not register a node or start any compute/prover.
pub async fn join_public(state: &AppState, mut attempt: PublicJoinAttempt) -> Result<(), String> {
    let result = async {
        if attempt.profile != state.data_dir {
            return Err("Public join belongs to another profile.".to_owned());
        }
        let initial = state.hub_config();
        if initial.node_id.is_some() || initial.hub_url.is_some() || initial.iroh_ticket.is_some() {
            return Err("Hub settings changed before public join. Existing settings were kept.".into());
        }
        let join_request_id = generate_request_id();
        record_request_id(state, &join_request_id);
        let (ticket, discovery_req_id) = download_public_ticket(Some(&join_request_id)).await?;
        record_request_id(state, &discovery_req_id);
        if state.hub_config() != initial {
            return Err("Hub settings changed during discovery. Existing settings were kept.".into());
        }
        attempt.owns_tunnel = true;
        let mesh = state.mesh.connect(&ticket, "auto", None).await
            .map_err(|_| "Could not connect to the pinned public gateway over Iroh. Retry or use manual connection settings.")?;
        capture_mesh_diagnostics(state, &ticket, &mesh).await;
        if !mesh.online {
            state.mesh.stop_tunnel();
            clear_transport_diagnostics(state);
            return Err("The public gateway tunnel opened, but its hub is unavailable. Retry later.".into());
        }
        let health = fetch_health_with_request_id(TUNNEL_BASE, Some(&join_request_id)).await;
        let health_ready = match &health {
            Ok((body, effective_id)) => {
                record_request_id(state, effective_id);
                public_health_ready(body)
            }
            Err(_) => false,
        };
        if !health_ready {
            state.mesh.stop_tunnel();
            clear_transport_diagnostics(state);
            return Err("The gateway did not return a healthy public-scope hub response. Retry later.".into());
        }
        if state.hub_config() != initial {
            return Err("Hub settings changed during connection. Existing settings were kept.".into());
        }
        let mut config = initial.clone();
        config.hub_url = Some(TUNNEL_BASE.into());
        config.iroh_ticket = Some(ticket);
        config.label = Some("Public network".into());
        save_public_hub(state, config, initial)?;
        state.mark_hub_dirty();
        Ok(())
    }.await;
    let status = match &result {
        Ok(()) => {
            state.set_notice(
                true,
                "Joined the public network. Choose how you want to contribute.",
            );
            PublicJoinStatus::Joined
        }
        Err(error) => {
            if attempt.owns_tunnel {
                attempt.mesh.stop_tunnel();
                clear_transport_diagnostics(state);
            }
            state.set_notice(false, error.clone());
            PublicJoinStatus::Failed(error.clone())
        }
    };
    public_joins()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(attempt.profile.clone(), status);
    attempt.finished = true;
    result
}

fn public_health_ready(health: &serde_json::Value) -> bool {
    health.get("ok").and_then(serde_json::Value::as_bool) == Some(true)
        && health.get("scope").and_then(serde_json::Value::as_str) == Some("public")
}

fn save_public_hub(
    state: &AppState,
    config: crate::state::HubConfig,
    initial: crate::state::HubConfig,
) -> Result<(), String> {
    if state.set_hub_config(config).is_err() {
        state.mesh.stop_tunnel();
        // HubSettings updates memory before persistence; restore it even if storage still fails.
        let _ = state.set_hub_config(initial);
        return Err(
            "Hub settings could not be saved; the temporary public tunnel was closed.".into(),
        );
    }
    Ok(())
}

fn registration_allows_hub(
    config: &crate::state::HubConfig,
    url: &str,
    ticket: Option<&str>,
) -> bool {
    if config.node_id.is_none() {
        return true;
    }
    if config.hub_url.as_deref().map(|s| s.trim_end_matches('/')) != Some(url.trim_end_matches('/'))
    {
        return false;
    }
    match ticket {
        None => true,
        Some(ticket) => config
            .iroh_ticket
            .as_deref()
            .and_then(|old| iroh_mesh::parse_ticket(old).ok())
            .zip(iroh_mesh::parse_ticket(ticket).ok())
            .is_some_and(|(old, new)| old.endpoint_addr().id == new.endpoint_addr().id),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectOutcome {
    DirectHttpSaved,
    Connected,
    Probed,
}
impl ConnectOutcome {
    pub fn message(self) -> &'static str {
        match self {
            Self::DirectHttpSaved => {
                "Hub URL saved (direct HTTP; the invite carried no Iroh ticket)."
            }
            Self::Connected => "Connected over Iroh; hub requests now use the loopback tunnel.",
            Self::Probed => "Iroh probe completed.",
        }
    }
}

/// Parse an invite and connect using the embedded mesh. A probe never persists hub settings.
pub async fn connect(
    state: &AppState,
    invite: &str,
    mode: &str,
    probe_only: bool,
) -> Result<ConnectOutcome, String> {
    if !probe_only && public_join_status(state) == PublicJoinStatus::Connecting {
        return Err("Wait for the public join to finish before changing connections.".into());
    }
    let result = connect_inner(state, invite, mode, probe_only).await;
    match &result {
        Ok(outcome) => state.set_notice(true, outcome.message()),
        Err(error) => state.set_notice(false, error.clone()),
    }
    result
}
async fn connect_inner(
    state: &AppState,
    invite: &str,
    mode: &str,
    probe_only: bool,
) -> Result<ConnectOutcome, String> {
    let (ticket, label) = match swarm::parse_invite(invite.trim())? {
        Invite::IrohTicket { ticket, label } => (ticket, label),
        Invite::HttpHub {
            hub_url,
            iroh_ticket,
            label,
        } => match iroh_ticket {
            Some(ticket) => (ticket, label),
            None => {
                PublicNodeClient::new(&hub_url)?;
                if probe_only {
                    let req_id = generate_request_id();
                    record_request_id(state, &req_id);
                    let (_, effective_id) =
                        fetch_health_with_request_id(&hub_url, Some(&req_id)).await?;
                    record_request_id(state, &effective_id);
                    return Ok(ConnectOutcome::Probed);
                }
                let mut config = state.hub_config();
                if !registration_allows_hub(&config, &hub_url, None) {
                    return Err(
                        "Forget the existing node registration before switching hubs.".into(),
                    );
                }
                config.hub_url = Some(hub_url);
                config.iroh_ticket = None;
                if label.is_some() {
                    config.label = label;
                }
                state.set_hub_config(config)?;
                clear_transport_diagnostics(state);
                state.mark_hub_dirty();
                return Ok(ConnectOutcome::DirectHttpSaved);
            }
        },
    };
    if probe_only {
        let mesh = state.mesh.probe(&ticket).await?;
        capture_mesh_diagnostics(state, &ticket, &mesh).await;
        return Ok(ConnectOutcome::Probed);
    }
    if !registration_allows_hub(&state.hub_config(), TUNNEL_BASE, Some(&ticket)) {
        return Err("Forget the existing node registration before switching Iroh gateways.".into());
    }
    let mode = match mode {
        "lafto" => "lafto",
        "dumbpipe" => "dumbpipe",
        _ => "auto",
    };
    let mesh = state.mesh.connect(&ticket, mode, None).await?;
    capture_mesh_diagnostics(state, &ticket, &mesh).await;
    // A connected transport is not a successfully saved configuration until persistence succeeds.
    state.hub.update(|config| {
        config.hub_url = Some(TUNNEL_BASE.to_owned());
        config.iroh_ticket = Some(ticket);
        if label.is_some() {
            config.label = label;
        }
    })?;
    state.mark_hub_dirty();
    Ok(ConnectOutcome::Connected)
}

/// String-returning adapter for clients that need a display notice rather than an outcome enum.
pub async fn apply_invite(
    state: &AppState,
    invite: &str,
    mode: &str,
    probe_only: bool,
) -> Result<String, String> {
    connect(state, invite, mode, probe_only)
        .await
        .map(|outcome| outcome.message().to_owned())
}

pub fn save_hub(
    state: &AppState,
    hub_url: &str,
    handle: &str,
    payout_address: &str,
) -> Result<(), String> {
    if public_join_status(state) == PublicJoinStatus::Connecting {
        return Err("Wait for the public join to finish before changing hub settings.".into());
    }
    let url = hub_url.trim();
    if !url.is_empty() {
        PublicNodeClient::new(url)?;
    }
    let mut config = state.hub_config();
    if !registration_allows_hub(&config, url, None) {
        return Err("Forget the existing node registration before switching hubs.".into());
    }
    config.hub_url = (!url.is_empty()).then(|| url.to_owned());
    config.handle = handle.trim().to_owned();
    config.payout_address =
        (!payout_address.trim().is_empty()).then(|| payout_address.trim().to_owned());
    state.set_hub_config(config)?;
    state.mark_hub_dirty();
    state.set_notice(true, "Saved.");
    Ok(())
}

/// Register with BYO-provider metadata only. Returned tokens go directly to the credential store.
pub async fn register(
    state: &AppState,
    handle: &str,
    payout_address: &str,
) -> Result<String, String> {
    if public_join_status(state) == PublicJoinStatus::Connecting {
        return Err("Wait for the public join to finish before registering.".into());
    }
    let result = register_inner(state, handle, payout_address).await;
    state.mark_hub_dirty();
    match &result {
        Ok(message) => state.set_notice(true, message.clone()),
        Err(error) => state.set_notice(false, error.clone()),
    }
    result
}
async fn register_inner(
    state: &AppState,
    handle: &str,
    payout_address: &str,
) -> Result<String, String> {
    let registration_config = state.hub_config();
    let url = state.hub_url().ok_or("Set a hub URL first.")?;
    let client = PublicNodeClient::new(&url)?;
    let handle = if handle.trim().is_empty() {
        state.handle()
    } else {
        handle.trim().to_owned()
    };
    let mut providers: Vec<String> = state
        .accounts
        .snapshot()
        .iter()
        .map(|a| a.provider_id.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if providers.is_empty() {
        providers.push("byo-llm".into());
    }
    let req_id = generate_request_id();
    record_request_id(state, &req_id);
    tracing::debug!(request_id = %req_id, "registering public node");
    let credentials = client
        .register(&handle, payout_address.trim(), &providers.join("+"), &[])
        .await?;
    // A user may change hubs while registration is in flight; do not bind that hub's token elsewhere.
    if state.hub_url().as_deref() != Some(url.as_str())
        || state.hub_config().iroh_ticket != registration_config.iroh_ticket
    {
        return Err("Hub changed during registration; credentials were not saved. Register on the selected hub.".into());
    }
    state.set_public_credentials(&credentials)?;
    Ok(format!(
        "Registered as public node {} ({}).",
        credentials.node_id, credentials.handle
    ))
}

pub async fn start_gateway(state: &AppState, target: Option<String>) -> Result<(), String> {
    let target = target
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let result = state.mesh.start_gateway(target).await.map(|_| ());
    match &result {
        Ok(()) => state.set_notice(true, "Gateway listening on your Iroh identity."),
        Err(error) => state.set_notice(false, error.clone()),
    }
    result
}

/// Refresh due/dirty snapshots once. Returns false if skipped or the selected hub changed.
/// Errors update the shared snapshot as well as being returned to an interactive caller.
pub async fn refresh_hub(state: &AppState, force: bool) -> Result<bool, String> {
    let dirty = state.hub.take_dirty();
    let Some(url) = state.hub_url() else {
        return Ok(false);
    };
    let mut snapshot = state.hub.snapshot();
    if !force && !dirty && snapshot.last_refresh_ms.saturating_add(15_000) > hunter::now_ms() {
        return Ok(false);
    }
    let req_id = generate_request_id();
    record_request_id(state, &req_id);
    let health = match fetch_health_with_request_id(&url, Some(&req_id)).await {
        Ok((body, effective_id)) => {
            record_request_id(state, &effective_id);
            Ok(body)
        }
        Err(err) => Err(err),
    };
    let leaderboard = match PublicNodeClient::new(&url) {
        Ok(client) => client.leaderboard().await,
        Err(error) => Err(error),
    };
    let mut error = health.as_ref().err().cloned();
    snapshot.health = health.ok();
    match leaderboard {
        Ok(board) => {
            snapshot.economics = Some(board.economics);
            snapshot.coordinator = board
                .coordinator
                .as_object()
                .map(|_| board.coordinator.clone());
            snapshot.rows = board.rows;
            snapshot.ledger_length = board.ledger_length;
            snapshot.ledger_head = board.ledger_head_sha256;
        }
        Err(failure) => error = Some(failure),
    }
    if state.hub_url().as_deref() != Some(url.as_str()) {
        state.mark_hub_dirty();
        return Ok(false);
    }
    snapshot.last_error = error.clone();
    snapshot.last_refresh_ms = hunter::now_ms();
    state.hub.set_snapshot(snapshot);
    if let Some(error) = error {
        Err(error)
    } else {
        Ok(true)
    }
}

/// Spawn inside a Tokio runtime. Dropping application state ends the task; callers may also abort it.
pub fn spawn_hub_refresher(state: Weak<AppState>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let Some(state) = state.upgrade() else {
                break;
            };
            let _ = refresh_hub(&state, false).await;
        }
    })
}

#[cfg(test)]
mod public_join_tests {
    use super::*;
    use sha2::{Digest, Sha256};

    #[test]
    fn public_ticket_requires_exact_pin_and_decodable_endpoint() {
        // Synthetic loopback routing data generated here; no real gateway ticket is embedded.
        let id = format!("58{}", "66".repeat(31)).parse().unwrap();
        let ticket =
            iroh_mesh::ticket::loopback_ticket(id, "127.0.0.1:4000".parse().unwrap()).to_string();
        let bytes = format!("{ticket}\n").into_bytes();
        let digest = hex::encode(Sha256::digest(&bytes));
        assert_eq!(checked_public_ticket(&bytes, &digest).unwrap(), ticket);
        assert!(checked_public_ticket(&bytes, PUBLIC_TICKET_SHA256).is_err());
        let mut changed = bytes.clone();
        changed.push(b' ');
        assert!(checked_public_ticket(&changed, &digest).is_err());
        for invalid in [
            b"https://github.com/example".as_slice(),
            b"not-a-ticket",
            b"\xff",
        ] {
            let pin = hex::encode(Sha256::digest(invalid));
            assert!(checked_public_ticket(invalid, &pin).is_err());
        }
        assert!(checked_public_ticket(&[], &hex::encode(Sha256::digest([]))).is_err());
        let oversized = vec![b'a'; PUBLIC_TICKET_MAX_BYTES + 1];
        assert!(
            checked_public_ticket(&oversized, &hex::encode(Sha256::digest(&oversized))).is_err()
        );
    }

    #[test]
    fn join_reservation_is_single_flight_cancellation_safe_and_preserves_existing_hub() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::new_for_test(dir.path().into()).unwrap();
        assert_eq!(public_join_status(&state), PublicJoinStatus::Idle);
        let attempt = begin_public_join(&state).unwrap();
        assert_eq!(public_join_status(&state), PublicJoinStatus::Connecting);
        assert!(begin_public_join(&state).is_err());
        drop(attempt);
        assert!(matches!(
            public_join_status(&state),
            PublicJoinStatus::Failed(_)
        ));
        drop(begin_public_join(&state).unwrap());
        let mut config = state.hub_config();
        config.hub_url = Some("http://127.0.0.1:7420".into());
        state.set_hub_config(config.clone()).unwrap();
        assert!(begin_public_join(&state).is_err());
        assert_eq!(state.hub_config(), config);
        assert!(state.contribution().is_none());
    }

    #[test]
    fn requires_public_scope_and_preserves_registration_binding() {
        assert!(public_health_ready(
            &serde_json::json!({"ok":true,"scope":"public"})
        ));
        for health in [
            serde_json::json!({"ok":true}),
            serde_json::json!({"ok":true,"scope":"private"}),
            serde_json::json!({"ok":false,"scope":"public"}),
        ] {
            assert!(!public_health_ready(&health));
        }
        let mut config = crate::state::HubConfig::default();
        config.node_id = Some("registered-node".into());
        config.hub_url = Some("https://hub.example".into());
        assert!(registration_allows_hub(
            &config,
            "https://hub.example/",
            None
        ));
        assert!(!registration_allows_hub(
            &config,
            "https://another.example",
            None
        ));
        assert!(!registration_allows_hub(
            &config,
            TUNNEL_BASE,
            Some("invalid")
        ));
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::new_for_test(dir.path().into()).unwrap();
        config.hub_url = None;
        state.set_hub_config(config).unwrap();
        assert!(
            begin_public_join(&state).is_err(),
            "orphaned registration cannot migrate to public hub"
        );
    }

    #[test]
    fn failed_public_config_save_restores_in_memory_settings() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::new_for_test(dir.path().into()).unwrap();
        let initial = state.hub_config();
        state.set_hub_config(initial.clone()).unwrap();
        std::fs::remove_file(dir.path().join("hub.json")).unwrap();
        std::fs::create_dir(dir.path().join("hub.json")).unwrap();
        let mut changed = initial.clone();
        changed.hub_url = Some(TUNNEL_BASE.into());
        assert!(save_public_hub(&state, changed, initial.clone()).is_err());
        assert_eq!(state.hub_config(), initial);
        assert!(!state.mesh.status().connected);
    }

    fn synthetic_loopback_ticket() -> (String, String) {
        let hex_id = format!("58{}", "66".repeat(31));
        let id = hex_id.parse().unwrap();
        let ticket =
            iroh_mesh::ticket::loopback_ticket(id, "127.0.0.1:4000".parse().unwrap()).to_string();
        (ticket, hex_id)
    }

    #[test]
    fn request_id_generation_validation_and_propagation() {
        let a = generate_request_id();
        let b = generate_request_id();
        assert_eq!(a.len(), 32);
        assert!(is_valid_request_id(&a));
        assert!(is_valid_request_id(&b));
        assert_ne!(a, b);

        assert_eq!(resolve_request_id(Some("  trace-abc-123  ")), "trace-abc-123");
        for invalid in [
            "",
            "   ",
            "bad id with space",
            "bad\r\nid",
            &"x".repeat(129),
        ] {
            assert!(!is_valid_request_id(invalid));
            let resolved = resolve_request_id(Some(invalid));
            assert!(is_valid_request_id(&resolved));
            assert_ne!(resolved, invalid);
        }

        let client = reqwest::Client::new();
        let (builder, id) =
            attach_request_id(client.get("http://127.0.0.1:7420/health"), Some("req-42"));
        assert_eq!(id, "req-42");
        let built = builder.build().unwrap();
        assert_eq!(
            built
                .headers()
                .get(REQUEST_ID_HEADER)
                .and_then(|v| v.to_str().ok()),
            Some("req-42")
        );

        let (builder_auto, auto_id) =
            attach_request_id(client.get("http://127.0.0.1:7420/health"), None);
        assert!(is_valid_request_id(&auto_id));
        let built_auto = builder_auto.build().unwrap();
        assert_eq!(
            built_auto
                .headers()
                .get(REQUEST_ID_HEADER)
                .and_then(|v| v.to_str().ok()),
            Some(auto_id.as_str())
        );

        // prepare_mesh_http_call preserves explicit ID, strips duplicates/invalid, and defaults cleanly.
        let call = IrohHttpCall {
            method: "GET".into(),
            target: "/health".into(),
            headers: vec![
                ("X-Request-Id".into(), "bad id\r\n".into()),
                ("Accept".into(), "application/json".into()),
            ],
            body: None,
            bearer: None,
            timeout_sec: 10,
        };
        let (prepared, propagated) = prepare_mesh_http_call(call, Some("caller-trace-7"));
        assert_eq!(propagated, "caller-trace-7");
        let id_headers: Vec<_> = prepared
            .headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case(REQUEST_ID_HEADER))
            .collect();
        assert_eq!(id_headers.len(), 1);
        assert_eq!(id_headers[0].1, "caller-trace-7");

        // Falls back to valid header already on the call when explicit ID is None.
        let call_with_header = IrohHttpCall {
            method: "POST".into(),
            target: "/public/register".into(),
            headers: vec![("X-Request-Id".into(), "upstream-99".into())],
            body: None,
            bearer: None,
            timeout_sec: 10,
        };
        let (prepared2, propagated2) = prepare_mesh_http_call(call_with_header, None);
        assert_eq!(propagated2, "upstream-99");
        assert_eq!(
            extract_response_request_id(&prepared2.headers).as_deref(),
            Some("upstream-99")
        );

        // Ignores invalid header values when extracting response request IDs.
        assert_eq!(
            extract_response_request_id(&[
                ("x-request-id".into(), "has space".into()),
                ("content-type".into(), "application/json".into()),
            ]),
            None
        );
    }

    #[test]
    fn transport_diagnostics_derivation_and_formatting() {
        let (ticket, hex_id) = synthetic_loopback_ticket();
        let empty_mesh = MeshStatus::default();
        let empty_config = HubConfig::default();

        let disconn = derive_transport_diagnostics(&empty_mesh, &empty_config, 0);
        assert_eq!(disconn.transport, TransportKind::Unknown);
        assert!(!disconn.is_direct && !disconn.is_relay);
        assert_eq!(disconn.rtt_ms, None);
        assert_eq!(disconn.remote_id, None);
        assert_eq!(
            format_transport_diagnostics(&disconn),
            "transport=unknown rtt=n/a remote=none peer=none reconnects=0"
        );

        let mut cfg_with_ticket = HubConfig::default();
        cfg_with_ticket.iroh_ticket = Some(ticket.clone());
        let disconn_with_peer = derive_transport_diagnostics(&empty_mesh, &cfg_with_ticket, 2);
        assert_eq!(disconn_with_peer.transport, TransportKind::Unknown);
        assert_eq!(disconn_with_peer.remote_id.as_deref(), Some(hex_id.as_str()));
        assert_eq!(disconn_with_peer.reconnect_count, 2);

        let mut direct_mesh = MeshStatus::default();
        direct_mesh.connected = true;
        direct_mesh.online = true;
        direct_mesh.last_latency_ms = Some(14);
        let direct = derive_transport_diagnostics(&direct_mesh, &cfg_with_ticket, 1);
        assert_eq!(direct.transport, TransportKind::Direct);
        assert!(direct.is_direct && !direct.is_relay);
        assert_eq!(direct.rtt_ms, Some(14));
        assert_eq!(direct.remote_addr.as_deref(), Some("127.0.0.1:4000"));
        let direct_fmt = format_transport_diagnostics(&direct);
        assert!(direct_fmt.contains("transport=direct"), "{direct_fmt}");
        assert!(direct_fmt.contains("rtt=14ms"), "{direct_fmt}");
        assert!(direct_fmt.contains("remote=127.0.0.1:4000"), "{direct_fmt}");
        assert!(direct_fmt.contains("peer=586666666666…"), "{direct_fmt}");
        assert!(direct_fmt.contains("reconnects=1"), "{direct_fmt}");

        let mut relay_mesh = MeshStatus::default();
        relay_mesh.connected = true;
        relay_mesh.online = true;
        relay_mesh.last_latency_ms = Some(88);
        relay_mesh.relay_urls = vec!["https://relay.example/".into()];
        let relay = derive_transport_diagnostics(&relay_mesh, &cfg_with_ticket, 3);
        assert_eq!(relay.transport, TransportKind::Relay);
        assert!(relay.is_relay && !relay.is_direct);
        let relay_fmt = format_transport_diagnostics(&relay);
        assert!(relay_fmt.contains("transport=relay"), "{relay_fmt}");
        assert!(relay_fmt.contains("rtt=88ms"), "{relay_fmt}");
        assert!(relay_fmt.contains("remote=https://relay.example/"), "{relay_fmt}");
        assert!(relay_fmt.contains("reconnects=3"), "{relay_fmt}");

        // Custom transport + short / UTF-8 peer IDs never panic.
        let custom = TransportDiagnostics {
            transport: TransportKind::Custom,
            is_direct: false,
            is_relay: false,
            rtt_ms: Some(5),
            remote_addr: Some("custom:link".into()),
            remote_id: Some("é".repeat(15)),
            reconnect_count: 0,
        };
        let custom_fmt = format_transport_diagnostics(&custom);
        assert!(custom_fmt.contains("transport=custom"), "{custom_fmt}");
        assert!(custom_fmt.contains("peer=éééééééééééé…"), "{custom_fmt}");
    }

    #[test]
    fn network_status_summary_surfaces_diagnostics_request_id_and_redacts_ticket() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::new_for_test(dir.path().into()).unwrap();

        let initial = network_status_summary(&state);
        assert_eq!(initial.hub_url, None);
        assert!(!initial.registered);
        assert_eq!(initial.ticket_redacted, None);
        assert_eq!(initial.last_request_id, None);
        assert_eq!(initial.transport_diagnostics.transport, TransportKind::Unknown);
        assert!(initial.format_summary().contains("state=unconfigured"));
        assert!(initial.format_summary().contains("request_id=none"));

        let (raw_ticket, hex_id) = synthetic_loopback_ticket();
        let mut cfg = state.hub_config();
        cfg.hub_url = Some(TUNNEL_BASE.into());
        cfg.label = Some("Public network".into());
        cfg.node_id = Some("node-test-1".into());
        cfg.iroh_ticket = Some(raw_ticket.clone());
        state.set_hub_config(cfg).unwrap();

        let live_diag = TransportDiagnostics {
            transport: TransportKind::Direct,
            is_direct: true,
            is_relay: false,
            rtt_ms: Some(21),
            remote_addr: Some("127.0.0.1:4000".into()),
            remote_id: Some(hex_id),
            reconnect_count: 4,
        };
        record_transport_diagnostics(&state, live_diag.clone());
        record_request_id(&state, "req-status-check-1");
        // Invalid request IDs must be ignored and must not overwrite a valid ID.
        record_request_id(&state, "bad\r\nid");

        let mut snap = state.hub_snapshot();
        snap.last_error = Some("transient timeout".into());
        state.hub.set_snapshot(snap);

        let summary = network_status_summary(&state);
        assert_eq!(summary.hub_url.as_deref(), Some(TUNNEL_BASE));
        assert_eq!(summary.hub_label.as_deref(), Some("Public network"));
        assert!(summary.registered);
        assert_eq!(summary.transport_diagnostics, live_diag);
        assert_eq!(summary.last_request_id.as_deref(), Some("req-status-check-1"));
        assert_eq!(summary.last_error.as_deref(), Some("transient timeout"));
        assert_eq!(
            summary.ticket_redacted.as_deref(),
            Some(iroh_mesh::redact(&raw_ticket).as_str())
        );

        let rendered = summary.to_string();
        assert_eq!(rendered, summary.format_summary());
        assert!(rendered.contains("transport=direct"), "{rendered}");
        assert!(rendered.contains("rtt=21ms"), "{rendered}");
        assert!(rendered.contains("reconnects=4"), "{rendered}");
        assert!(rendered.contains("request_id=req-status-check-1"), "{rendered}");
        assert!(rendered.contains("error=transient timeout"), "{rendered}");
        assert!(
            !rendered.contains(&raw_ticket),
            "formatted summary must never expose raw Iroh ticket"
        );

        let json = serde_json::to_value(&summary).unwrap();
        assert_eq!(json["transport_diagnostics"]["transport"], "direct");
        assert_eq!(json["transport_diagnostics"]["is_direct"], true);
        assert_eq!(json["transport_diagnostics"]["rtt_ms"], 21);
        assert_eq!(json["transport_diagnostics"]["reconnect_count"], 4);
        assert_eq!(json["last_request_id"], "req-status-check-1");
        assert!(
            !json.to_string().contains(&raw_ticket),
            "serialized summary must never expose raw Iroh ticket"
        );

        clear_transport_diagnostics(&state);
        assert_eq!(
            transport_diagnostics(&state).transport,
            TransportKind::Unknown
        );
    }

    #[test]
    fn error_handling_without_network_access() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::new_for_test(dir.path().into()).unwrap();
        let dir2 = tempfile::tempdir().unwrap();
        let empty_state = AppState::new_for_test(dir2.path().into()).unwrap();

        // save_hub rejects malformed URLs, embedded credentials, and query strings.
        for bad_url in [
            "not-a-url",
            "ftp://hub.example",
            "https://user:pass@hub.example",
            "https://hub.example?token=abc",
            "https://hub.example#frag",
        ] {
            assert!(save_hub(&state, bad_url, "alice", "").is_err(), "{bad_url}");
        }

        // Valid save_hub succeeds offline and records notice.
        save_hub(&state, "https://hub.example", "alice", "addr1").unwrap();
        assert_eq!(state.hub_url().as_deref(), Some("https://hub.example"));
        assert_eq!(state.take_notice(), Some((true, "Saved.".into())));

        // Registered node cannot switch to a different hub URL via save_hub.
        let mut cfg = state.hub_config();
        cfg.node_id = Some("registered-1".into());
        state.set_hub_config(cfg).unwrap();
        assert!(save_hub(&state, "https://other.example", "alice", "").is_err());

        // Async error paths run entirely offline with zero network calls.
        rt.block_on(async {
            // Invalid hub URLs fail fast in fetch_health_with_request_id.
            assert!(fetch_health_with_request_id("not-a-url", Some("req-bad-1"))
                .await
                .is_err());
            assert!(
                fetch_health_with_request_id("https://user:pass@hub.example", None)
                    .await
                    .is_err()
            );

            // mesh_http fails fast when disconnected while still recording X-Request-Id.
            let call = IrohHttpCall {
                method: "GET".into(),
                target: "/health".into(),
                headers: Vec::new(),
                body: None,
                bearer: None,
                timeout_sec: 5,
            };
            let err = mesh_http(&state, call, Some("trace-offline-mesh"))
                .await
                .unwrap_err();
            assert!(err.contains("Not connected"), "{err}");
            assert_eq!(
                last_request_id(&state).as_deref(),
                Some("trace-offline-mesh")
            );

            // connect rejects empty, malformed, and secret-bearing invites offline.
            for bad_invite in [
                "",
                "   ",
                "not an invite",
                "sk-ant-api03-abcdefghijklmnopqrstuvwxyz",
            ] {
                assert!(connect(&state, bad_invite, "auto", false).await.is_err());
                let notice = state.take_notice();
                assert!(matches!(notice, Some((false, _))));
            }

            // Fresh state without hub URL: refresh_hub skips cleanly and register rejects.
            assert_eq!(refresh_hub(&empty_state, true).await.unwrap(), false);
            assert!(register(&empty_state, "bob", "").await.is_err());
            assert!(matches!(empty_state.take_notice(), Some((false, _))));

            // Operations are blocked while a public join is in progress.
            let attempt = begin_public_join(&empty_state).unwrap();
            assert!(save_hub(&empty_state, "https://hub.example", "bob", "").is_err());
            assert!(connect(&empty_state, "https://hub.example", "auto", false)
                .await
                .is_err());
            assert!(register(&empty_state, "bob", "").await.is_err());

            // Cross-profile PublicJoinAttempt is rejected without touching the network.
            let err = join_public(&state, attempt).await.unwrap_err();
            assert!(err.contains("another profile"), "{err}");

            // refresh_hub respects freshness throttle when not forced and not dirty.
            let mut snap = state.hub_snapshot();
            snap.last_refresh_ms = hunter::now_ms();
            state.hub.set_snapshot(snap);
            let _ = state.hub.take_dirty();
            assert_eq!(refresh_hub(&state, false).await.unwrap(), false);
        });
    }
}
