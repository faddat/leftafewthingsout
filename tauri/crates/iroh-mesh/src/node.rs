//! [`MeshNode`]: an Iroh endpoint with a persistent Ed25519 identity.
//!
//! Identity persistence is what keeps a node's ticket stable across restarts. We read and
//! write the *same* files the Python hub already uses (`$IROH_SECRET` env var or a
//! 64-hex `hub_iroh_secret.key` file with mode 0600), so a Tauri app and `iroh_mesh.sh hub`
//! can share one identity on the same machine without clobbering each other.

use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;

use iroh::{
    endpoint::{presets, Connection, TransportAddrUsage},
    Endpoint, EndpointAddr, SecretKey,
};
use iroh_base::{EndpointId, TransportAddr};
use iroh_tickets::endpoint::EndpointTicket;
use serde::{Deserialize, Serialize};
use tracing::{debug, info};

use crate::ticket::ONLINE_TIMEOUT;
use crate::{Result, GATEWAY_ALPNS};

/// Transport path classification for an Iroh connection.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransportKind {
    /// Direct IP/UDP path to the remote peer.
    Direct,
    /// Relayed path through an Iroh relay server.
    Relay,
    /// Custom transport path.
    Custom,
    /// No active transport path observed yet (or disconnected).
    #[default]
    Unknown,
}

impl From<&TransportAddr> for TransportKind {
    fn from(addr: &TransportAddr) -> Self {
        if addr.is_ip() {
            Self::Direct
        } else if addr.is_relay() {
            Self::Relay
        } else {
            Self::Custom
        }
    }
}

/// Structured connection diagnostics exposed for telemetry, UI status, and troubleshooting.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransportDiagnostics {
    /// Selected path transport classification (`direct` vs `relay`).
    pub transport: TransportKind,
    /// Convenience flag: `true` when traffic is flowing over a direct IP path.
    pub is_direct: bool,
    /// Convenience flag: `true` when traffic is flowing via a relay server.
    pub is_relay: bool,
    /// Round-trip time estimate for the selected path in milliseconds, if connected.
    pub rtt_ms: Option<u64>,
    /// Selected remote transport address (IP socket address or `relay:<url>`), if known.
    pub remote_addr: Option<String>,
    /// Remote peer's lowercase hex endpoint ID, if known.
    pub remote_id: Option<String>,
    /// Cumulative number of reconnect attempts recorded for this peer/tunnel.
    pub reconnect_count: u64,
}

impl TransportDiagnostics {
    /// Snapshot structured transport diagnostics from a live Iroh [`Connection`].
    pub fn from_connection(conn: &Connection, reconnect_count: u64) -> Self {
        let paths = conn.paths();
        let selected = paths
            .iter()
            .find(|p| p.is_selected())
            .or_else(|| paths.iter().find(|p| p.is_ip()))
            .or_else(|| paths.iter().next());

        let (transport, rtt_ms, remote_addr) = match selected {
            Some(path) => {
                let kind = TransportKind::from(path.remote_addr());
                let rtt = path.rtt().as_millis().min(u64::MAX as u128) as u64;
                (kind, Some(rtt), Some(path.remote_addr().to_string()))
            }
            None => (TransportKind::Unknown, None, None),
        };

        Self {
            transport,
            is_direct: transport == TransportKind::Direct,
            is_relay: transport == TransportKind::Relay,
            rtt_ms,
            remote_addr,
            remote_id: Some(data_encoding::HEXLOWER.encode(conn.remote_id().as_bytes())),
            reconnect_count,
        }
    }

    /// Build diagnostics for a disconnected or not-yet-connected remote peer.
    pub fn disconnected(remote_id: Option<EndpointId>, reconnect_count: u64) -> Self {
        Self {
            transport: TransportKind::Unknown,
            is_direct: false,
            is_relay: false,
            rtt_ms: None,
            remote_addr: None,
            remote_id: remote_id.map(|id| data_encoding::HEXLOWER.encode(id.as_bytes())),
            reconnect_count,
        }
    }
}

/// Convenience helper matching [`TransportDiagnostics::from_connection`].
pub fn diagnostics_from_connection(conn: &Connection, reconnect_count: u64) -> TransportDiagnostics {
    TransportDiagnostics::from_connection(conn, reconnect_count)
}

/// Where a persistent identity is stored when nothing else is configured.
pub fn default_secret_path() -> PathBuf {
    if let Some(dir) = std::env::var_os("XDG_CONFIG_HOME") {
        if !dir.is_empty() {
            return PathBuf::from(dir).join("leftafewthingsout").join("hub_iroh_secret.key");
        }
    }
    let base = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join(".config").join("leftafewthingsout").join("hub_iroh_secret.key")
}

/// Decode `IROH_SECRET` (64-hex or z-base-32, exactly what `dumbpipe` accepts).
pub fn secret_from_env_or_file(env_var: &str) -> Result<Option<SecretKey>> {
    let raw = match std::env::var(env_var) {
        Ok(v) => v,
        Err(_) => return Ok(None),
    };
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(None);
    }
    Ok(Some(SecretKey::from_str(raw)?))
}

/// Load the persistent secret from `path` (creating it with 0600 if absent) or generate an
/// ephemeral one when `path` is `None`.
pub fn load_or_create_secret(path: Option<&Path>) -> Result<SecretKey> {
    let Some(path) = path else {
        debug!("no identity file configured: using an ephemeral iroh secret key");
        return Ok(SecretKey::generate());
    };
    if let Ok(text) = std::fs::read_to_string(path) {
        let text = text.trim();
        if !text.is_empty() {
            let key = SecretKey::from_str(text)?;
            debug!(path = %path.display(), "loaded persistent iroh identity");
            return Ok(key);
        }
    }
    let key = SecretKey::generate();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
    }
    let hex = data_encoding::HEXLOWER.encode(&key.to_bytes());
    std::fs::write(path, format!("{hex}\n"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    info!(path = %path.display(), "generated a new persistent iroh identity");
    Ok(key)
}

/// A bound Iroh endpoint plus its identity helpers.
#[derive(Clone, Debug)]
pub struct MeshNode {
    endpoint: Endpoint,
}

impl MeshNode {
    /// Bind an endpoint using the n0 defaults (DNS address lookup + default relays), the
    /// same preset `dumbpipe` uses, so tickets interoperate.
    pub async fn bind(secret: SecretKey, alpns: Vec<Vec<u8>>) -> Result<Self> {
        let endpoint = Endpoint::builder(presets::N0)
            .secret_key(secret)
            .alpns(alpns)
            .bind()
            .await?;
        Ok(Self { endpoint })
    }

    /// Bind a client-only node (accepts no connections; ALPN list is empty).
    pub async fn bind_client(secret: SecretKey) -> Result<Self> {
        Self::bind(secret, Vec::new()).await
    }

    /// Bind a hub gateway node that speaks both our native ALPN and dumbpipe's.
    pub async fn bind_gateway(secret: SecretKey) -> Result<Self> {
        Self::bind(secret, GATEWAY_ALPNS.iter().map(|a| a.to_vec()).collect()).await
    }

    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    pub fn id(&self) -> EndpointId {
        self.endpoint.id()
    }

    /// Stable hex id for logs / UI.
    pub fn id_hex(&self) -> String {
        data_encoding::HEXLOWER.encode(self.endpoint.id().as_bytes())
    }

    pub fn secret_key(&self) -> &SecretKey {
        self.endpoint.secret_key()
    }

    pub fn addr(&self) -> EndpointAddr {
        self.endpoint.addr()
    }

    /// Mint a full `endpoint…` ticket for this node (call [`Self::wait_online`] first so the
    /// relay URL and direct addresses are populated).
    pub fn ticket(&self) -> EndpointTicket {
        EndpointTicket::new(self.endpoint.addr())
    }

    /// Local UDP sockets this endpoint is bound to (used to build loopback tickets in tests).
    pub fn bound_sockets(&self) -> Vec<std::net::SocketAddr> {
        self.endpoint.bound_sockets()
    }

    /// Wait up to [`ONLINE_TIMEOUT`] for the home relay / address discovery to settle.
    /// Returns `false` on timeout — the node still works over direct paths.
    pub async fn wait_online(&self) -> bool {
        tokio::time::timeout(ONLINE_TIMEOUT, self.endpoint.online()).await.is_ok()
    }

    /// Poll until the remote endpoint is known to the address-lookup service.
    pub async fn wait_for_remote(&self, id: EndpointId, max_wait: Duration) -> bool {
        tokio::time::timeout(max_wait, async {
            while self.endpoint.remote_info(id).await.is_none() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .is_ok()
    }

    /// Snapshot live connection diagnostics (direct vs relay, RTT ms, remote addr, reconnect count).
    pub fn connection_diagnostics(
        &self,
        conn: &Connection,
        reconnect_count: u64,
    ) -> TransportDiagnostics {
        TransportDiagnostics::from_connection(conn, reconnect_count)
    }

    /// Snapshot best-known transport diagnostics for a remote peer from the endpoint's
    /// address table (without needing a handle to a live [`Connection`]).
    pub async fn remote_diagnostics(
        &self,
        id: EndpointId,
        reconnect_count: u64,
    ) -> TransportDiagnostics {
        let Some(info) = self.endpoint.remote_info(id).await else {
            return TransportDiagnostics::disconnected(Some(id), reconnect_count);
        };
        let selected = info
            .addrs()
            .find(|a| matches!(a.usage(), TransportAddrUsage::Active) && a.addr().is_ip())
            .or_else(|| {
                info.addrs()
                    .find(|a| matches!(a.usage(), TransportAddrUsage::Active))
            })
            .or_else(|| info.addrs().find(|a| a.addr().is_ip()))
            .or_else(|| info.addrs().next());

        let (transport, remote_addr) = match selected {
            Some(addr_info) => (
                TransportKind::from(addr_info.addr()),
                Some(addr_info.addr().to_string()),
            ),
            None => (TransportKind::Unknown, None),
        };
        TransportDiagnostics {
            transport,
            is_direct: transport == TransportKind::Direct,
            is_relay: transport == TransportKind::Relay,
            rtt_ms: None,
            remote_addr,
            remote_id: Some(data_encoding::HEXLOWER.encode(id.as_bytes())),
            reconnect_count,
        }
    }

    pub async fn close(&self) {
        self.endpoint.close().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_file_is_created_private_and_reused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("hub_iroh_secret.key");
        let a = load_or_create_secret(Some(&path)).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.trim().len(), 64, "64-hex like the hub's hub_iroh_secret.key");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let b = load_or_create_secret(Some(&path)).unwrap();
        assert_eq!(a.public(), b.public(), "identity must be stable across loads");
        assert!(matches!(secret_from_env_or_file("LAFTO_TEST_UNSET_VAR_xyz"), Ok(None)));
    }

    #[test]
    fn transport_diagnostics_classifies_direct_relay_and_serializes() {
        let ip_addr: std::net::SocketAddr = "127.0.0.1:4433".parse().unwrap();
        assert_eq!(
            TransportKind::from(&TransportAddr::Ip(ip_addr)),
            TransportKind::Direct
        );
        let relay = iroh_base::RelayUrl::from_str("https://relay.example/").unwrap();
        assert_eq!(
            TransportKind::from(&TransportAddr::Relay(relay)),
            TransportKind::Relay
        );

        let key = SecretKey::generate();
        let diag = TransportDiagnostics::disconnected(Some(key.public()), 3);
        assert_eq!(diag.transport, TransportKind::Unknown);
        assert!(!diag.is_direct && !diag.is_relay);
        assert_eq!(diag.rtt_ms, None);
        assert_eq!(diag.remote_addr, None);
        assert_eq!(diag.reconnect_count, 3);
        assert!(diag.remote_id.as_deref().is_some_and(|s| s.len() == 64));

        let json = serde_json::to_string(&diag).unwrap();
        let back: TransportDiagnostics = serde_json::from_str(&json).unwrap();
        assert_eq!(back, diag);
    }
}
