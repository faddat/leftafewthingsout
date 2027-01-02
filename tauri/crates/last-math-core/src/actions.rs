//! Framework-independent contribution actions shared by graphical and terminal
//! frontends. Frontends own their runtime and presentation; snapshots do no I/O.

use std::sync::Arc;

use crate::{
    accounts::Account,
    hunter::HunterStats,
    mesh::MeshStatus,
    prover::{Contribution, ContributionConfig, Stats},
    state::AppState,
};

/// Start using the same validation and controller installation as the GUI.
///
/// The caller must enter the application's async runtime before invoking this
/// action, because `prover::start` schedules background tasks. Hub leases remain
/// background work; this action does not synchronously fetch them. Replacing a
/// contribution retains `AppState::set_contribution`'s cancellation behavior.
pub fn start_contribution(
    state: &Arc<AppState>,
    config: ContributionConfig,
) -> Result<(), String> {
    if !config.run_llm && !config.run_cpu && !config.run_gpu {
        return Err("Enable at least one engine.".to_string());
    }
    if config.free_only && !config.run_llm {
        return Err("Free online mode requires LLM work.".into());
    }
    if config.free_only && !config.run_cpu && !config.run_gpu
        && !state.accounts.snapshot().iter().any(|a| a.enabled && a.cooldown_until_ms <= crate::accounts::now_ms() && crate::llm::free_eligible(a))
    {
        return Err("Check cooldown or enable an OpenRouter API key with openrouter/free or a :free model and no URL override.".into());
    }
    let contribution = crate::prover::start(state, config);
    state.set_contribution(Some(contribution));
    Ok(())
}

/// Cancel the current contribution and stop its CPU hunter, exactly as `/stop`.
pub fn stop_contribution(state: &Arc<AppState>) {
    state.stop_contribution();
}

/// Local status values used by the existing status page. These independently
/// sampled fields are not a transactional snapshot of concurrently running work.
#[derive(serde::Serialize)]
pub struct StatusSnapshot {
    /// Controller retained for the GUI's existing recent-log rendering. It is
    /// excluded from serialized snapshots; no controller internals are exposed.
    #[serde(skip)]
    pub contribution: Option<Arc<Contribution>>,
    pub stats: Option<Stats>,
    pub running: bool,
    pub hunter: Option<HunterStats>,
    pub mesh: MeshStatus,
    pub accounts: Vec<Account>,
    pub accounts_ready: usize,
    pub gpu_description: String,
    pub now_ms: u64,
}

/// Read already-held state without opening credentials, probing hardware,
/// consuming notices, starting engines, or refreshing the hub over the network.
pub fn status_snapshot(state: &Arc<AppState>) -> StatusSnapshot {
    let contribution = state.contribution();
    let stats = contribution.as_ref().map(|c| c.stats());
    let running = stats.as_ref().is_some_and(|s| s.running);
    let hunter = state.hunter.lock().ok().and_then(|g| g.as_ref().map(|h| h.stats()));
    let mesh = state.mesh.status();
    let accounts = state.accounts.snapshot();
    let now_ms = crate::accounts::now_ms();
    let accounts_ready = accounts.iter()
        .filter(|a| a.enabled && a.cooldown_until_ms <= now_ms)
        .count();
    let gpu_description = state.gpu_info.get().cloned().unwrap_or_else(|| "probing…".into());
    StatusSnapshot {
        contribution,
        stats,
        running,
        hunter,
        mesh,
        accounts,
        accounts_ready,
        gpu_description,
        now_ms,
    }
}
