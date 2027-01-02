//! The contribution controller — the Rust port of the mobile app's "BIG WAY" loop.
//!
//! One start call spins up: the native CPU hunter, a GPU lane, `scale.parallel_llm_lanes`
//! theorem-proving lanes across every connected account (round-robin, 429 cooldown, hub-side
//! Lean repair feedback), and a 15 s hub heartbeat. Every hit and every drafted proof is
//! logged in an in-memory ring that the script-free UI renders.

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::llm::{self, AttemptStatus, ProblemCandidate, RepairContext};
use crate::state::AppState;
use crate::swarm;
pub use crate::swarm::{
    ComputeGuard, ComputePauseReason, DeviceResourceState, MobileResourcePolicy, SwarmGateStatus,
    ThermalLevel,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScaleId {
    Eco,
    Turbo,
    BigWay,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scale {
    pub id: ScaleId,
    pub label: &'static str,
    pub parallel_llm_lanes: usize,
    pub max_repair_attempts: u32,
    pub gpu_batch_size: u32,
    /// Max share of a core the CPU hunter may use (the rest is slept).
    pub thermal_cap_pct: u8,
    pub description: &'static str,
}

pub const SCALES: &[Scale] = &[
    Scale { id: ScaleId::Eco, label: "Eco (1x)", parallel_llm_lanes: 1, max_repair_attempts: 2, gpu_batch_size: 16_384, thermal_cap_pct: 40, description: "1 prover lane + cool background GPU/CPU" },
    Scale { id: ScaleId::Turbo, label: "Turbo (3x)", parallel_llm_lanes: 3, max_repair_attempts: 3, gpu_batch_size: 65_536, thermal_cap_pct: 70, description: "3 parallel prover lanes across your accounts + fast GPU" },
    Scale { id: ScaleId::BigWay, label: "BIG WAY (6x Max)", parallel_llm_lanes: 6, max_repair_attempts: 4, gpu_batch_size: 131_072, thermal_cap_pct: 85, description: "6 parallel multi-account prover lanes + 4-shot Lean repair + full GPU/CPU" },
];

pub fn scale(id: ScaleId) -> &'static Scale {
    SCALES.iter().find(|s| s.id == id).unwrap_or(&SCALES[1])
}

pub fn scale_id_str(id: ScaleId) -> &'static str {
    match id {
        ScaleId::Eco => "eco",
        ScaleId::Turbo => "turbo",
        ScaleId::BigWay => "big_way",
    }
}

pub fn parse_scale_id(s: &str) -> ScaleId {
    match s {
        "eco" => ScaleId::Eco,
        "big_way" => ScaleId::BigWay,
        _ => ScaleId::Turbo,
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ContributionConfig {
    pub scale: ScaleId,
    pub run_llm: bool,
    pub run_cpu: bool,
    pub run_gpu: bool,
    #[serde(default)]
    pub free_only: bool,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Stats {
    pub running: bool,
    pub started_at_ms: u64,
    pub scale: Option<String>,
    pub config: Option<ContributionConfig>,
    pub llm_lanes: usize,
    pub llm_drafted: u64,
    pub llm_verified: u64,
    pub llm_tokens: u64,
    pub llm_skipped: u64,
    pub cpu_tested: u64,
    pub cpu_status: String,
    pub gpu_status: String,
    pub gpu_tested: u64,
    pub gpu_batches: u64,
    pub hits: u64,
    pub hits_reported: u64,
    pub peers_online: u64,
    pub hub_status: String,
    pub compute_paused: bool,
    pub pause_reason: Option<String>,
    pub last_hit: Option<String>,
    pub last_error: Option<String>,
}

#[derive(Default)]
pub struct LogRing {
    lines: Mutex<VecDeque<(u64, String)>>,
}

impl LogRing {
    pub fn push(&self, line: impl AsRef<str>) {
        let mut l = self.lines.lock().unwrap_or_else(|e| e.into_inner());
        l.push_back((crate::hunter::now_ms(), line.as_ref().to_string()));
        while l.len() > 400 {
            l.pop_front();
        }
    }

    pub fn snapshot(&self) -> Vec<(u64, String)> {
        self.lines.lock().unwrap_or_else(|e| e.into_inner()).iter().cloned().collect()
    }
}

pub struct Contribution {
    /// Root cancellation token. Cancelling this cascades immediately to every child
    /// subsystem (`hub_stop`, `compute_stop`, `llm_stop`, and per-lane tokens).
    pub stop: CancellationToken,
    /// Child cancellation token for hub-bound loops (numerical leases, heartbeats).
    pub hub_stop: CancellationToken,
    /// Child cancellation token for CPU/GPU compute supervision loops.
    pub compute_stop: CancellationToken,
    /// Child cancellation token for LLM proving lanes (each lane gets a child token).
    pub llm_stop: CancellationToken,
    /// Mobile thermal/battery/metered-network guard evaluated by worker loops.
    pub guard: Arc<swarm::ComputeGuard>,
    pub log: LogRing,
    stats: Mutex<Stats>,
    tasks: TaskTracker,
}

impl Contribution {
    fn new_with_tokens(stop: CancellationToken, guard: Arc<swarm::ComputeGuard>, stats: Stats) -> Self {
        let hub_stop = stop.child_token();
        let compute_stop = stop.child_token();
        let llm_stop = stop.child_token();
        Self {
            stop,
            hub_stop,
            compute_stop,
            llm_stop,
            guard,
            log: LogRing::default(),
            stats: Mutex::new(stats),
            tasks: TaskTracker::new(),
        }
    }

    /// Create a child cancellation token linked to this contribution's root token.
    pub fn child_token(&self) -> CancellationToken {
        self.stop.child_token()
    }

    /// Cancel the entire contribution tree (CPU/GPU, hub loops, and all LLM lanes).
    pub fn cancel(&self) {
        self.stop.cancel();
        self.tasks.close();
    }

    /// Cancel only hub-bound loops (e.g. when switching hubs).
    pub fn cancel_hub_workers(&self) {
        self.hub_stop.cancel();
    }

    /// Cancel only CPU/GPU compute loops while leaving LLM lanes intact.
    pub fn cancel_compute_workers(&self) {
        self.compute_stop.cancel();
    }

    /// Cancel only LLM proving lanes while leaving CPU/GPU loops intact.
    pub fn cancel_llm_lanes(&self) {
        self.llm_stop.cancel();
    }

    /// Number of background tasks currently active in this contribution.
    pub fn active_tasks(&self) -> usize {
        self.tasks.len()
    }

    /// Cancel all child tokens and await every tracked background task to exit cleanly,
    /// guaranteeing zero orphan tasks.
    pub async fn shutdown(&self) {
        self.stop.cancel();
        self.tasks.close();
        self.tasks.wait().await;
    }

    pub fn stats(&self) -> Stats {
        self.stats.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn update(&self, f: impl FnOnce(&mut Stats)) {
        f(&mut self.stats.lock().unwrap_or_else(|e| e.into_inner()));
    }

    fn logf(&self, line: impl AsRef<str>) {
        let line = line.as_ref();
        self.log.push(line);
        log::info!("{line}");
    }
}

/// Stop polling in-flight work as soon as the controller is cancelled. This
/// does not undo a remote request already accepted, so cancellation never
/// implies that an attempted submission or provider request was not applied.
async fn until_stopped<F: Future>(stop: &CancellationToken, work: F) -> Option<F::Output> {
    tokio::select! {
        biased;
        _ = stop.cancelled() => None,
        result = work => Some(result),
    }
}

fn public_only_health(health: Option<&serde_json::Value>) -> bool {
    health.and_then(|value| value.get("scope")).and_then(serde_json::Value::as_str) == Some("public")
}

fn take_if_owned<T>(slot: &mut Option<Arc<T>>, owner: &Arc<T>) -> Option<Arc<T>> {
    if slot.as_ref().is_some_and(|current| Arc::ptr_eq(current, owner)) {
        slot.take()
    } else {
        None
    }
}

fn spawn_cpu_hunter(
    state: &Arc<AppState>,
    contribution: &Arc<Contribution>,
    sc: &'static Scale,
    configured_hub: Option<&str>,
) -> (Arc<crate::hunter::HunterEngine>, Option<CancellationToken>) {
    let (a, b) = state.device_cursors();
    let hunter_cfg = crate::hunter::HunterConfig {
        cursor_a000215: a,
        cursor_a085053: b,
        duty_cycle_pct: sc.thermal_cap_pct,
        threads: 0,
        run_a000215: true,
        run_a085053: true,
    };
    let engine = if configured_hub.is_some() {
        crate::hunter::HunterEngine::start_leased(hunter_cfg)
    } else {
        crate::hunter::HunterEngine::start(hunter_cfg)
    };
    let cpu_status = if configured_hub.is_some() {
        "waiting for bounded numerical lease"
    } else {
        "device lane active"
    };
    contribution.update(|s| s.cpu_status = cpu_status.into());
    contribution.logf(format!(
        "CPU hunter: {} ({} threads, {}% duty)",
        cpu_status,
        engine.stats().threads,
        sc.thermal_cap_pct
    ));
    if let Ok(mut guard) = state.hunter.lock() {
        if let Some(old) = guard.replace(engine.clone()) {
            old.stop();
        }
    }
    let lease_token = if let Some(hub) = configured_hub {
        if !contribution.stop.is_cancelled() && !contribution.hub_stop.is_cancelled() {
            let st = state.clone();
            let c = contribution.clone();
            let eng = engine.clone();
            let hub = hub.to_owned();
            let lease_stop = contribution.hub_stop.child_token();
            let token_for_task = lease_stop.clone();
            contribution.tasks.spawn(async move {
                let _ = until_stopped(
                    &token_for_task,
                    numerical_lease_loop(&st, &c, &eng, &hub, &token_for_task),
                )
                .await;
            });
            Some(lease_stop)
        } else {
            None
        }
    } else {
        None
    };
    (engine, lease_token)
}

/// Start contributing. Returns the controller; stopping is `contribution.stop.cancel()` or
/// `contribution.shutdown().await`.
pub fn start(state: &Arc<AppState>, cfg: ContributionConfig) -> Arc<Contribution> {
    start_with_options(state, cfg, None, Arc::new(swarm::ComputeGuard::default()))
}

/// Start contributing with a caller-supplied [`swarm::ComputeGuard`].
pub fn start_with_guard(
    state: &Arc<AppState>,
    cfg: ContributionConfig,
    guard: Arc<swarm::ComputeGuard>,
) -> Arc<Contribution> {
    start_with_options(state, cfg, None, guard)
}

/// Start contributing under an optional parent [`CancellationToken`] (for hierarchical
/// app-level shutdown) and a [`swarm::ComputeGuard`] (for mobile thermal/battery/network gating).
pub fn start_with_options(
    state: &Arc<AppState>,
    cfg: ContributionConfig,
    parent_stop: Option<CancellationToken>,
    guard: Arc<swarm::ComputeGuard>,
) -> Arc<Contribution> {
    // The adapter installs this controller after start returns. Cancel the old
    // lanes before spawning replacements, not after both sets can issue work.
    if let Some(previous) = state.contribution() {
        previous.cancel();
    }
    let sc = scale(cfg.scale);
    let configured_hub = state.hub_url();
    let run_cpu = cfg.run_cpu;
    let run_gpu = cfg.run_gpu;
    let public_only = public_only_health(state.hub_snapshot().health.as_ref());
    // Do not even schedule free-only lanes unless metadata already admits a
    // ready account. Adding accounts later requires an explicit restart.
    let llm_enabled = cfg.run_llm && (!cfg.free_only || has_schedulable_account(
        &state.accounts, crate::accounts::now_ms(), true, &ProblemIntake::default(),
    ));
    let root_stop = match parent_stop {
        Some(parent) => parent.child_token(),
        None => CancellationToken::new(),
    };
    let initial_pause = guard.compute_pause_reason();
    let contribution = Arc::new(Contribution::new_with_tokens(root_stop, guard, Stats::default()));
    contribution.update(|s| {
        s.running = true;
        s.started_at_ms = crate::hunter::now_ms();
        s.scale = Some(sc.label.to_string());
        s.config = Some(cfg.clone());
        s.llm_lanes = if llm_enabled { sc.parallel_llm_lanes } else { 0 };
        s.compute_paused = initial_pause.is_some();
        s.pause_reason = initial_pause.map(|r| r.to_string());
        s.cpu_status = if !cfg.run_cpu {
            "disabled".into()
        } else if let Some(reason) = initial_pause {
            format!("paused: {reason}")
        } else if configured_hub.is_some() {
            "waiting for bounded numerical lease".into()
        } else {
            "device lane active".into()
        };
        s.gpu_status = if !cfg.run_gpu {
            "disabled".into()
        } else if let Some(reason) = initial_pause {
            format!("paused: {reason}")
        } else if public_only {
            "unavailable: public gateway has no numerical work".into()
        } else {
            "device lane enabled".into()
        };
        s.hub_status = if configured_hub.is_some() { "connecting".into() } else { "direct mode (no hub)".into() };
    });
    contribution.logf(format!("Contribution started at {} — {}", sc.label, sc.description));
    if let Some(reason) = initial_pause {
        contribution.logf(format!("Compute paused on start by mobile resource policy: {reason}"));
    }
    if cfg.run_llm && !llm_enabled {
        contribution.update(|s| {
            s.last_error = Some("No free route ready. Check the account or quota before restarting.".into());
            if !cfg.run_cpu && !cfg.run_gpu {
                s.running = false;
                contribution.stop.cancel();
            }
        });
        contribution.logf("Free-only proving not scheduled: no eligible free account is ready. Add or update an account and restart explicitly.");
    }
    if cfg.run_gpu && public_only {
        contribution.logf("GPU numerical work paused: the public gateway does not offer numerical work. Public proof lanes remain available.");
    }

    // A configured hub requires complete start/end leases before any CPU work.
    // Public-only Iroh gateways may refuse numerical leases; proof lanes are independent.
    let mut owned_hunter = None;
    let mut current_lease_stop = None;
    if cfg.run_cpu && initial_pause.is_none() && !contribution.stop.is_cancelled() {
        let (engine, lease_stop) = spawn_cpu_hunter(state, &contribution, sc, configured_hub.as_deref());
        owned_hunter = Some(engine);
        current_lease_stop = lease_stop;
    } else if !cfg.run_cpu {
        if let Ok(mut guard) = state.hunter.lock() {
            if let Some(old) = guard.take() {
                old.stop();
                contribution.logf("CPU hunter stopped.");
            }
        }
    }

    // Hits & compute guard supervision: drain the native engines, enforce thermal/battery
    // pause/resume transitions, log hits, and report them to the hub.
    {
        let st = state.clone();
        let c = contribution.clone();
        let compute_stop = contribution.compute_stop.child_token();
        contribution.tasks.spawn(async move {
            let mut gpu_cursor = st.device_cursors().1;
            let mut tick = 0u64;
            let mut was_paused = initial_pause.is_some();
            loop {
                tokio::select! {
                    biased;
                    _ = compute_stop.cancelled() => break,
                    _ = tokio::time::sleep(std::time::Duration::from_millis(1000)) => {}
                }
                tick += 1;

                // Enforce automatic pause/resume under thermal throttling or low battery.
                if let Some(reason) = c.guard.compute_pause_reason() {
                    if !was_paused {
                        was_paused = true;
                        if let Some(lease_token) = current_lease_stop.take() {
                            lease_token.cancel();
                        }
                        if let Some(h) = owned_hunter.take() {
                            if let Ok(mut guard) = st.hunter.lock() {
                                let _ = take_if_owned(&mut guard, &h);
                            }
                            let _ = tokio::task::spawn_blocking(move || h.stop()).await;
                        }
                        let reason_text = reason.to_string();
                        c.update(|s| {
                            s.compute_paused = true;
                            s.pause_reason = Some(reason_text.clone());
                            if run_cpu {
                                s.cpu_status = format!("paused: {reason_text}");
                            }
                            if run_gpu {
                                s.gpu_status = format!("paused: {reason_text}");
                            }
                        });
                        c.logf(format!("Compute paused by mobile resource policy: {reason_text}"));
                    }
                    continue;
                } else if was_paused {
                    was_paused = false;
                    c.update(|s| {
                        s.compute_paused = false;
                        s.pause_reason = None;
                        if run_gpu {
                            let public_only = public_only_health(st.hub_snapshot().health.as_ref());
                            s.gpu_status = if public_only {
                                "unavailable: public gateway has no numerical work".into()
                            } else {
                                "device lane enabled".into()
                            };
                        }
                    });
                    if run_cpu && owned_hunter.is_none() && !compute_stop.is_cancelled() {
                        let current_hub = st.hub_url();
                        let (engine, lease_stop) = spawn_cpu_hunter(&st, &c, sc, current_hub.as_deref());
                        owned_hunter = Some(engine);
                        current_lease_stop = lease_stop;
                    }
                    c.logf("Compute resumed: device within mobile resource policy.");
                }

                let hits = owned_hunter.as_ref().map(|h| h.take_hits()).unwrap_or_default();
                for h in hits {
                    if compute_stop.is_cancelled() { break; }
                    c.update(|s| {
                        s.hits += 1;
                        s.last_hit = Some(format!("{} {}", h.problem_id, h.witness));
                    });
                    c.logf(format!("CPU HIT_CONFIRMED: {} ({}) [{}]", h.problem_id, h.witness, h.engine));
                    report_hit(&st, &c, &compute_stop, &h.problem_id, h.liquid_points as f64, &h.witness, &h.engine, None).await;
                }
                if let Some(s) = owned_hunter.as_ref().map(|h| h.stats()) {
                    c.update(|st| st.cpu_tested = st.cpu_tested.max(s.tested));
                }
                if compute_stop.is_cancelled() { break; }
                if tick % 3 == 0 {
                    let public_only = public_only_health(st.hub_snapshot().health.as_ref());
                    if run_gpu && public_only {
                        c.update(|s| s.gpu_status = "unavailable: public gateway has no numerical work".into());
                    }
                    if run_gpu && !public_only && gpu_ready(&st) && !c.guard.should_pause_compute() {
                        c.update(|s| s.gpu_status = "device lane active".into());
                        if let Some(Some(batch)) = until_stopped(&compute_stop, gpu_lane(&st, sc.gpu_batch_size, gpu_cursor)).await {
                            gpu_cursor = gpu_cursor.saturating_add(batch.tested.max(1));
                            c.update(|s| {
                                s.gpu_tested += batch.tested;
                                s.gpu_batches += 1;
                            });
                            for h in batch.hits {
                                if compute_stop.is_cancelled() { break; }
                                c.update(|s| {
                                    s.hits += 1;
                                    s.last_hit = Some(format!("{} {}", h.problem_id, h.witness));
                                });
                                c.logf(format!("GPU HIT_CONFIRMED: {} ({}) [{}]", h.problem_id, h.witness, h.engine));
                                report_hit(&st, &c, &compute_stop, &h.problem_id, h.liquid_points as f64, &h.witness, &h.engine, None).await;
                            }
                        }
                    }
                }
            }
            if let Some(lease_token) = current_lease_stop.take() {
                lease_token.cancel();
            }
            c.update(|s| {
                s.running = false;
                s.compute_paused = false;
                s.cpu_status = "stopped".into();
                s.gpu_status = "stopped".into();
            });
            if let Some(h) = owned_hunter {
                if let Ok(mut guard) = st.hunter.lock() {
                    let _ = take_if_owned(&mut guard, &h);
                }
                let _ = tokio::task::spawn_blocking(move || h.stop()).await;
            }
            c.logf("Contribution stopped.");
        });
    }

    // LLM lanes (each lane gets a child token under `llm_stop`).
    if llm_enabled && !contribution.stop.is_cancelled() {
        let intake = Arc::new(ProblemIntake::default());
        let free_only = cfg.free_only;
        for lane in 0..sc.parallel_llm_lanes {
            let st = state.clone();
            let c = contribution.clone();
            let intake = intake.clone();
            let lane_stop = contribution.llm_stop.child_token();
            contribution.tasks.spawn(async move {
                // Covers statement acquisition, provider requests, repair waits
                // and verification polling, including the shared queue lock.
                let _ = until_stopped(
                    &lane_stop,
                    llm_lane(st, c.clone(), intake, sc, lane, free_only, lane_stop.clone()),
                )
                .await;
            });
        }
    }

    // Heartbeat (child token under `hub_stop`).
    if !contribution.stop.is_cancelled() {
        let st = state.clone();
        let c = contribution.clone();
        let hb_stop = contribution.hub_stop.child_token();
        contribution.tasks.spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _ = hb_stop.cancelled() => break,
                    _ = tokio::time::sleep(std::time::Duration::from_secs(15)) => {}
                }
                if until_stopped(&hb_stop, heartbeat(&st, &c, &hb_stop)).await.is_none() {
                    break;
                }
            }
        });
    }
    contribution
}

/// Whether the startup probe (`commands::spawn_gpu_probe`) found a usable GPU. Only reads its
/// result: wgpu is never initialised here — this runs on whatever thread presses Start.
fn gpu_ready(state: &AppState) -> bool {
    matches!(state.gpu.get(), Some(Ok(_)))
}

async fn gpu_lane(state: &AppState, batch: u32, cursor: u64) -> Option<crate::gpu::GpuBatch> {
    #[cfg(feature = "gpu")]
    {
        let g = state.gpu.get()?.as_ref().ok()?.clone();
        let start = cursor.max(2);
        tokio::task::spawn_blocking(move || g.dispatch(crate::gpu::Task::A085053, start, batch))
            .await
            .ok()
            .and_then(Result::ok)
    }
    #[cfg(not(feature = "gpu"))]
    {
        let _ = (state, batch, cursor);
        None
    }
}

async fn heartbeat(state: &AppState, c: &Contribution, stop: &CancellationToken) {
    if stop.is_cancelled() {
        return;
    }
    if let Some(reason) = c.guard.network_pause_reason() {
        c.update(|s| s.hub_status = format!("Paused ({reason})"));
        return;
    }
    let Some(hub) = state.hub_url() else { return };
    // Public gateways intentionally omit the private heartbeat endpoint. Read
    // their allowed capability response first, so refusal is not called offline.
    let health = swarm::fetch_health_cancellable(&hub, stop).await;
    if stop.is_cancelled() {
        return;
    }
    if health.as_ref().ok().is_some_and(|h| public_only_health(Some(h))) {
        c.update(|s| {
            s.hub_status = "Connected (public proof gateway)".into();
            s.peers_online = 0; // Public health intentionally exposes no peer count.
        });
        return;
    }
    let accounts: Vec<String> = state.accounts.snapshot().iter().map(|a| format!("{}:{}", a.provider_id, a.model)).collect();
    let s = c.stats();
    let payload = json!({
        "peer": state.peer_id(),
        "tier": "public",
        "os": std::env::consts::OS,
        "app": "tauri",
        "scale_mode": s.scale,
        "connected_accounts": accounts,
        "cpu_enabled": s.config.as_ref().is_some_and(|c| c.run_cpu),
        "gpu_enabled": s.config.as_ref().is_some_and(|c| c.run_gpu),
        "llm_enabled": s.llm_lanes > 0,
        "compute_paused": s.compute_paused,
        "pause_reason": s.pause_reason,
        "cpu_tested": s.cpu_tested,
        "gpu_tested": s.gpu_tested,
        "llm_drafted": s.llm_drafted,
        "llm_verified": s.llm_verified,
    });
    match swarm::post_heartbeat_cancellable(&hub, &payload, stop).await {
        Ok(_) => match health {
            Ok(h) => {
                let summary = swarm::summarize_health_with_guard(&h, &c.guard);
                let host = h["hub"]["host"].as_str().unwrap_or("Iroh Hub").to_string();
                c.update(|s| {
                    s.peers_online = summary.nodes_online;
                    s.hub_status = if summary.status_label.starts_with("paused") {
                        format!("Connected ({host}) — {}", summary.status_label)
                    } else {
                        format!("Connected ({host})")
                    };
                });
            }
            Err(_) => c.update(|s| s.hub_status = "Direct Mode (Hub offline)".into()),
        },
        Err(e) if !stop.is_cancelled() => c.update(|s| {
            s.hub_status = "Direct Mode (Hub offline)".into();
            s.last_error = Some(e);
        }),
        Err(_) => {}
    }
}

fn numerical_range<T: std::str::FromStr + PartialOrd>(lease: Option<&swarm::WorkLease>) -> Option<(T, T)> {
    let lease = lease?;
    let start = lease.start.parse::<T>().ok()?;
    let end = lease.end.parse::<T>().ok()?;
    (start < end).then_some((start, end))
}

async fn numerical_lease_loop(
    state: &AppState,
    c: &Contribution,
    engine: &Arc<crate::hunter::HunterEngine>,
    hub: &str,
    stop: &CancellationToken,
) {
    let peer = state.peer_id();
    loop {
        if stop.is_cancelled() || engine.stopped() {
            return;
        }
        // Exit cleanly if the user switched hubs so no orphan lease loop polls the old hub.
        if state.hub_url().as_deref() != Some(hub) {
            c.logf("Numerical lease loop stopped: active hub changed.");
            return;
        }
        if let Some(reason) = c.guard.compute_pause_reason().or_else(|| c.guard.network_pause_reason()) {
            c.update(|s| s.cpu_status = format!("paused: {reason}"));
            tokio::select! {
                biased;
                _ = stop.cancelled() => return,
                _ = tokio::time::sleep(std::time::Duration::from_secs(2)) => continue,
            }
        }
        if public_only_health(state.hub_snapshot().health.as_ref()) {
            c.update(|s| s.cpu_status = "unavailable: public gateway has no numerical leases; proof lanes remain available".into());
            tokio::select! {
                biased;
                _ = stop.cancelled() => return,
                _ = tokio::time::sleep(std::time::Duration::from_secs(30)) => continue,
            }
        }
        let (need_a, need_b) = engine.lease_needs_work();
        if !need_a && !need_b {
            tokio::select! {
                biased;
                _ = stop.cancelled() => return,
                _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => continue,
            }
        }
        c.update(|s| s.cpu_status = "requesting bounded numerical leases; proof lanes remain available".into());
        let (la, lb) = tokio::join!(
            async {
                if need_a {
                    swarm::lease_work_block_cancellable(hub, &peer, "oeis-a000215", 100_000_000, stop).await
                } else {
                    None
                }
            },
            async {
                if need_b {
                    swarm::lease_work_block_cancellable(hub, &peer, "oeis-a085053", 100_000_000, stop).await
                } else {
                    None
                }
            },
        );
        if stop.is_cancelled() { return; }
        let a = numerical_range::<u128>(la.as_ref());
        let b = numerical_range::<u64>(lb.as_ref());
        let (applied_a, applied_b) = {
            let guard = state.hunter.lock().unwrap_or_else(|e| e.into_inner());
            if !guard.as_ref().is_some_and(|current| Arc::ptr_eq(current, engine)) { return; }
            // Validate each independent lane separately. An unsupported A range
            // must not prevent a valid B lease from doing useful bounded work.
            (a.is_some() && engine.set_lease_ranges(a, None).is_ok(),
             b.is_some() && engine.set_lease_ranges(None, b).is_ok())
        };
        let (waiting_a, waiting_b) = engine.lease_needs_work();
        let unavailable = (need_a && !applied_a) || (need_b && !applied_b);
        let status = if waiting_a && waiting_b {
            "waiting: numerical leases unavailable; public proof lanes remain available"
        } else if waiting_a || waiting_b {
            "bounded numerical work active; one lane waiting for a lease"
        } else {
            "bounded numerical leases active"
        };
        c.update(|s| s.cpu_status = status.into());
        if a.is_some() || b.is_some() {
            c.logf(if applied_a || applied_b { "Bounded CPU numerical lease applied; workers stop at its exclusive end." } else { "Numerical lease rejected by CPU range validation; no unbounded fallback." });
        }
        // Never replay a lease POST immediately. A refusal is normal on public
        // gateways and must not spin, start device work, or block proof lanes.
        tokio::select! {
            biased;
            _ = stop.cancelled() => return,
            _ = tokio::time::sleep(std::time::Duration::from_secs(if unavailable { 30 } else { 1 })) => {}
        }
    }
}

async fn report_hit(
    state: &AppState,
    c: &Contribution,
    stop: &CancellationToken,
    problem_id: &str,
    liquid_points: f64,
    witness: &str,
    engine: &str,
    lean_proof: Option<&str>,
) {
    if stop.is_cancelled() || c.guard.should_pause_network() {
        return;
    }
    let Some(hub) = state.hub_url() else { return };
    let mut hit = json!({
        "problem_id": problem_id,
        "liquid_points": liquid_points,
        "witness": witness,
        "engine": engine,
        "timestamp": crate::hunter::now_ms(),
        "handle": state.handle(),
        "device": std::env::consts::OS,
    });
    if let Some(p) = lean_proof {
        hit["lean_proof"] = json!(p);
    }
    if until_stopped(stop, swarm::report_hit_cancellable(&hub, &state.peer_id(), &hit, stop)).await == Some(true) {
        c.update(|s| s.hits_reported += 1);
    }
}

#[derive(Default)]
struct ClaimedProblems {
    ids: HashSet<String>,
    pending_direct: Vec<String>,
}

#[derive(Default)]
struct ProblemIntake {
    // Serialize only direct-source selection, preserving its freshness checks.
    direct_skipped: tokio::sync::Mutex<HashSet<String>>,
    // No network awaits while holding this lock: hub candidates remain usable
    // even when another lane is waiting on the direct statement service.
    claimed: Mutex<ClaimedProblems>,
    // Quota/auth/route failures exclude an account for this contribution only.
    // A cooldown expiring must never restart free-mode retries automatically.
    exhausted_free_accounts: Mutex<HashSet<String>>,
}

impl ProblemIntake {
    fn account_allowed(&self, account: &crate::accounts::Account, free_only: bool) -> bool {
        !free_only || (llm::free_eligible(account)
            && !self.exhausted_free_accounts.lock().unwrap_or_else(|e| e.into_inner()).contains(&account.id))
    }

    fn exhaust_free_account(&self, account: &crate::accounts::Account) {
        self.exhausted_free_accounts.lock().unwrap_or_else(|e| e.into_inner()).insert(account.id.clone());
    }

    fn claim(&self, candidate: ProblemCandidate) -> Option<ProblemCandidate> {
        let mut claimed = self.claimed.lock().unwrap_or_else(|e| e.into_inner());
        let candidate = reserve_candidate(&mut claimed.ids, candidate)?;
        claimed.pending_direct.push(candidate.id.clone());
        Some(candidate)
    }

    fn absorb_claims(&self, direct: &mut HashSet<String>) {
        let mut claimed = self.claimed.lock().unwrap_or_else(|e| e.into_inner());
        // Move each new ID once rather than cloning the growing claimed set
        // before every fetch, or rediscovering previous hub work over HTTP.
        direct.extend(claimed.pending_direct.drain(..));
    }
}

const MAX_STATEMENT_BYTES: usize = 4 * 1024 * 1024;

fn append_statement_chunk(bytes: &mut Vec<u8>, chunk: &[u8]) -> Option<()> {
    if chunk.len() > MAX_STATEMENT_BYTES.checked_sub(bytes.len())? {
        return None;
    }
    bytes.extend_from_slice(chunk);
    Some(())
}

async fn leased_statement(mut response: reqwest::Response) -> Option<String> {
    if response.content_length().is_some_and(|size| size > MAX_STATEMENT_BYTES as u64) {
        return None;
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        append_statement_chunk(&mut bytes, &chunk)?;
    }
    // Match reqwest's UTF-8 text decoding without truncating oversized sources.
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

async fn lease_or_fetch_next(
    state: &AppState,
    intake: &ProblemIntake,
    stop: &CancellationToken,
) -> Option<(ProblemCandidate, bool)> {
    if stop.is_cancelled() {
        return None;
    }
    if let (Some(hub), Some(creds)) = (state.hub_url(), state.public_credentials()) {
        if let Ok(client) = swarm::PublicNodeClient::new(&hub) {
            if let Ok(lease) = client.lease_cancellable(&creds, None, stop).await {
                if let Some(Ok(resp)) = until_stopped(stop, llm::http_client().get(&lease.statement_raw_url).send()).await {
                    if resp.status().is_success() {
                        if let Some(Some(stmt)) = until_stopped(stop, leased_statement(resp)).await {
                            let candidate = ProblemCandidate {
                                id: lease.problem_id.clone(),
                                liquid_points: lease.liquid_points,
                                statement: stmt,
                                code_lines: lease.code_lines as usize,
                            };
                            // Hub leases can be repeated after expiry/reconnect.
                            // Reserve before releasing the lock or spending on a model.
                            return intake.claim(candidate).map(|c| (c, true));
                        }
                    }
                }
            }
        }
    }
    if stop.is_cancelled() {
        return None;
    }
    let mut skip = until_stopped(stop, intake.direct_skipped.lock()).await?;
    intake.absorb_claims(&mut skip);
    let candidate = until_stopped(stop, llm::fetch_next_compact_root(&mut skip)).await??;
    // Keep selection and reservation atomic: another lane may already be
    // waiting for this guard when the remote fetch completes.
    skip.insert(candidate.id.clone());
    intake.claim(candidate).map(|c| (c, false))
}

fn reserve_candidate(skipped: &mut HashSet<String>, candidate: ProblemCandidate) -> Option<ProblemCandidate> {
    skipped.insert(candidate.id.clone()).then_some(candidate)
}

fn has_ready_account(accounts: &crate::accounts::AccountStore, now_ms: u64) -> bool {
    // AccountStore::edit persists on every call, including read-only closures.
    // Match AccountPool's readiness predicate without an idle disk write.
    accounts.snapshot().iter().any(|a| a.enabled && a.cooldown_until_ms <= now_ms)
}

fn has_schedulable_account(accounts: &crate::accounts::AccountStore, now: u64, free_only: bool, intake: &ProblemIntake) -> bool {
    if !free_only { return has_ready_account(accounts, now); }
    accounts.snapshot().iter().any(|a| a.enabled && a.cooldown_until_ms <= now && intake.account_allowed(a, true))
}

fn acquire_account(accounts: &crate::accounts::AccountStore, now: u64, free_only: bool, intake: &ProblemIntake) -> Option<crate::accounts::Account> {
    accounts.acquire_next_matching(now, |a| intake.account_allowed(a, free_only))
}

fn retire_free_lane(c: &Contribution, lane: usize) {
    c.update(|s| {
        s.llm_lanes = s.llm_lanes.saturating_sub(1);
        if s.llm_lanes == 0 {
            s.last_error = Some("No free route ready. Check the account or quota before restarting.".into());
            c.llm_stop.cancel();
            if s.config.as_ref().is_some_and(|cfg| !cfg.run_cpu && !cfg.run_gpu) {
                c.stop.cancel();
            }
        }
    });
    c.logf(format!("[Lane {}] Free-only proving stopped: no eligible free account remains ready. Restart explicitly after quota or account changes.", lane + 1));
}

fn fmt_pts(v: f64) -> String {
    if (v - v.round()).abs() < 1e-9 { format!("{}", v.round() as i64) } else { format!("{v:.1}") }
}

/// Poll `GET /public/node/<id>` for the Lean verification result (up to ~36 s).
async fn poll_outcome(hub: &str, node_id: &str, submission_id: &str, stop: &CancellationToken) -> (String, String) {
    let Ok(client) = swarm::PublicNodeClient::new(hub) else { return ("pending".into(), String::new()) };
    for _ in 0..12 {
        tokio::select! {
            biased;
            _ = stop.cancelled() => return ("cancelled".into(), String::new()),
            _ = tokio::time::sleep(std::time::Duration::from_secs(3)) => {}
        }
        let Ok(j) = client.node_cancellable(node_id, stop).await else { break };
        let row = j["submissions"].as_array().and_then(|a| a.iter().find(|s| s["submission_id"].as_str() == Some(submission_id)));
        match row.map(|r| (r["status"].as_str().unwrap_or(""), r["feedback"].as_str().unwrap_or(""))) {
            Some(("verified_submitted", f)) => return ("verified_submitted".into(), f.to_string()),
            Some(("rejected", f)) => return ("rejected".into(), f.to_string()),
            _ => {}
        }
    }
    ("pending".into(), String::new())
}

#[allow(clippy::too_many_lines)]
async fn llm_lane(
    state: Arc<AppState>,
    c: Arc<Contribution>,
    intake: Arc<ProblemIntake>,
    sc: &'static Scale,
    lane: usize,
    free_only: bool,
    stop: CancellationToken,
) {
    loop {
        if stop.is_cancelled() {
            return;
        }
        if c.guard.should_pause_network() {
            tokio::select! {
                biased;
                _ = stop.cancelled() => return,
                _ = tokio::time::sleep(std::time::Duration::from_secs(2)) => continue,
            }
        }
        if !has_schedulable_account(&state.accounts, crate::accounts::now_ms(), free_only, &intake) {
            if free_only { retire_free_lane(&c, lane); return; }
            tokio::select! {
                biased;
                _ = stop.cancelled() => return,
                _ = tokio::time::sleep(std::time::Duration::from_millis(2500)) => continue,
            }
        }
        let Some((candidate, leased_via_hub)) = lease_or_fetch_next(&state, &intake, &stop).await else {
            tokio::select! {
                biased;
                _ = stop.cancelled() => return,
                _ = tokio::time::sleep(std::time::Duration::from_secs(12)) => continue,
            }
        };
        let mut prev_code = String::new();
        let mut compiler_feedback = String::new();
        // Scoped to this candidate and this lease: only reuse confirmed Lean
        // rejections, never pending submissions or transport failures.
        let mut rejected_proofs = HashMap::<String, String>::new();
        let mut attempt: u32 = 1;
        // One finite rotation through the current pool. Slow 429 responses
        // must not let earlier accounts cool down and restart forever.
        let mut rate_limit_budget = state.accounts.snapshot().len().max(1);
        while attempt <= sc.max_repair_attempts {
            if stop.is_cancelled() {
                return;
            }
            let (account, credential) = {
                let snapshot = acquire_account(&state.accounts, crate::accounts::now_ms(), free_only, &intake);
                match snapshot {
                    Some(a) => match state.accounts.credential(&a.id) {
                        Ok(cred) => (a, cred),
                        Err(_) => {
                            if free_only { intake.exhaust_free_account(&a); }
                            c.update(|s| s.last_error = Some(format!("no credential for {}", a.label)));
                            break;
                        }
                    },
                    None => {
                        if free_only { retire_free_lane(&c, lane); return; }
                        tokio::select! {
                            biased;
                            _ = stop.cancelled() => return,
                            _ = tokio::time::sleep(std::time::Duration::from_secs(4)) => {}
                        }
                        break;
                    }
                }
            };
            let resolved_route = if free_only {
                // Revalidate the free route on every initial and repair attempt.
                llm::free_route(&account, &credential)
            } else {
                llm::resolve_route(&account.provider_id, &account.model, account.base_url.as_deref(), &credential, account.auth_method)
            };
            let route = match resolved_route {
                Ok(r) => r,
                Err(e) => {
                    if free_only { intake.exhaust_free_account(&account); }
                    c.update(|s| s.last_error = Some(e.clone()));
                    c.logf(format!("[Lane {}] {e}", lane + 1));
                    break;
                }
            };
            c.logf(format!("[Lane {}] {} → {} (try {}/{}, {} pts via {})", lane + 1, account.label, candidate.id, attempt, sc.max_repair_attempts, fmt_pts(candidate.liquid_points), route.provider_name));
            let repair = (attempt > 1 && !prev_code.is_empty()).then(|| RepairContext {
                attempt_number: attempt,
                previous_lean_code: prev_code.clone(),
                compiler_feedback: compiler_feedback.clone(),
            });
            let Some(res) = until_stopped(&stop, llm::run_llm_attempt(&route, &candidate, repair.as_ref())).await else {
                return;
            };
            if free_only && matches!(res.status, AttemptStatus::RateLimited | AttemptStatus::Error) {
                intake.exhaust_free_account(&account);
            }
            if res.status == AttemptStatus::RateLimited {
                state.accounts.edit(|p| p.mark_rate_limited(&account.id, 45_000, crate::accounts::now_ms()));
                c.logf(res.summary);
                rate_limit_budget -= 1;
                if rate_limit_budget == 0 {
                    c.logf(format!("[Lane {}] Rate-limit retry budget exhausted; stopping retries for this candidate.", lane + 1));
                    break;
                }
                continue; // retry immediately on the next signed-in account
            }
            state.accounts.edit(|p| p.record_attempt(&account.id, res.tokens_used, res.status == AttemptStatus::Drafted));
            c.update(|s| {
                s.llm_tokens += res.tokens_used;
                if res.status == AttemptStatus::SkippedOpen {
                    s.llm_skipped += 1;
                }
                if res.status == AttemptStatus::Error {
                    s.last_error = Some(res.summary.clone());
                }
            });
            c.logf(res.summary.clone());
            let Some(proof) = res.lean_proof.filter(|_| res.status == AttemptStatus::Drafted) else { break };
            c.update(|s| s.llm_drafted += 1);
            prev_code = proof.clone();
            attempt += 1;
            if reuse_rejection(&rejected_proofs, &proof, &mut compiler_feedback) {
                c.logf(format!("[Lane {}] Repeated rejected proof; reusing its Lean feedback without another submission.", lane + 1));
                continue;
            }

            if leased_via_hub {
                if let (Some(hub), Some(creds)) = (state.hub_url(), state.public_credentials()) {
                    if let Ok(client) = swarm::PublicNodeClient::new(&hub) {
                        match client.submit_cancellable(&creds, &candidate.id, &proof, &format!("{}:{}", account.provider_id, account.model), &stop).await {
                            Ok(receipt) => {
                                c.logf(format!("[Lane {}] Queued on Hub Ledger #{} ({}) — awaiting Lean 4.33.1 check…", lane + 1, receipt.ledger_index, receipt.submission_id));
                                let (status, feedback) = poll_outcome(&hub, &creds.node_id, &receipt.submission_id, &stop).await;
                                if status == "cancelled" {
                                    return;
                                }
                                if status == "verified_submitted" {
                                    c.update(|s| s.llm_verified += 1);
                                    state.accounts.edit(|p| p.record_verified(&account.id));
                                    c.logf(format!("VERIFIED & SUBMITTED: {} (+{} liquid pts via {}); fee {} bps → {}", candidate.id, candidate.liquid_points, account.label, receipt.protocol_fee_bps, crate::fees::FEE_RECIPIENT_HANDLE));
                                    report_hit(&state, &c, &stop, &candidate.id, candidate.liquid_points, &format!("lean proof via {}", account.label), "llm", Some(&proof)).await;
                                    break;
                                }
                                if status == "rejected" && !feedback.is_empty() {
                                    rejected_proofs.insert(proof.clone(), feedback.clone());
                                    compiler_feedback = feedback;
                                    c.logf(format!("[Lane {}] Lean feedback received on {} — repairing (next try)…", lane + 1, candidate.id));
                                    continue;
                                }
                                break;
                            }
                            Err(e) if !stop.is_cancelled() => c.logf(format!("[Lane {}] hub submit failed ({e}); falling back to /hit", lane + 1)),
                            Err(_) => return,
                        }
                    }
                }
            }
            report_hit(&state, &c, &stop, &candidate.id, candidate.liquid_points, "lean draft", "llm", Some(&proof)).await;
            break;
        }
        tokio::select! {
            biased;
            _ = stop.cancelled() => return,
            _ = tokio::time::sleep(std::time::Duration::from_millis(800)) => {}
        }
    }
}

// Exact bytes only: never infer that two distinct Lean drafts have the same result.
fn reuse_rejection(rejected: &HashMap<String, String>, proof: &str, feedback: &mut String) -> bool {
    if let Some(previous) = rejected.get(proof) {
        feedback.clone_from(previous);
        true
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn public_scope_is_explicit_and_numeric_bounds_are_preserved() {
        assert!(public_only_health(Some(&json!({"scope":"public"}))));
        assert!(!public_only_health(None));
        assert!(!public_only_health(Some(&json!({"scope":"private"}))));
        assert!(!public_only_health(Some(&json!({"ok":true}))));
        let mut lease = swarm::WorkLease { lease_id: 1, start: "9007199254740993".into(), end: "9007199254741993".into() };
        assert_eq!(numerical_range::<u128>(Some(&lease)), Some((9007199254740993, 9007199254741993)));
        lease.end = lease.start.clone();
        assert_eq!(numerical_range::<u128>(Some(&lease)), None);
        lease.end = "1".into();
        assert_eq!(numerical_range::<u128>(Some(&lease)), None);
        lease.end = u128::MAX.to_string();
        assert_eq!(numerical_range::<u64>(Some(&lease)), None);
        assert_eq!(numerical_range::<u128>(None), None);
    }

    #[test]
    fn statement_buffer_accepts_boundary_and_rejects_without_truncation() {
        let mut bytes = vec![b'a'; MAX_STATEMENT_BYTES - 2];
        assert_eq!(append_statement_chunk(&mut bytes, b"bc"), Some(()));
        assert_eq!(bytes.len(), MAX_STATEMENT_BYTES);
        assert_eq!(append_statement_chunk(&mut bytes, b"d"), None);
        assert_eq!(bytes.len(), MAX_STATEMENT_BYTES);
        assert_eq!(&bytes[MAX_STATEMENT_BYTES - 2..], b"bc");
        assert_eq!(append_statement_chunk(&mut bytes, b""), Some(()));
        let mut empty = Vec::new();
        assert_eq!(append_statement_chunk(&mut empty, &vec![0; MAX_STATEMENT_BYTES + 1]), None);
        assert!(empty.is_empty());
    }

    #[test]
    fn repeated_rejected_drafts_restore_the_matching_feedback_only() {
        let rejected = HashMap::from([
            ("by exact first".to_owned(), "first error".to_owned()),
            ("by exact second".to_owned(), "second error".to_owned()),
        ]);
        let mut feedback = "second error".to_owned();
        assert!(reuse_rejection(&rejected, "by exact first", &mut feedback));
        assert_eq!(feedback, "first error");
        // Distinct bytes must go through validation even if they look similar.
        assert!(!reuse_rejection(&rejected, "by exact first\n", &mut feedback));
        assert_eq!(feedback, "first error");
        assert!(!reuse_rejection(&HashMap::new(), "by exact first", &mut feedback));
    }

    use super::*;

    fn account_fixture(id: &str, enabled: bool, cooldown_until_ms: u64) -> crate::accounts::Account {
        crate::accounts::Account {
            id: id.into(), provider_id: "fixture".into(), provider_name: "Fixture".into(),
            label: "Local fixture".into(), auth_method: crate::llm::AuthMethod::ApiKey,
            model: "fixture".into(), model_label: None, base_url: None, enabled,
            cooldown_until_ms, drafted_count: 0, verified_count: 0, tokens_used: 0,
            created_at_ms: 0,
        }
    }

    #[test]
    fn free_only_defaults_false_for_existing_configs() {
        let legacy = json!({"scale":"eco", "run_llm":true, "run_cpu":false, "run_gpu":false});
        let config: ContributionConfig = serde_json::from_value(legacy.clone()).unwrap();
        assert!(!config.free_only);
        let mut explicit = legacy;
        explicit["free_only"] = json!(true);
        assert!(serde_json::from_value::<ContributionConfig>(explicit).unwrap().free_only);
    }

    #[test]
    fn free_scheduler_excludes_paid_overridden_and_exhausted_accounts() {
        let dir = tempfile::tempdir().unwrap();
        let store = crate::accounts::AccountStore::in_memory(dir.path().join("accounts.json"));
        let paid = account_fixture("paid", true, 0);
        let mut free = account_fixture("free", true, 0);
        free.provider_id = "openrouter".into();
        free.model = "openrouter/free".into();
        let mut overridden = free.clone();
        overridden.id = "override".into();
        overridden.base_url = Some("https://example.invalid/v1".into());
        store.edit(|pool| { pool.upsert(paid); pool.upsert(overridden); });
        let intake = ProblemIntake::default();
        assert!(!has_schedulable_account(&store, 0, true, &intake));
        assert!(acquire_account(&store, 0, true, &intake).is_none());
        store.edit(|pool| pool.upsert(free.clone()));
        assert!(has_schedulable_account(&store, 0, true, &intake));
        for _ in 0..4 {
            assert_eq!(acquire_account(&store, 0, true, &intake).unwrap().id, "free");
        }
        intake.exhaust_free_account(&free);
        // Quota exhaustion survives cooldown expiry for all lanes in this run.
        assert!(!has_schedulable_account(&store, u64::MAX, true, &intake));
        assert!(acquire_account(&store, u64::MAX, true, &intake).is_none());
        assert!(has_schedulable_account(&store, 0, false, &intake));
        // Explicitly starting a new contribution creates a fresh session.
        assert!(has_schedulable_account(&store, 0, true, &ProblemIntake::default()));
    }

    #[test]
    fn idle_account_check_matches_pool_without_recreating_account_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("accounts.json");
        let store = crate::accounts::AccountStore::in_memory(&path);
        store.edit(|pool| {
            pool.upsert(account_fixture("disabled", false, 0));
            pool.upsert(account_fixture("cooling", true, 200));
        });
        for now in [0, 199, 200, 201] {
            let expected = store.edit(|pool| pool.active_count(now) > 0);
            std::fs::remove_file(&path).unwrap();
            assert_eq!(has_ready_account(&store, now), expected);
            assert!(!path.exists(), "idle readiness must not persist account data");
        }
    }

    #[tokio::test]
    async fn concurrent_lanes_reserve_each_problem_only_once() {
        let intake = Arc::new(ProblemIntake::default());
        let mut handles = Vec::new();
        for _ in 0..6 {
            let intake = intake.clone();
            handles.push(tokio::spawn(async move {
                let candidate = ProblemCandidate { id: "fixture-root".into(), liquid_points: 1.0, statement: "theorem main : True := by sorry".into(), code_lines: 1 };
                intake.claim(candidate).is_some()
            }));
        }
        let mut admitted = 0;
        for handle in handles { admitted += usize::from(handle.await.unwrap()); }
        assert_eq!(admitted, 1);
        assert_eq!(intake.claimed.lock().unwrap().ids.len(), 1);
    }

    #[tokio::test]
    async fn pending_direct_fetch_does_not_block_hub_reservations() {
        let intake = Arc::new(ProblemIntake::default());
        let pending_direct = intake.direct_skipped.lock().await;
        let other_lane = intake.clone();
        let claim = tokio::spawn(async move {
            other_lane.claim(ProblemCandidate {
                id: "hub-fixture".into(), liquid_points: 1.0,
                statement: "theorem main : True := by sorry".into(), code_lines: 1,
            })
        });
        let result = tokio::time::timeout(std::time::Duration::from_secs(1), claim).await;
        assert!(result.expect("hub claim blocked on unrelated direct intake").unwrap().is_some());
        drop(pending_direct);
        let mut direct = intake.direct_skipped.lock().await;
        intake.absorb_claims(&mut direct);
        assert!(direct.contains("hub-fixture"));
        assert!(intake.claimed.lock().unwrap().pending_direct.is_empty());
        intake.absorb_claims(&mut direct);
        assert_eq!(direct.len(), 1);
    }

    #[test]
    #[ignore = "small local filesystem profile; run explicitly, never calls a provider"]
    fn profile_idle_account_checks() {
        let dir = tempfile::tempdir().unwrap();
        let store = crate::accounts::AccountStore::in_memory(dir.path().join("accounts.json"));
        store.edit(|pool| pool.upsert(account_fixture("ready", true, 0)));
        let start = std::time::Instant::now();
        let old_count: usize = (0..100).map(|_| usize::from(store.edit(|p| p.active_count(1) > 0))).sum();
        let old = start.elapsed();
        let start = std::time::Instant::now();
        let new_count: usize = (0..100).map(|_| usize::from(has_ready_account(&store, 1))).sum();
        let new = start.elapsed();
        assert_eq!(old_count, new_count);
        println!("100 idle checks: persisted={old:?}, read_only={new:?}; same ready count={new_count}");
    }

    #[test]
    fn stale_controller_cleanup_preserves_replacement_engine() {
        let old = Arc::new(1);
        let replacement = Arc::new(2);
        let mut slot = Some(replacement.clone());
        assert!(take_if_owned(&mut slot, &old).is_none());
        assert!(Arc::ptr_eq(slot.as_ref().unwrap(), &replacement));
        assert!(Arc::ptr_eq(&take_if_owned(&mut slot, &replacement).unwrap(), &replacement));
        assert!(slot.is_none());
    }

    #[tokio::test]
    async fn free_exhaustion_stops_only_llm_only_sessions() {
        for run_cpu in [false, true] {
            let cfg = ContributionConfig { scale: ScaleId::Eco, run_llm: true, free_only: true, run_cpu, run_gpu: false };
            let c = Contribution::new_with_tokens(
                CancellationToken::new(),
                Arc::new(swarm::ComputeGuard::default()),
                Stats { config: Some(cfg), llm_lanes: 2, ..Default::default() },
            );
            retire_free_lane(&c, 0);
            assert!(!c.stop.is_cancelled());
            retire_free_lane(&c, 1);
            assert!(c.llm_stop.is_cancelled());
            assert_eq!(c.stop.is_cancelled(), !run_cpu);
            assert_eq!(c.stats().llm_lanes, 0);
        }
    }

    #[tokio::test]
    async fn hierarchical_cancellation_shuts_down_all_workers_with_zero_orphans() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::new_for_test(dir.path().to_path_buf()).unwrap());
        let app_shutdown = CancellationToken::new();
        let cfg = ContributionConfig {
            scale: ScaleId::Eco,
            run_llm: true,
            run_cpu: false,
            run_gpu: false,
            free_only: false,
        };
        let contribution = start_with_options(
            &state,
            cfg,
            Some(app_shutdown.clone()),
            Arc::new(swarm::ComputeGuard::default()),
        );
        state.set_contribution(Some(contribution.clone()));
        assert!(contribution.active_tasks() >= 3, "expected coordinator + llm lane + heartbeat");
        assert!(!contribution.stop.is_cancelled());

        // Cancelling only hub workers must not stop compute or LLM subsystems.
        contribution.cancel_hub_workers();
        assert!(contribution.hub_stop.is_cancelled());
        assert!(!contribution.compute_stop.is_cancelled());
        assert!(!contribution.llm_stop.is_cancelled());

        // Cancelling the parent app token cascades to the entire contribution tree.
        app_shutdown.cancel();
        assert!(contribution.stop.is_cancelled());
        assert!(contribution.compute_stop.is_cancelled());
        assert!(contribution.llm_stop.is_cancelled());

        tokio::time::timeout(std::time::Duration::from_secs(3), contribution.shutdown())
            .await
            .expect("hierarchical shutdown timed out");
        assert_eq!(contribution.active_tasks(), 0);
        assert!(!contribution.stats().running);
        state.set_contribution(None);
        drop(contribution);
        // AppState owns MeshService (which holds its own tokio Runtime); drop off the async worker.
        tokio::task::spawn_blocking(move || drop(state)).await.unwrap();
    }

    #[tokio::test]
    async fn compute_guard_pauses_cpu_on_thermal_and_resumes_on_override() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::new_for_test(dir.path().to_path_buf()).unwrap());
        let guard = Arc::new(swarm::ComputeGuard::with_state(
            swarm::MobileResourcePolicy::default(),
            swarm::DeviceResourceState {
                on_battery: false,
                battery_pct: Some(85),
                thermal_level: swarm::ThermalLevel::Serious,
                metered_network: false,
            },
        ));
        let cfg = ContributionConfig {
            scale: ScaleId::Eco,
            run_llm: false,
            run_cpu: true,
            run_gpu: true,
            free_only: false,
        };
        let contribution = start_with_guard(&state, cfg, guard.clone());
        let initial = contribution.stats();
        assert!(initial.compute_paused);
        assert!(initial.cpu_status.starts_with("paused: thermal throttling"));
        assert!(initial.gpu_status.starts_with("paused: thermal throttling"));
        assert!(state.hunter.lock().unwrap().is_none(), "CPU hunter must stay stopped while thermally throttled");

        // Explicit override resumes compute on the next coordinator tick.
        guard.set_override(true);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while contribution.stats().compute_paused && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(!contribution.stats().compute_paused);
        assert!(state.hunter.lock().unwrap().is_some(), "CPU hunter should resume after override");

        // Clean shutdown stops hunter and leaves zero orphan tasks.
        tokio::time::timeout(std::time::Duration::from_secs(5), contribution.shutdown())
            .await
            .expect("prover shutdown timed out");
        assert_eq!(contribution.active_tasks(), 0);
        assert!(state.hunter.lock().unwrap().is_none());
        assert!(!contribution.stats().running);
        drop(contribution);
        tokio::task::spawn_blocking(move || drop(state)).await.unwrap();
    }

    #[tokio::test]
    async fn poll_outcome_returns_immediately_when_cancelled() {
        let stop = CancellationToken::new();
        stop.cancel();
        let started = std::time::Instant::now();
        let (status, feedback) = poll_outcome("http://127.0.0.1:9", "pub_node", "sub_1", &stop).await;
        assert_eq!(status, "cancelled");
        assert!(feedback.is_empty());
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
    }

    #[tokio::test]
    async fn cancellation_does_not_start_already_stopped_work() {
        let stop = CancellationToken::new();
        stop.cancel();
        let polled = std::sync::atomic::AtomicBool::new(false);
        let result = until_stopped(&stop, async {
            polled.store(true, std::sync::atomic::Ordering::Relaxed);
            7
        }).await;
        assert_eq!(result, None);
        assert!(!polled.load(std::sync::atomic::Ordering::Relaxed));
    }

    #[tokio::test]
    async fn cancellation_drops_pending_work_and_returns_completed_results() {
        use std::sync::atomic::{AtomicBool, Ordering};
        struct OnDrop<'a>(&'a AtomicBool);
        impl Drop for OnDrop<'_> {
            fn drop(&mut self) { self.0.store(true, Ordering::Relaxed); }
        }
        let stop = CancellationToken::new();
        let started = tokio::sync::Notify::new();
        let dropped = AtomicBool::new(false);
        let work = until_stopped(&stop, async {
            let _guard = OnDrop(&dropped);
            started.notify_one();
            std::future::pending::<()>().await;
        });
        let cancel = async {
            started.notified().await;
            stop.cancel();
        };
        let (result, ()) = tokio::join!(work, cancel);
        assert_eq!(result, None);
        assert!(dropped.load(Ordering::Relaxed));
        assert_eq!(until_stopped(&CancellationToken::new(), async { 7 }).await, Some(7));
    }

    #[test]
    fn scales_match_the_mobile_presets() {
        let big = scale(ScaleId::BigWay);
        assert_eq!(big.parallel_llm_lanes, 6);
        assert_eq!(big.max_repair_attempts, 4);
        assert_eq!(big.gpu_batch_size, 131_072);
        assert_eq!(big.thermal_cap_pct, 85);
        assert_eq!(scale(ScaleId::Eco).parallel_llm_lanes, 1);
        assert_eq!(scale(ScaleId::Turbo).thermal_cap_pct, 70);
        assert_eq!(serde_json::to_value(&ScaleId::BigWay).unwrap(), "big_way");
    }

    #[test]
    fn log_ring_keeps_the_tail() {
        let ring = LogRing::default();
        for i in 0..450 {
            ring.push(format!("line {i}"));
        }
        let snap = ring.snapshot();
        assert_eq!(snap.len(), 400);
        assert_eq!(snap[0].1, "line 50");
        assert_eq!(snap[399].1, "line 449");
    }

    #[test]
    fn stats_serialize_snake_case_for_the_ui() {
        let s = Stats { running: true, llm_lanes: 3, ..Default::default() };
        let v = serde_json::to_value(&s).unwrap();
        assert_eq!(v["running"], true);
        assert_eq!(v["llm_lanes"], 3);
        assert!(v.get("llmLanes").is_none());
    }
}
