//! [`MeshNode`]: an Iroh endpoint with a persistent Ed25519 identity.
//!
//! Identity persistence is what keeps a node's ticket stable across restarts. We read and
//! write the *same* files the Python hub already uses (`$IROH_SECRET` env var or a
//! 64-hex `hub_iroh_secret.key` file with mode 0600), so a Tauri app and `iroh_mesh.sh hub`
//! can share one identity on the same machine without clobbering each other.

use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;

use iroh::{endpoint::presets, Endpoint, EndpointAddr, SecretKey};
use iroh_base::EndpointId;
use iroh_tickets::endpoint::EndpointTicket;
use tracing::{debug, info};

use crate::ticket::ONLINE_TIMEOUT;
use crate::{GATEWAY_ALPNS, Result};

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
}
