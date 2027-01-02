//! Framework-independent CPU/GPU control. Call blocking GPU helpers from a worker
//! thread; UI runtimes own scheduling, command handlers and event emission.
use std::sync::{Arc, MutexGuard};

use crate::hunter::{Hit, HunterConfig, HunterEngine, HunterStats};
use crate::state::AppState;

fn lock_hunter(state: &AppState) -> MutexGuard<'_, Option<Arc<HunterEngine>>> {
    state.hunter.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn with_hunter<T>(state: &AppState, f: impl FnOnce(&Arc<HunterEngine>) -> T, default: T) -> T {
    match lock_hunter(state).as_ref() {
        Some(h) => f(h),
        None => default,
    }
}

pub fn hunter_start(state: &AppState, config: HunterConfig) -> HunterStats {
    let mut guard = lock_hunter(state);
    if let Some(old) = guard.as_ref() {
        if !old.stopped() {
            return old.stats();
        }
    }
    let engine = HunterEngine::start(config);
    let stats = engine.stats();
    *guard = Some(engine);
    stats
}

pub fn hunter_stop(state: &AppState) -> HunterStats {
    let old = lock_hunter(state).take();
    if let Some(old) = old {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn test_state() -> (tempfile::TempDir, AppState) {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::new_for_test(dir.path().into()).unwrap();
        (dir, state)
    }

    #[test]
    fn idle_compute_state_summaries_report_stopped_hunter_and_unprobed_gpu() {
        let (_dir, state) = test_state();

        let stats = hunter_stats(&state);
        assert!(!stats.running);
        assert_eq!(stats.threads, 0);
        assert_eq!(stats.tested, 0);
        assert_eq!(stats.hits, 0);
        assert!(hunter_take_hits(&state).is_empty());
        assert!(!with_hunter(&state, |_| true, false));

        let probe = gpu_probe(&state);
        assert!(!probe.available);
        assert!(probe.backend.is_none());
        assert!(probe.device_name.is_none());
        assert_eq!(
            probe.reason.as_deref(),
            Some("GPU not probed yet; retry in a moment")
        );

        let dispatch = gpu_dispatch(
            &state,
            GpuDispatch {
                task: "a085053".into(),
                start_n: "100".into(),
                count: 64,
            },
        );
        assert!(dispatch.is_err());
    }

    #[test]
    fn gpu_probe_reports_cached_unavailable_reason() {
        let (_dir, state) = test_state();
        let _ = state.gpu.set(Err("adapter lacks SHADER_INT64".into()));

        let probe = gpu_probe(&state);
        assert!(!probe.available);
        assert!(probe.backend.is_none());
        assert!(probe.device_name.is_none());
        assert_eq!(probe.reason.as_deref(), Some("adapter lacks SHADER_INT64"));

        let dispatch = gpu_dispatch(
            &state,
            GpuDispatch {
                task: "oeis-a085053".into(),
                start_n: "100".into(),
                count: 16,
            },
        );
        assert!(dispatch.is_err());
    }

    #[test]
    fn hunter_lifecycle_summaries_and_controls_update_cleanly() {
        let (_dir, state) = test_state();

        let started = hunter_start(
            &state,
            HunterConfig {
                cursor_a000215: 50_000_000_001,
                cursor_a085053: 50_000_000_000,
                duty_cycle_pct: 30,
                threads: 1,
                run_a000215: false,
                run_a085053: true,
            },
        );
        assert!(started.running);
        assert_eq!(started.threads, 1);
        assert_eq!(started.duty_cycle_pct, 30);
        assert!(with_hunter(&state, |h| !h.stopped(), false));

        // Starting again while already running returns the existing running summary.
        let second = hunter_start(
            &state,
            HunterConfig {
                cursor_a000215: 70_000_000_001,
                cursor_a085053: 70_000_000_000,
                duty_cycle_pct: 80,
                threads: 2,
                run_a000215: false,
                run_a085053: true,
            },
        );
        assert!(second.running);
        assert_eq!(second.threads, 1);
        assert_eq!(second.duty_cycle_pct, 30);

        let updated_duty = hunter_set_duty(&state, 65);
        assert_eq!(updated_duty.duty_cycle_pct, 65);

        let updated_cursors = hunter_set_cursors(
            &state,
            Some("50000000111".into()),
            Some("not-a-number".into()),
        );
        assert!(updated_cursors.running);
        assert_eq!(updated_cursors.cursor_a000215, "50000000111");

        let stopped = hunter_stop(&state);
        assert!(!stopped.running);
        assert!(!hunter_stats(&state).running);
        assert!(!with_hunter(&state, |_| true, false));
    }

    #[test]
    fn hunter_controls_recover_from_poisoned_mutex_without_panicking() {
        let (_dir, state) = test_state();
        std::thread::scope(|s| {
            let _ = s
                .spawn(|| {
                    let _guard = state.hunter.lock().unwrap();
                    panic!("simulate poisoned hunter mutex");
                })
                .join();
        });
        assert!(state.hunter.is_poisoned());

        assert!(!hunter_stats(&state).running);
        assert!(!with_hunter(&state, |_| true, false));
        assert!(hunter_take_hits(&state).is_empty());
        assert!(!hunter_stop(&state).running);
    }
}
