//! Shared Tauri state.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use sha2::Digest;
use tokio_util::sync::CancellationToken;

use crate::accounts::AccountStore;
use crate::hunter::HunterEngine;
use crate::mesh::MeshService;
use crate::prover::Contribution;
use crate::secrets::SecretBackend;
use crate::swarm::{
    ComputeGuard, DeviceResourceState, MobileResourcePolicy, PublicNodeCredentials,
    SwarmGateStatus,
};

/// Hub connection as the user set it up. No secrets here: the hub-issued `node_token` lives in
/// the keychain under [`HUB_TOKEN_SECRET`].
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct HubConfig {
    /// `http(s)` base URL — a LAN/Tailscale hub or the loopback Iroh tunnel ([`TUNNEL_BASE`]).
    pub hub_url: Option<String>,
    /// Stable per-install peer id for heartbeats and lane derivation (`tauri-<hex>`).
    pub peer_id: String,
    pub node_id: Option<String>,
    pub handle: String,
    pub payout_address: Option<String>,
    pub label: Option<String>,
    /// The Iroh ticket this hub was reached through, if any (never logged in full).
    pub iroh_ticket: Option<String>,
}

pub const HUB_TOKEN_SECRET: &str = "hub.node-token";
/// Loopback tunnel the embedded Iroh node opens to the hub (see `crates/iroh-mesh`).
pub const TUNNEL_BASE: &str = "http://127.0.0.1:17420";

/// Last hub answers, refreshed in the background so the script-free Hub page never blocks.
#[derive(Clone, Debug, Default, Serialize)]
pub struct HubSnapshot {
    pub economics: Option<crate::swarm::ProtocolEconomics>,
    pub coordinator: Option<serde_json::Value>,
    pub rows: Vec<crate::swarm::LeaderboardEntry>,
    pub health: Option<serde_json::Value>,
    pub ledger_length: u64,
    pub ledger_head: String,
    pub last_error: Option<String>,
    pub last_refresh_ms: u64,
}

/// Hub settings + cached hub data + a one-shot notice, shareable as an `Arc` into background tasks.
pub struct HubSettings {
    config: Mutex<HubConfig>,
    path: PathBuf,
    snapshot: Mutex<HubSnapshot>,
    dirty: AtomicBool,
    notice: Mutex<Option<(bool, String)>>,
}

impl HubSettings {
    fn load(path: PathBuf) -> Self {
        let mut config: HubConfig = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        if config.peer_id.is_empty() {
            let seed = format!("{}-{}", std::process::id(), crate::hunter::now_ms());
            let digest = hex::encode(sha2::Sha256::digest(seed.as_bytes()));
            let suffix = digest.get(..10).unwrap_or(&digest);
            config.peer_id = format!("tauri-{suffix}");
        }
        Self { config: Mutex::new(config), path, snapshot: Mutex::new(HubSnapshot::default()), dirty: AtomicBool::new(true), notice: Mutex::new(None) }
    }

    /// Background tasks report here; the next page render shows and clears it.
    pub fn set_notice(&self, ok: bool, text: impl Into<String>) {
        *self.notice.lock().unwrap_or_else(|e| e.into_inner()) = Some((ok, text.into()));
    }

    pub fn take_notice(&self) -> Option<(bool, String)> {
        self.notice.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    pub fn get(&self) -> HubConfig {
        self.config.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn update(&self, f: impl FnOnce(&mut HubConfig)) -> Result<(), String> {
        let mut guard = self.config.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut guard);
        let json = serde_json::to_string_pretty(&*guard).map_err(|e| e.to_string())?;
        std::fs::write(&self.path, json).map_err(|e| format!("save hub config: {e}"))
    }

    pub fn snapshot(&self) -> HubSnapshot {
        self.snapshot.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn set_snapshot(&self, s: HubSnapshot) {
        *self.snapshot.lock().unwrap_or_else(|e| e.into_inner()) = s;
    }

    /// Ask the background refresher to poll the hub again right away.
    pub fn mark_dirty(&self) {
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub fn take_dirty(&self) -> bool {
        self.dirty.swap(false, Ordering::Relaxed)
    }
}

/// Combined snapshot of the mobile resource policy, device telemetry, and gate status.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComputeGuardSnapshot {
    pub policy: MobileResourcePolicy,
    pub device: DeviceResourceState,
    pub status: SwarmGateStatus,
}

pub struct AppState {
    _profile_lock: Option<std::fs::File>,
    pub data_dir: PathBuf,
    pub hunter: Mutex<Option<Arc<HunterEngine>>>,
    pub mesh: Arc<MeshService>,
    pub secret_backend: SecretBackend,
    pub started_at: Instant,
    /// Filled once by the startup probe thread (`commands::spawn_gpu_probe`), with the outcome
    /// either way; nothing else ever initialises wgpu.
    pub gpu: std::sync::OnceLock<Result<Arc<crate::gpu::GpuHunter>, String>>,
    /// One-line description of the probe outcome for the Status page.
    pub gpu_info: std::sync::OnceLock<String>,
    pub accounts: Arc<AccountStore>,
    pub hub: Arc<HubSettings>,
    /// Shared thermal/battery/metered-network guard for mobile and desktop compute loops.
    pub compute_guard: Arc<ComputeGuard>,
    shutdown_token: CancellationToken,
    contribution: Mutex<Option<Arc<Contribution>>>,
    pending_leases: Mutex<(Option<u128>, Option<u64>)>,
}

impl AppState {
    pub fn new(data_dir: std::path::PathBuf) -> Result<Self, String> {
        let mut state = Self::open_without_probe(data_dir)?;
        state.secret_backend = crate::secrets::backend();
        Ok(state)
    }

    /// Local status and terminal startup must not write a probe into the OS keychain.
    pub fn open_without_probe(data_dir: PathBuf) -> Result<Self, String> {
        std::fs::create_dir_all(&data_dir).map_err(|e| format!("app data dir: {e}"))?;
        // Both frontends persist the same accounts, mesh identity and hub settings.
        let lock = std::fs::OpenOptions::new()
            .read(true).write(true).create(true).truncate(false)
            .open(data_dir.join("runtime.lock"))
            .map_err(|e| format!("Cannot open profile lock: {e}"))?;
        lock.try_lock().map_err(|_| "Cannot lock profile. Close the other interface and retry.".to_owned())?;
        crate::secrets::init(data_dir.clone());
        let mesh = MeshService::new(data_dir.join("iroh_identity.key"))?;
        let accounts = AccountStore::load(data_dir.join("accounts.json"));
        let hub = Arc::new(HubSettings::load(data_dir.join("hub.json")));
        Ok(Self {
            _profile_lock: Some(lock),
            data_dir,
            hunter: Mutex::new(None),
            mesh: Arc::new(mesh),
            secret_backend: SecretBackend { kind: "unknown", secure: false, detail: "Not probed".into() },
            started_at: Instant::now(),
            gpu: std::sync::OnceLock::new(),
            gpu_info: std::sync::OnceLock::new(),
            accounts: Arc::new(accounts),
            hub,
            compute_guard: Arc::new(ComputeGuard::default()),
            shutdown_token: CancellationToken::new(),
            contribution: Mutex::new(None),
            pending_leases: Mutex::new((None, None)),
        })
    }

    /// Test construction: in-memory credential store and a fixed backend descriptor, so a
    /// `cargo test` never touches the developer's keychain.
    #[cfg(any(test, feature = "test-support"))]
    pub fn new_for_test(data_dir: std::path::PathBuf) -> Result<Self, String> {
        std::fs::create_dir_all(&data_dir).map_err(|e| format!("app data dir: {e}"))?;
        let mesh = MeshService::new(data_dir.join("iroh_identity.key"))?;
        let accounts = AccountStore::in_memory(data_dir.join("accounts.json"));
        let hub = Arc::new(HubSettings::load(data_dir.join("hub.json")));
        Ok(Self {
            _profile_lock: None,
            data_dir,
            hunter: Mutex::new(None),
            mesh: Arc::new(mesh),
            secret_backend: SecretBackend { kind: "file", secure: false, detail: "test".into() },
            started_at: Instant::now(),
            gpu: std::sync::OnceLock::new(),
            gpu_info: std::sync::OnceLock::new(),
            accounts: Arc::new(accounts),
            hub,
            compute_guard: Arc::new(ComputeGuard::default()),
            shutdown_token: CancellationToken::new(),
            contribution: Mutex::new(None),
            pending_leases: Mutex::new((None, None)),
        })
    }

    // ───────────── compute guard & resource policy ─────────────

    pub fn compute_guard(&self) -> Arc<ComputeGuard> {
        Arc::clone(&self.compute_guard)
    }

    pub fn compute_guard_status(&self) -> SwarmGateStatus {
        self.compute_guard.status()
    }

    pub fn compute_guard_snapshot(&self) -> ComputeGuardSnapshot {
        ComputeGuardSnapshot {
            policy: self.compute_guard.policy(),
            device: self.compute_guard.device_state(),
            status: self.compute_guard.status(),
        }
    }

    pub fn resource_policy(&self) -> MobileResourcePolicy {
        self.compute_guard.policy()
    }

    pub fn set_resource_policy(&self, policy: MobileResourcePolicy) -> SwarmGateStatus {
        self.compute_guard.set_policy(policy.clone());
        if let Some(active) = self.contribution() {
            if !Arc::ptr_eq(&active.guard, &self.compute_guard) {
                active.guard.set_policy(policy);
            }
        }
        self.compute_guard.status()
    }

    pub fn device_resource_state(&self) -> DeviceResourceState {
        self.compute_guard.device_state()
    }

    pub fn update_device_resource_state(&self, device: DeviceResourceState) -> SwarmGateStatus {
        self.compute_guard.update_device_state(device);
        if let Some(active) = self.contribution() {
            if !Arc::ptr_eq(&active.guard, &self.compute_guard) {
                active.guard.update_device_state(device);
            }
        }
        self.compute_guard.status()
    }

    pub fn set_compute_guard_override(&self, override_pause: bool) -> SwarmGateStatus {
        self.compute_guard.set_override(override_pause);
        if let Some(active) = self.contribution() {
            if !Arc::ptr_eq(&active.guard, &self.compute_guard) {
                active.guard.set_override(override_pause);
            }
        }
        self.compute_guard.status()
    }

    // ───────────── lifecycle & contribution ─────────────

    pub fn shutdown_token(&self) -> CancellationToken {
        self.shutdown_token.clone()
    }

    pub fn is_shutting_down(&self) -> bool {
        self.shutdown_token.is_cancelled()
    }

    /// Background tasks report here; the next page render shows and clears it.
    pub fn set_notice(&self, ok: bool, text: impl Into<String>) {
        self.hub.set_notice(ok, text);
    }

    pub fn take_notice(&self) -> Option<(bool, String)> {
        self.hub.take_notice()
    }

    pub fn contribution(&self) -> Option<Arc<Contribution>> {
        self.contribution.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn set_contribution(&self, c: Option<Arc<Contribution>>) {
        if self.shutdown_token.is_cancelled() {
            if let Some(incoming) = c {
                incoming.cancel();
            }
            let existing = self.contribution.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(old) = existing {
                old.cancel();
            }
            return;
        }
        let previous = {
            let mut guard = self.contribution.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::replace(&mut *guard, c)
        };
        if let Some(old) = previous {
            old.cancel();
        }
    }

    pub fn stop_contribution(&self) {
        let active = self.contribution.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(old) = active {
            old.cancel();
        }
        let hunter = self.hunter.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(h) = hunter {
            h.stop();
        }
    }

    /// Gracefully stop active contribution loops, CPU hunter threads, and mesh tunnel,
    /// and cancel the app-level shutdown token. Idempotent across repeated calls.
    pub fn shutdown(&self) {
        self.shutdown_token.cancel();
        self.stop_contribution();
        self.mesh.stop_tunnel();
    }

    /// Async graceful shutdown that also awaits completion of tracked contribution tasks.
    pub async fn shutdown_async(&self) {
        self.shutdown_token.cancel();
        let active = self.contribution.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(old) = active {
            old.shutdown().await;
        }
        let hunter = self.hunter.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(h) = hunter {
            h.stop();
        }
        self.mesh.stop_tunnel();
    }

    // ───────────── hub ─────────────

    pub fn hub_config(&self) -> HubConfig {
        self.hub.get()
    }

    pub fn set_hub_config(&self, cfg: HubConfig) -> Result<(), String> {
        self.hub.update(|h| *h = cfg)
    }

    pub fn hub_url(&self) -> Option<String> {
        self.hub.get().hub_url.filter(|u| !u.trim().is_empty())
    }

    pub fn peer_id(&self) -> String {
        let h = self.hub.get();
        if h.peer_id.is_empty() { "tauri-mobile".into() } else { h.peer_id }
    }

    pub fn handle(&self) -> String {
        self.hub.get().handle
    }

    pub fn hub_snapshot(&self) -> HubSnapshot {
        self.hub.snapshot()
    }

    pub fn mark_hub_dirty(&self) {
        self.hub.mark_dirty();
    }

    /// Hub-issued credentials, token read from the keychain.
    pub fn public_credentials(&self) -> Option<PublicNodeCredentials> {
        let h = self.hub.get();
        let node_id = h.node_id?;
        let node_token = crate::secrets::get(HUB_TOKEN_SECRET).ok().flatten().filter(|t| !t.trim().is_empty())?;
        Some(PublicNodeCredentials { node_id, node_token, handle: h.handle.clone(), payout_address: h.payout_address.clone() })
    }

    pub fn set_public_credentials(&self, creds: &PublicNodeCredentials) -> Result<(), String> {
        crate::secrets::set(HUB_TOKEN_SECRET, &creds.node_token).map_err(|e| e.to_string())?;
        self.hub.update(|h| {
            h.node_id = Some(creds.node_id.clone());
            h.handle = creds.handle.clone();
            h.payout_address = creds.payout_address.clone();
        })
    }

    pub fn clear_public_credentials(&self) -> Result<(), String> {
        let _ = crate::secrets::delete(HUB_TOKEN_SECRET);
        self.hub.update(|h| h.node_id = None)
    }

    /// This device's disjoint 100M-wide lane at 50B+ (FNV-1a of the peer id).
    pub fn device_cursors(&self) -> (u128, u64) {
        crate::swarm::derive_disjoint_cursors(&self.peer_id())
    }

    pub fn set_pending_leases(&self, a: Option<u128>, b: Option<u64>) {
        *self.pending_leases.lock().unwrap_or_else(|e| e.into_inner()) = (a, b);
    }

    pub fn pending_leases(&self) -> (Option<u128>, Option<u64>) {
        self.pending_leases.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prover::{ContributionConfig, ScaleId};
    use crate::swarm::{ComputePauseReason, ThermalLevel};

    fn test_state() -> (tempfile::TempDir, Arc<AppState>) {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = Arc::new(AppState::new_for_test(dir.path().to_path_buf()).expect("test state"));
        (dir, state)
    }

    #[test]
    fn compute_guard_status_policy_and_override_roundtrip() {
        let (_dir, state) = test_state();

        let initial = state.compute_guard_snapshot();
        assert!(!initial.status.compute_paused);
        assert!(!initial.status.network_paused);
        assert!(!initial.status.overridden);
        assert_eq!(initial.status.status_label, "active");

        let throttled = state.update_device_resource_state(DeviceResourceState {
            on_battery: true,
            battery_pct: Some(20),
            thermal_level: ThermalLevel::Serious,
            metered_network: true,
        });
        assert!(throttled.compute_paused);
        assert!(throttled.network_paused);
        assert_eq!(
            throttled.pause_reason,
            Some(ComputePauseReason::ThermalThrottling {
                current: ThermalLevel::Serious,
                max_allowed: ThermalLevel::Fair,
            })
        );

        let overridden = state.set_compute_guard_override(true);
        assert!(!overridden.compute_paused);
        assert!(!overridden.network_paused);
        assert!(overridden.overridden);
        assert_eq!(overridden.status_label, "active (override)");

        let resumed_guard = state.set_compute_guard_override(false);
        assert!(resumed_guard.compute_paused);
        assert!(resumed_guard.network_paused);
        assert!(!resumed_guard.overridden);

        let relaxed = MobileResourcePolicy {
            allow_on_battery: true,
            min_battery_pct: 10,
            max_thermal_level: ThermalLevel::Serious,
            allow_metered_network: true,
            override_pause: false,
        };
        let after_policy = state.set_resource_policy(relaxed.clone());
        assert_eq!(state.resource_policy(), relaxed);
        assert!(!after_policy.compute_paused);
        assert!(!after_policy.network_paused);
    }

    #[tokio::test]
    async fn stop_contribution_and_shutdown_lifecycle() {
        let (_dir, state) = test_state();
        let cfg = ContributionConfig {
            scale: ScaleId::Eco,
            free_only: false,
            run_llm: false,
            run_cpu: true,
            run_gpu: false,
        };

        // Start a contribution with a separate guard (matching `prover::start`) and verify
        // policy/override changes on AppState propagate cleanly into the active contribution.
        let first = crate::prover::start(&state, cfg.clone());
        state.set_contribution(Some(first.clone()));
        assert!(state.contribution().is_some());

        let _ = state.update_device_resource_state(DeviceResourceState {
            on_battery: true,
            battery_pct: Some(15),
            thermal_level: ThermalLevel::Nominal,
            metered_network: false,
        });
        assert!(first.guard.should_pause_compute());
        let _ = state.set_compute_guard_override(true);
        assert!(!first.guard.should_pause_compute());

        // `stop_contribution` cancels active contribution + child tokens and stops the hunter,
        // while keeping `shutdown_token` alive so new contributions can still start.
        state.stop_contribution();
        assert!(state.contribution().is_none());
        assert!(first.stop.is_cancelled());
        assert!(first.hub_stop.is_cancelled());
        assert!(first.compute_stop.is_cancelled());
        assert!(first.llm_stop.is_cancelled());
        assert!(state.hunter.lock().unwrap_or_else(|e| e.into_inner()).is_none());
        assert!(!state.is_shutting_down());
        first.shutdown().await;

        // Start a second contribution under `shutdown_token` + shared `compute_guard`, then shut down.
        let second = crate::prover::start_with_options(
            &state,
            cfg.clone(),
            Some(state.shutdown_token()),
            state.compute_guard(),
        );
        state.set_contribution(Some(second.clone()));
        state.shutdown_async().await;

        assert!(state.is_shutting_down());
        assert!(state.contribution().is_none());
        assert!(second.stop.is_cancelled());
        assert!(second.compute_stop.is_cancelled());
        assert_eq!(second.active_tasks(), 0);
        assert!(state.hunter.lock().unwrap_or_else(|e| e.into_inner()).is_none());

        // Calling shutdown again is idempotent, and late contributions are cancelled immediately.
        state.shutdown();
        let late = crate::prover::start(&state, cfg);
        state.set_contribution(Some(late.clone()));
        assert!(state.contribution().is_none());
        assert!(late.stop.is_cancelled());
        late.shutdown().await;
        drop(first);
        drop(second);
        drop(late);
        // AppState owns MeshService (which holds its own tokio Runtime); drop off the async worker.
        tokio::task::spawn_blocking(move || drop(state))
            .await
            .expect("drop test state");
    }
}
