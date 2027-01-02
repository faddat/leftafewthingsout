//! Framework-independent CPU/GPU control. Call blocking GPU helpers from a worker
//! thread; UI runtimes own scheduling, command handlers and event emission.
use std::sync::Arc;

use crate::hunter::{Hit, HunterConfig, HunterEngine, HunterStats};
use crate::state::AppState;

pub fn with_hunter<T>(state: &AppState, f: impl FnOnce(&Arc<HunterEngine>) -> T, default: T) -> T {
    match state.hunter.lock().unwrap().as_ref() {
        Some(h) => f(h),
        None => default,
    }
}

pub fn hunter_start(state: &AppState, config: HunterConfig) -> HunterStats {
    if let Some(old) = state.hunter.lock().unwrap().as_ref() {
        if !old.stopped() {
            return old.stats();
        }
    }
    let engine = HunterEngine::start(config);
    let stats = engine.stats();
    *state.hunter.lock().unwrap() = Some(engine);
    stats
}

pub fn hunter_stop(state: &AppState) -> HunterStats {
    if let Some(old) = state.hunter.lock().unwrap().take() {
        old.stop();
    }
    HunterStats { running: false, ..Default::default() }
}

pub fn hunter_stats(state: &AppState) -> HunterStats {
    with_hunter(state, |h| h.stats(), HunterStats::default())
}

pub fn hunter_set_cursors(state: &AppState, a000215: Option<String>, a085053: Option<String>) -> HunterStats {
    let a = a000215.and_then(|s| s.trim().parse::<u128>().ok());
    let b = a085053.and_then(|s| s.trim().parse::<u64>().ok());
    with_hunter(state, |h| h.set_cursors(a, b), ());
    hunter_stats(state)
}

pub fn hunter_set_duty(state: &AppState, pct: u8) -> HunterStats {
    with_hunter(state, |h| h.set_duty(pct), ());
    hunter_stats(state)
}

pub fn hunter_take_hits(state: &AppState) -> Vec<Hit> {
    with_hunter(state, |h| h.take_hits(), Vec::new())
}

/// Initialise and cache the probe on the caller's dedicated worker thread.
/// UI/prover callers read the cache; they never initialise the device implicitly.
pub fn initialize_gpu(state: &AppState) {
    #[cfg(feature = "gpu")]
    let result = crate::gpu::GpuHunter::new().map(Arc::new);
    #[cfg(not(feature = "gpu"))]
    let result: Result<Arc<crate::gpu::GpuHunter>, String> = Err("built without the `gpu` feature (cargo build --no-default-features)".into());
    let text = match &result {
        Ok(g) => format!("{} · {}", g.backend(), g.device_name()),
        Err(e) => format!("unavailable: {}", e.split_whitespace().collect::<Vec<_>>().join(" ")),
    };
    let _ = state.gpu.set(result);
    log::info!("gpu probe: {text}");
    let _ = state.gpu_info.set(text);
}

fn gpu(state: &AppState) -> Result<Arc<crate::gpu::GpuHunter>, String> {
    match state.gpu.get() {
        Some(Ok(g)) => Ok(g.clone()),
        Some(Err(e)) => Err(e.clone()),
        None => Err("GPU not probed yet; retry in a moment".into()),
    }
}

pub fn gpu_probe(state: &AppState) -> crate::gpu::GpuProbe {
    match gpu(state) {
        Ok(g) => crate::gpu::GpuProbe {
            available: true,
            backend: Some(g.backend().to_string()),
            device_name: Some(g.device_name().to_string()),
            driver: None,
            reason: None,
        },
        Err(e) => crate::gpu::GpuProbe { available: false, backend: None, device_name: None, driver: None, reason: Some(e) },
    }
}

#[derive(Clone, Debug, serde::Deserialize)]
#[cfg_attr(not(feature = "gpu"), allow(dead_code))]
pub struct GpuDispatch {
    pub task: String,
    /// Decimal u64 as a string (exceeds JS safe integers).
    pub start_n: String,
    pub count: u32,
}

/// Blocking dispatch and readback. Runtime adapters must schedule this off their reactor.
pub fn gpu_dispatch(state: &AppState, req: GpuDispatch) -> Result<crate::gpu::GpuBatch, String> {
    #[cfg(feature = "gpu")]
    {
        let g = gpu(state)?;
        let start: u64 = req.start_n.trim().parse().map_err(|_| "start_n must be a decimal u64")?;
        let task = match req.task.as_str() {
            "oeis-a085053" | "a085053" => crate::gpu::Task::A085053,
            "oeis-a000215" | "a000215" => crate::gpu::Task::A000215,
            other => return Err(format!("unknown task {other}")),
        };
        g.dispatch(task, start, req.count)
    }
    #[cfg(not(feature = "gpu"))]
    {
        let _ = (state, req);
        Err("built without the `gpu` feature".into())
    }
}
