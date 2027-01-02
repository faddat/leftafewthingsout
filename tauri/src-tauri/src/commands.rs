//! Tauri commands — the only surface the webview has to Rust.
//!
//! Everything secret stays here: LLM keys live in the OS keychain via [`crate::secrets`],
//! the hub is reached over Iroh via [`crate::mesh`], and the hunters run on native threads /
//! the GPU. The frontend never sees a raw Iroh ticket in logs (`redact`).

use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use tauri::{Emitter, Manager, State};

use crate::fees::{self, FeeSplit};
use crate::hunter::{Hit, HunterConfig, HunterStats};
use crate::compute;
pub use crate::compute::GpuDispatch;
use crate::mesh::{IrohHttpCall, IrohHttpResult, MeshStatus};
use crate::secrets::{self, SecretBackend};
use crate::state::{AppState, ComputeGuardSnapshot};
use crate::swarm::{DeviceResourceState, MobileResourcePolicy, SwarmGateStatus};

#[derive(Clone, Debug, Serialize)]
pub struct AppInfo {
    pub name: &'static str,
    pub version: &'static str,
    pub platform: &'static str,
    pub arch: &'static str,
    pub cpu_cores: usize,
    pub data_dir: String,
    pub uptime_sec: u64,
    pub secret_backend: SecretBackend,
    pub fee: FeeSplit,
    pub gpu_feature: bool,
    pub aa_models: usize,
}

#[tauri::command]
pub fn app_info(state: State<'_, Arc<AppState>>) -> AppInfo {
    AppInfo {
        name: "LeftAFewThingsOut",
        version: env!("CARGO_PKG_VERSION"),
        platform: std::env::consts::OS,
        arch: std::env::consts::ARCH,
        cpu_cores: std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1),
        data_dir: state.data_dir.display().to_string(),
        uptime_sec: state.started_at.elapsed().as_secs(),
        secret_backend: state.secret_backend.clone(),
        fee: fees::schedule(),
        gpu_feature: cfg!(feature = "gpu"),
        aa_models: crate::catalog::model_count(),
    }
}

// ───────────────────────────── CPU hunter ─────────────────────────────

#[tauri::command]
pub fn hunter_start(state: State<'_, Arc<AppState>>, config: HunterConfig) -> HunterStats {
    compute::hunter_start(&state, config)
}

#[tauri::command]
pub fn hunter_stop(state: State<'_, Arc<AppState>>) -> HunterStats {
    compute::hunter_stop(&state)
}

#[tauri::command]
pub fn hunter_stats(state: State<'_, Arc<AppState>>) -> HunterStats {
    compute::hunter_stats(&state)
}

#[tauri::command]
pub fn hunter_set_cursors(state: State<'_, Arc<AppState>>, a000215: Option<String>, a085053: Option<String>) -> HunterStats {
    compute::hunter_set_cursors(&state, a000215, a085053)
}

#[tauri::command]
pub fn hunter_set_duty(state: State<'_, Arc<AppState>>, pct: u8) -> HunterStats {
    compute::hunter_set_duty(&state, pct)
}

#[tauri::command]
pub fn hunter_take_hits(state: State<'_, Arc<AppState>>) -> Vec<Hit> {
    compute::hunter_take_hits(&state)
}

/// Polls hits + stats and pushes them to the webview as events (no polling from JS needed).
pub fn spawn_hunter_pump(app: tauri::AppHandle) {
    let shutdown = app
        .try_state::<Arc<AppState>>()
        .map(|s| s.shutdown_token());
    tauri::async_runtime::spawn(async move {
        let mut tick = 0u32;
        loop {
            match &shutdown {
                Some(token) => {
                    tokio::select! {
                        biased;
                        _ = token.cancelled() => break,
                        _ = tokio::time::sleep(Duration::from_millis(1000)) => {}
                    }
                }
                None => tokio::time::sleep(Duration::from_millis(1000)).await,
            }
            let Some(state) = app.try_state::<Arc<AppState>>() else { break };
            if state.is_shutting_down() {
                break;
            }
            let hits: Vec<Hit> = compute::hunter_take_hits(&state);
            for h in hits {
                let _ = app.emit("hunter-hit", &h);
            }
            tick = tick.wrapping_add(1);
            if tick % 3 == 0 {
                let stats = compute::with_hunter(&state, |h| Some(h.stats()), None);
                if let Some(s) = stats {
                    let _ = app.emit("hunter-progress", s);
                }
            }
        }
    });
}

/// Initialise the GPU exactly once, on its own thread, and describe it for the Status page.
///
/// This thread is the only place wgpu is ever initialised: pages, the protocol handler and the
/// prover only read the result from [`AppState::gpu`]. The outcome is cached either way, so a
/// machine without a usable GPU is not re-probed by every Start and every GPU lane tick.
///
/// Every way this can fail is an `Err` string (`gpu.rs` compiles the kernels inside error
/// scopes and installs a logging error handler): the release profile aborts on panic, so a GPU
/// problem must never reach one.
pub fn spawn_gpu_probe(app: tauri::AppHandle) {
    std::thread::Builder::new()
        .name("lafto-gpu-probe".into())
        .spawn(move || {
            let Some(state) = app.try_state::<Arc<AppState>>() else { return };
            compute::initialize_gpu(&state);
        })
        .ok();
}

// ───────────────────────────── GPU ─────────────────────────────

/// Read the cached core probe; never initialise a GPU on the command thread.
#[tauri::command]
pub fn gpu_probe(state: State<'_, Arc<AppState>>) -> crate::gpu::GpuProbe {
    compute::gpu_probe(&state)
}

#[tauri::command]
pub async fn gpu_dispatch(state: State<'_, Arc<AppState>>, req: GpuDispatch) -> Result<crate::gpu::GpuBatch, String> {
    #[cfg(feature = "gpu")]
    {
        let state = Arc::clone(state.inner());
        // The dispatch blocks on GPU readback: scheduling belongs to the UI adapter.
        tauri::async_runtime::spawn_blocking(move || compute::gpu_dispatch(&state, req))
            .await
            .map_err(|e| e.to_string())?
    }
    #[cfg(not(feature = "gpu"))]
    {
        compute::gpu_dispatch(&state, req)
    }
}

// ───────────────────────────── secrets ─────────────────────────────

#[tauri::command]
pub fn secrets_backend(state: State<'_, Arc<AppState>>) -> SecretBackend {
    state.secret_backend.clone()
}

#[tauri::command]
pub fn secret_set(name: String, value: String) -> Result<SecretBackend, String> {
    secrets::set(&name, &value).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn secret_get(name: String) -> Result<Option<String>, String> {
    secrets::get(&name).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn secret_delete(name: String) -> Result<(), String> {
    secrets::delete(&name).map_err(|e| e.to_string())
}

// ───────────────────────────── fees ─────────────────────────────

#[tauri::command]
pub fn fees_split(gross_points: f64, fee_bps: Option<u64>) -> FeeSplit {
    fees::split(gross_points, fee_bps.unwrap_or(fees::FEE_BPS))
}

// ───────────────────────────── compute guard / mobile resource policy ─────────────────────────────

#[tauri::command]
pub fn compute_guard_status(state: State<'_, Arc<AppState>>) -> SwarmGateStatus {
    state.compute_guard_status()
}

#[tauri::command]
pub fn compute_guard_snapshot(state: State<'_, Arc<AppState>>) -> ComputeGuardSnapshot {
    state.compute_guard_snapshot()
}

#[tauri::command]
pub fn compute_guard_policy(state: State<'_, Arc<AppState>>) -> MobileResourcePolicy {
    state.resource_policy()
}

#[tauri::command]
pub fn compute_guard_set_policy(
    state: State<'_, Arc<AppState>>,
    policy: MobileResourcePolicy,
) -> SwarmGateStatus {
    state.set_resource_policy(policy)
}

#[tauri::command]
pub fn compute_guard_set_override(
    state: State<'_, Arc<AppState>>,
    override_pause: bool,
) -> SwarmGateStatus {
    state.set_compute_guard_override(override_pause)
}

#[tauri::command]
pub fn compute_guard_update_device(
    state: State<'_, Arc<AppState>>,
    device: DeviceResourceState,
) -> SwarmGateStatus {
    state.update_device_resource_state(device)
}

// ───────────────────────────── Iroh mesh ─────────────────────────────

#[tauri::command]
pub fn iroh_status(state: State<'_, Arc<AppState>>) -> MeshStatus {
    state.mesh.status()
}

#[tauri::command]
pub async fn iroh_connect(state: State<'_, Arc<AppState>>, ticket: String, mode: Option<String>, bind: Option<String>) -> Result<MeshStatus, String> {
    state.mesh.connect(&ticket, mode.as_deref().unwrap_or("auto"), bind).await
}

#[tauri::command]
pub async fn iroh_probe(state: State<'_, Arc<AppState>>, ticket: String) -> Result<MeshStatus, String> {
    state.mesh.probe(&ticket).await
}

#[tauri::command]
pub async fn iroh_disconnect(state: State<'_, Arc<AppState>>) -> Result<MeshStatus, String> {
    Ok(state.mesh.disconnect().await)
}

#[tauri::command]
pub async fn iroh_gateway(state: State<'_, Arc<AppState>>, target: Option<String>) -> Result<MeshStatus, String> {
    state.mesh.start_gateway(target).await
}

#[tauri::command]
pub async fn iroh_http(state: State<'_, Arc<AppState>>, call: IrohHttpCall) -> Result<IrohHttpResult, String> {
    state.mesh.http(call).await
}

/// Parse / classify a ticket or invite so the UI can react without a round trip to the mesh.
#[derive(Clone, Debug, Serialize)]
pub struct TicketInfo {
    pub kind: &'static str,
    pub redacted: Option<String>,
    pub endpoint_id: Option<String>,
    pub relay_urls: Vec<String>,
    pub error: Option<String>,
}

#[tauri::command]
pub fn ticket_info(ticket: String) -> TicketInfo {
    use iroh_mesh::ticket::{classify, relay_urls, ParsedTicket};
    match classify(&ticket) {
        ParsedTicket::Endpoint(t) => TicketInfo {
            kind: "endpoint",
            redacted: Some(iroh_mesh::redact(&t.to_string())),
            endpoint_id: Some(data_encoding::HEXLOWER.encode(t.endpoint_addr().id.as_bytes())),
            relay_urls: relay_urls(&t),
            error: None,
        },
        ParsedTicket::LegacyNode => TicketInfo {
            kind: "legacy_node",
            redacted: None,
            endpoint_id: None,
            relay_urls: Vec::new(),
            error: Some("legacy iroh 0.x ticket; ask the hub for an endpoint… ticket (dumbpipe ≥ v0.40)".into()),
        },
        ParsedTicket::NotATicket => TicketInfo { kind: "none", redacted: None, endpoint_id: None, relay_urls: Vec::new(), error: Some("not an endpoint ticket".into()) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::swarm::{ComputePauseReason, ThermalLevel};
    use tauri::test::{mock_builder, mock_context, noop_assets, MockRuntime};

    fn test_app() -> (tempfile::TempDir, tauri::App<MockRuntime>) {
        let dir = tempfile::tempdir().expect("tempdir");
        let app = mock_builder().build(mock_context(noop_assets())).expect("mock app");
        let state = AppState::new_for_test(dir.path().to_path_buf()).expect("test state");
        app.manage(Arc::new(state));
        (dir, app)
    }

    #[test]
    fn compute_guard_commands_report_status_policy_and_override() {
        let (_dir, app) = test_app();
        let state = app.state::<Arc<AppState>>();

        let initial = compute_guard_status(state.clone());
        assert!(!initial.compute_paused);
        assert!(!initial.network_paused);
        assert!(!initial.overridden);

        let paused = compute_guard_update_device(
            state.clone(),
            DeviceResourceState {
                on_battery: true,
                battery_pct: Some(18),
                thermal_level: ThermalLevel::Critical,
                metered_network: true,
            },
        );
        assert!(paused.compute_paused);
        assert!(paused.network_paused);
        assert_eq!(
            paused.pause_reason,
            Some(ComputePauseReason::ThermalThrottling {
                current: ThermalLevel::Critical,
                max_allowed: ThermalLevel::Fair,
            })
        );

        let overridden = compute_guard_set_override(state.clone(), true);
        assert!(!overridden.compute_paused);
        assert!(!overridden.network_paused);
        assert!(overridden.overridden);

        let snap = compute_guard_snapshot(state.clone());
        assert!(snap.policy.override_pause);
        assert_eq!(snap.status, overridden);

        let strict_policy = MobileResourcePolicy {
            allow_on_battery: false,
            min_battery_pct: 50,
            max_thermal_level: ThermalLevel::Nominal,
            allow_metered_network: false,
            override_pause: false,
        };
        let updated = compute_guard_set_policy(state.clone(), strict_policy.clone());
        assert_eq!(compute_guard_policy(state), strict_policy);
        assert!(updated.compute_paused);
        assert!(updated.network_paused);
        assert!(!updated.overridden);
    }
}
