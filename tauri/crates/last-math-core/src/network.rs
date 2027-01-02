//! Shared hub and Iroh application actions. No GUI types, rendering, or event-loop assumptions.
use crate::{
    hunter,
    state::{AppState, TUNNEL_BASE},
    swarm::{self, Invite, PublicNodeClient},
};
use std::{collections::BTreeSet, sync::Weak, time::Duration};

/// Versioned discovery location. Only this reviewed asset digest is accepted.
pub const PUBLIC_TICKET_URL: &str =
    "https://github.com/faddat/leftafewthingsout/releases/download/public-iroh-v2/public.ticket";
const PUBLIC_TICKET_SHA256: &str =
    "8795914c71b5d7d624e651701e29b282ae523d06ff81b1095f1a26b155e83f2a";
const PUBLIC_TICKET_MAX_BYTES: usize = 8192;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum PublicJoinStatus {
    #[default]
    Idle,
    Connecting,
    Joined,
    Failed(String),
}

fn public_joins(
) -> &'static std::sync::Mutex<std::collections::HashMap<std::path::PathBuf, PublicJoinStatus>> {
    static JOINS: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<std::path::PathBuf, PublicJoinStatus>>,
    > = std::sync::OnceLock::new();
    JOINS.get_or_init(Default::default)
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

async fn download_public_ticket() -> Result<String, String> {
    let client = reqwest::Client::builder()
        .https_only(true)
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(25))
        .redirect(reqwest::redirect::Policy::limited(5))
        .build()
        .map_err(|_| "Could not initialize public gateway discovery.")?;
    let mut response = client
        .get(PUBLIC_TICKET_URL)
        .send()
        .await
        .map_err(|_| {
            "Could not download the public gateway ticket. Check your connection and retry."
        })?
        .error_for_status()
        .map_err(|_| "The public gateway release is unavailable. Retry later.")?;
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
    checked_public_ticket(&bytes, PUBLIC_TICKET_SHA256)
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
        let ticket = download_public_ticket().await?;
        if state.hub_config() != initial {
            return Err("Hub settings changed during discovery. Existing settings were kept.".into());
        }
        attempt.owns_tunnel = true;
        let mesh = state.mesh.connect(&ticket, "auto", None).await
            .map_err(|_| "Could not connect to the pinned public gateway over Iroh. Retry or use manual connection settings.")?;
        if !mesh.online {
            state.mesh.stop_tunnel();
            return Err("The public gateway tunnel opened, but its hub is unavailable. Retry later.".into());
        }
        let health = swarm::fetch_health(TUNNEL_BASE).await;
        if !health.as_ref().is_ok_and(public_health_ready) {
            state.mesh.stop_tunnel();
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
    health["ok"] == true && health["scope"] == "public"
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
                    swarm::fetch_health(&hub_url).await?;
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
                state.mark_hub_dirty();
                return Ok(ConnectOutcome::DirectHttpSaved);
            }
        },
    };
    if probe_only {
        state.mesh.probe(&ticket).await?;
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
    state.mesh.connect(&ticket, mode, None).await?;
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
    let health = swarm::fetch_health(&url).await;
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
}
