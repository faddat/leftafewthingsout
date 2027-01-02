//! Shared hub and Iroh application actions. No GUI types, rendering, or event-loop assumptions.
use crate::{
    hunter,
    state::{AppState, TUNNEL_BASE},
    swarm::{self, Invite, PublicNodeClient},
};
use std::{collections::BTreeSet, sync::Weak, time::Duration};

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
    let url = hub_url.trim();
    if !url.is_empty() {
        PublicNodeClient::new(url)?;
    }
    let mut config = state.hub_config();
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
    if state.hub_url().as_deref() != Some(url.as_str()) {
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
