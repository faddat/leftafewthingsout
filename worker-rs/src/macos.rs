//! Native macOS telemetry; these APIs obey the same sandbox as the process.
use std::{
    ffi::{c_char, c_int, c_void},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Mutex, OnceLock,
    },
};

// Re-evaluate at the existing pressure sampler's cadence. Darwin load average
// can remain high while a GPU workload leaves much of the CPU idle.
static BUDGET: AtomicUsize = AtomicUsize::new(usize::MAX);
pub fn budget(max: usize) -> usize {
    max.min(BUDGET.load(Ordering::Relaxed))
}

fn next_budget(current: usize, cpus: usize, busy: f64, high_load: bool) -> usize {
    if busy < crate::governor::CPU_TARGET {
        (current + 1).min(cpus)
    } else if high_load && busy >= crate::governor::CPU_TARGET {
        current.saturating_sub(1).max(1)
    } else {
        current
    }
}

pub fn cpu_pressure(cpus: usize, high_load: bool) -> bool {
    static PREVIOUS: Mutex<Option<[u32; 4]>> = Mutex::new(None);
    static ENABLED: OnceLock<bool> = OnceLock::new();
    if !*ENABLED.get_or_init(|| std::env::var("LTS_MAC_ADAPTIVE").as_deref() == Ok("1")) {
        return high_load;
    }
    static HOST: OnceLock<u32> = OnceLock::new();
    // SAFETY: `mach_host_self` is a thread-safe Mach trap with no pointer arguments.
    let host = *HOST.get_or_init(|| unsafe { mach_host_self() });
    let mut ticks = [0u32; 4];
    let mut count = 4;
    // SAFETY: `ticks` has capacity for 4 `u32` (4 `natural_t` = `HOST_CPU_LOAD_INFO_COUNT`)
    // and `count` is initialized to 4, matching `HOST_CPU_LOAD_INFO` (flavor 3).
    if unsafe { host_statistics(host, 3, ticks.as_mut_ptr().cast(), &mut count) } != 0 || count != 4
    {
        BUDGET.store(1, Ordering::Relaxed);
        return high_load;
    }
    let Some(prev) = PREVIOUS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .replace(ticks)
    else {
        BUDGET.store(1, Ordering::Relaxed);
        return high_load;
    };
    let delta: [u64; 4] = std::array::from_fn(|i| ticks[i].wrapping_sub(prev[i]) as u64);
    let total: u64 = delta.iter().sum();
    if total == 0 {
        return high_load;
    }
    let busy = 1.0 - delta[2] as f64 / total as f64;
    let old = budget(cpus);
    BUDGET.store(next_budget(old, cpus, busy, high_load), Ordering::Relaxed);
    high_load && busy >= crate::governor::CPU_TARGET && old == 1
}

#[test]
fn adaptive_capacity_uses_measured_idle_ticks() {
    assert_eq!(next_budget(2, 12, 0.4, true), 3);
    assert_eq!(next_budget(12, 12, 0.8, false), 12);
    assert_eq!(next_budget(6, 12, 0.99, true), 7);
    assert_eq!(next_budget(6, 12, 1.0, true), 5);
    assert_eq!(next_budget(1, 12, 1.0, true), 1);
}
// SAFETY: Standard Darwin libSystem ABI signatures from `<stdlib.h>`, `<sys/sysctl.h>`,
// `<mach/mach_host.h>`, `<unistd.h>`, and `<notify.h>`.
unsafe extern "C" {
    fn getloadavg(values: *mut f64, count: c_int) -> c_int;
    fn sysctlbyname(
        name: *const c_char,
        old: *mut c_void,
        len: *mut usize,
        new: *mut c_void,
        newlen: usize,
    ) -> c_int;
    fn mach_host_self() -> u32;
    fn host_statistics(host: u32, flavor: c_int, info: *mut c_int, count: *mut u32) -> c_int;
    fn getpagesize() -> c_int;
    fn notify_register_check(name: *const c_char, out_token: *mut c_int) -> u32;
    fn notify_get_state(token: c_int, state64: *mut u64) -> u32;
    fn notify_cancel(token: c_int) -> u32;
}
pub fn load() -> Option<f64> {
    let mut value = 0.0;
    // SAFETY: `value` is a valid, aligned `f64` out-parameter matching `count = 1`.
    let ok = unsafe { getloadavg(&mut value, 1) };
    (ok == 1 && value.is_finite() && value >= 0.0).then_some(value)
}
pub fn memory_pressure() -> Option<u32> {
    let mut level = 0u32;
    let mut len = std::mem::size_of::<u32>();
    // SAFETY: NUL-terminated static sysctl key; `level` is a valid `u32` buffer whose byte size
    // is passed in `len`, and `new` is null with `newlen = 0` (read-only query).
    let ok = unsafe {
        sysctlbyname(
            c"kern.memorystatus_vm_pressure_level".as_ptr(),
            (&mut level as *mut u32).cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    (ok == 0 && len == std::mem::size_of::<u32>()).then_some(level)
}

fn normalize_xcpm_thermal_level(raw: u32) -> u32 {
    match raw {
        0 => 0,
        1..=49 => 1,
        50..=79 => 2,
        _ => 3,
    }
}

/// Native macOS thermal pressure level (`OSThermalPressureLevel` via Darwin notifyd,
/// matching `NSProcessInfo.processInfo.thermalState`: 0=Nominal, 1=Moderate/Fair,
/// 2=Heavy/Serious, 3=Trapping/Critical, 4=Sleeping).
/// Falls back to Intel `machdep.xcpm.cpu_thermal_level` via `sysctlbyname` if notifyd fails.
pub fn thermal_pressure_level() -> Option<u32> {
    let mut token: c_int = 0;
    // SAFETY: NUL-terminated static Darwin notification key (`kOSThermalNotificationPressureLevelName`);
    // `token` is a valid aligned `c_int` out-parameter.
    let reg = unsafe {
        notify_register_check(
            c"com.apple.system.thermalpressurelevel".as_ptr(),
            &mut token,
        )
    };
    if reg == 0 {
        let mut state: u64 = 0;
        // SAFETY: `token` was validly registered by `notify_register_check`, and `state` is
        // a valid aligned `u64` out-parameter.
        let got = unsafe { notify_get_state(token, &mut state) };
        // SAFETY: `token` is owned by this call and cancelled exactly once to avoid leaks.
        unsafe {
            notify_cancel(token);
        }
        if got == 0 {
            return Some(state.min(u32::MAX as u64) as u32);
        }
    }
    let mut xcpm_level = 0u32;
    let mut len = std::mem::size_of::<u32>();
    // SAFETY: NUL-terminated static sysctl key; `xcpm_level` is a valid `u32` buffer whose
    // byte size is passed in `len`, and `new` is null with `newlen = 0` (read-only query).
    let ok = unsafe {
        sysctlbyname(
            c"machdep.xcpm.cpu_thermal_level".as_ptr(),
            (&mut xcpm_level as *mut u32).cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    (ok == 0 && len == std::mem::size_of::<u32>()).then(|| normalize_xcpm_thermal_level(xcpm_level))
}

pub fn available_memory() -> Option<u64> {
    // HOST_VM_INFO uses 15 32-bit words (Darwin vm_statistics_data_t).
    // Its free_count already includes speculative pages: do not add twice.
    static HOST: OnceLock<u32> = OnceLock::new();
    // SAFETY: `mach_host_self` is a thread-safe Mach trap with no pointer arguments.
    let host = *HOST.get_or_init(|| unsafe { mach_host_self() });
    let mut info = [0i32; 15];
    let mut count = 15u32;
    // SAFETY: `info` holds 15 `i32` (`HOST_VM_INFO_COUNT`) and `count` is set to 15,
    // matching `HOST_VM_INFO` (flavor 2).
    let ok = unsafe { host_statistics(host, 2, info.as_mut_ptr(), &mut count) };
    // SAFETY: `getpagesize` takes no arguments and returns a process-constant page size.
    let pagesize = unsafe { getpagesize() };
    if ok != 0 || count < 4 || pagesize <= 0 {
        return None;
    }
    Some((info[0] as u32 as u64 + info[2] as u32 as u64) * pagesize as u64)
}

#[test]
fn xcpm_thermal_level_normalizes_to_pressure_tiers() {
    assert_eq!(normalize_xcpm_thermal_level(0), 0);
    assert_eq!(normalize_xcpm_thermal_level(25), 1);
    assert_eq!(normalize_xcpm_thermal_level(50), 2);
    assert_eq!(normalize_xcpm_thermal_level(85), 3);
}
