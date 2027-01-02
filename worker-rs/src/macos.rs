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
    let host = *HOST.get_or_init(|| unsafe { mach_host_self() });
    let mut ticks = [0u32; 4];
    let mut count = 4;
    if unsafe { host_statistics(host, 3, ticks.as_mut_ptr().cast(), &mut count) } != 0 || count != 4
    {
        BUDGET.store(1, Ordering::Relaxed);
        return high_load;
    }
    let Some(prev) = PREVIOUS.lock().unwrap().replace(ticks) else {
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
}
pub fn load() -> Option<f64> {
    let mut value = 0.0;
    let ok = unsafe { getloadavg(&mut value, 1) };
    (ok == 1 && value.is_finite() && value >= 0.0).then_some(value)
}
pub fn memory_pressure() -> Option<u32> {
    let mut level = 0u32;
    let mut len = std::mem::size_of::<u32>();
    let ok = unsafe {
        sysctlbyname(
            b"kern.memorystatus_vm_pressure_level\0".as_ptr().cast(),
            (&mut level as *mut u32).cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    (ok == 0 && len == std::mem::size_of::<u32>()).then_some(level)
}
pub fn available_memory() -> Option<u64> {
    // HOST_VM_INFO uses 15 32-bit words (Darwin vm_statistics_data_t).
    // Its free_count already includes speculative pages: do not add twice.
    static HOST: OnceLock<u32> = OnceLock::new();
    let host = *HOST.get_or_init(|| unsafe { mach_host_self() });
    let mut info = [0i32; 15];
    let mut count = 15u32;
    let ok = unsafe { host_statistics(host, 2, info.as_mut_ptr(), &mut count) };
    let pagesize = unsafe { getpagesize() };
    if ok != 0 || count < 4 || pagesize <= 0 {
        return None;
    }
    Some((info[0] as u32 as u64 + info[2] as u32 as u64) * pagesize as u64)
}
