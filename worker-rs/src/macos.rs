//! Native macOS telemetry; these APIs obey the same sandbox as the process.
use std::{
    ffi::{c_char, c_int, c_void},
    sync::OnceLock,
};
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
