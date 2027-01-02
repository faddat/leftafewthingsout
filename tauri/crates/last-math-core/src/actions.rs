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

/// Validate a contribution configuration before spawning any background work.
fn validate_contribution_config(
    state: &AppState,
    config: &ContributionConfig,
) -> Result<(), String> {
    if !config.run_llm && !config.run_cpu && !config.run_gpu {
        return Err("Enable at least one engine.".to_string());
    }
    if config.free_only && !config.run_llm {
        return Err("Free online mode requires LLM work.".into());
    }
    if config.free_only
        && !config.run_cpu
        && !config.run_gpu
        && !state.accounts.snapshot().iter().any(|a| {
            a.enabled
                && a.cooldown_until_ms <= crate::accounts::now_ms()
                && crate::llm::free_eligible(a)
        })
    {
        return Err("Check cooldown or enable an OpenRouter API key with openrouter/free or a :free model and no URL override.".into());
    }
    Ok(())
}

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
    validate_contribution_config(state, &config)?;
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
    let hunter = state
        .hunter
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|h| h.stats());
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::AuthMethod;
    use crate::prover::ScaleId;

    fn test_state() -> (tempfile::TempDir, Arc<AppState>) {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::new_for_test(dir.path().into()).unwrap());
        (dir, state)
    }

    fn cfg(run_llm: bool, run_cpu: bool, run_gpu: bool, free_only: bool) -> ContributionConfig {
        ContributionConfig {
            scale: ScaleId::Eco,
            run_llm,
            run_cpu,
            run_gpu,
            free_only,
        }
    }

    #[test]
    fn start_contribution_rejects_no_engines_and_invalid_free_only_modes() {
        let (_dir, state) = test_state();

        let err = start_contribution(&state, cfg(false, false, false, false)).unwrap_err();
        assert_eq!(err, "Enable at least one engine.");
        assert!(state.contribution().is_none());

        let err = start_contribution(&state, cfg(false, true, false, true)).unwrap_err();
        assert_eq!(err, "Free online mode requires LLM work.");
        assert!(state.contribution().is_none());

        // Free-only LLM with no accounts fails validation.
        let err = start_contribution(&state, cfg(true, false, false, true)).unwrap_err();
        assert!(err.contains("OpenRouter API key"));

        // Non-OpenRouter account does not satisfy free-only LLM.
        state
            .accounts
            .add(
                "deepseek",
                "deepseek-reasoner",
                None,
                None,
                AuthMethod::ApiKey,
                "sk-test-deepseek-key-1111",
                "DeepSeek",
                None,
            )
            .unwrap();
        assert!(start_contribution(&state, cfg(true, false, false, true)).is_err());

        // OpenRouter :free model with a URL override is rejected for free-only.
        state
            .accounts
            .add(
                "openrouter",
                "openrouter/free",
                None,
                Some("https://proxy.example.com/v1".into()),
                AuthMethod::ApiKey,
                "sk-or-v1-proxy-override-2222",
                "Proxy OR",
                None,
            )
            .unwrap();
        assert!(start_contribution(&state, cfg(true, false, false, true)).is_err());

        // Canonical OpenRouter free account that is disabled or cooling down is rejected.
        let free_acc = state
            .accounts
            .add(
                "openrouter",
                "openrouter/free",
                None,
                None,
                AuthMethod::ApiKey,
                "sk-or-v1-free-canonical-3333",
                "Canonical OR",
                None,
            )
            .unwrap();
        state.accounts.edit(|p| p.set_enabled(&free_acc.id, false));
        assert!(start_contribution(&state, cfg(true, false, false, true)).is_err());

        state.accounts.edit(|p| {
            p.set_enabled(&free_acc.id, true);
            p.mark_rate_limited(&free_acc.id, 60_000, crate::accounts::now_ms());
        });
        assert!(start_contribution(&state, cfg(true, false, false, true)).is_err());
    }

    #[test]
    fn validate_contribution_accepts_ready_free_account_and_hybrid_modes() {
        let (_dir, state) = test_state();

        // Hybrid free_only + CPU passes validation even without a ready free LLM account.
        assert!(validate_contribution_config(&state, &cfg(true, true, false, true)).is_ok());

        // Adding a ready canonical OpenRouter free API-key account enables LLM-only free mode.
        state
            .accounts
            .add(
                "openrouter",
                "openrouter/free",
                None,
                None,
                AuthMethod::ApiKey,
                "sk-or-v1-ready-free-4444",
                "Ready OR Free",
                None,
            )
            .unwrap();
        assert!(validate_contribution_config(&state, &cfg(true, false, false, true)).is_ok());
    }

    #[test]
    fn status_snapshot_summarizes_accounts_gpu_and_contribution_lifecycle() {
        let (_dir, state) = test_state();

        let initial = status_snapshot(&state);
        assert!(!initial.running);
        assert!(initial.stats.is_none());
        assert!(initial.hunter.is_none());
        assert!(initial.accounts.is_empty());
        assert_eq!(initial.accounts_ready, 0);
        assert_eq!(initial.gpu_description, "probing…");

        let ready = state
            .accounts
            .add(
                "openrouter",
                "openrouter/free",
                None,
                None,
                AuthMethod::ApiKey,
                "sk-or-v1-snap-ready-1111",
                "Ready",
                None,
            )
            .unwrap();
        let disabled = state
            .accounts
            .add(
                "openrouter",
                "openrouter/free",
                None,
                None,
                AuthMethod::ApiKey,
                "sk-or-v1-snap-disabled-2222",
                "Disabled",
                None,
            )
            .unwrap();
        let cooling = state
            .accounts
            .add(
                "openrouter",
                "openrouter/free",
                None,
                None,
                AuthMethod::ApiKey,
                "sk-or-v1-snap-cooling-3333",
                "Cooling",
                None,
            )
            .unwrap();
        state.accounts.edit(|p| {
            p.set_enabled(&disabled.id, false);
            p.mark_rate_limited(&cooling.id, 60_000, crate::accounts::now_ms());
        });
        let _ = state.gpu_info.set("Metal · Test GPU".into());

        let populated = status_snapshot(&state);
        assert_eq!(populated.accounts.len(), 3);
        assert_eq!(populated.accounts_ready, 1);
        assert_eq!(populated.gpu_description, "Metal · Test GPU");
        assert!(populated.accounts.iter().any(|a| a.id == ready.id));

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            start_contribution(&state, cfg(false, true, false, false)).unwrap();
            let active = status_snapshot(&state);
            assert!(active.running);
            assert!(active.contribution.is_some());

            stop_contribution(&state);
            let stopped = status_snapshot(&state);
            assert!(!stopped.running);
            assert!(stopped.contribution.is_none());
            assert!(stopped.hunter.is_none());
        });
    }
}
