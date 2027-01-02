use crate::Result;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

pub(crate) const ARITH: &str = include_str!("arithmetic.shader");
pub(crate) const DEFAULT_SAFE_CHUNK: usize = 4096;
pub(crate) const MIN_SAFE_CHUNK: usize = 64;
pub(crate) const TARGET_FRAME_MS: u64 = 80;

/// Adaptive dispatch chunk controller for Metal (keeps chunks <= `DEFAULT_SAFE_CHUNK`,
/// halves on GPU failure or frame-budget overrun, and recovers gently when fast).
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) struct AdaptiveBatch {
    current: AtomicUsize,
    max_chunk: usize,
}

#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
impl AdaptiveBatch {
    pub(crate) fn new(max_chunk: usize) -> Self {
        let clamped = max_chunk.clamp(1, DEFAULT_SAFE_CHUNK);
        Self {
            current: AtomicUsize::new(clamped),
            max_chunk: clamped,
        }
    }

    pub(crate) fn current(&self) -> usize {
        self.current.load(Ordering::Relaxed)
    }

    pub(crate) fn next_chunk(&self, remaining: usize) -> usize {
        if remaining == 0 {
            return 0;
        }
        remaining.min(self.current()).max(1)
    }

    /// Halves the active chunk size after a Metal command timeout/failure.
    /// Returns `None` if the failed dispatch was already down to 1 element.
    pub(crate) fn on_timeout_or_error(&self, failed_chunk: usize) -> Option<usize> {
        if failed_chunk <= 1 {
            return None;
        }
        let halved = (failed_chunk / 2).max(1);
        self.current.store(halved, Ordering::Relaxed);
        Some(halved)
    }

    /// Adjusts chunk size against the ~80ms frame budget after a successful dispatch.
    pub(crate) fn on_success(&self, dispatched: usize, elapsed: Duration) {
        let target = Duration::from_millis(TARGET_FRAME_MS);
        let cur = self.current();
        if elapsed > target {
            let floor = MIN_SAFE_CHUNK.min(self.max_chunk);
            let halved = (dispatched / 2).max(floor).min(cur);
            self.current.store(halved, Ordering::Relaxed);
        } else if dispatched >= cur && elapsed < target / 2 && cur < self.max_chunk {
            let grown = (cur + (cur / 4).max(1)).min(self.max_chunk);
            self.current.store(grown, Ordering::Relaxed);
        }
    }
}

/// Splits a range `[start, start + count)` into safe chunks bounded by `max_chunk <= DEFAULT_SAFE_CHUNK`.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn plan_safe_chunks(start: u64, count: usize, max_chunk: usize) -> Vec<(u64, usize)> {
    let limit = max_chunk.clamp(1, DEFAULT_SAFE_CHUNK);
    let mut chunks = Vec::new();
    let mut done = 0usize;
    while done < count {
        let n = (count - done).min(limit);
        chunks.push((start + done as u64, n));
        done += n;
    }
    chunks
}

#[cfg(target_os = "macos")]
mod imp {
    use super::*;
    use metal::*;
    use std::time::Instant;

    pub struct Gpu {
        device: Device,
        queue: CommandQueue,
        pipeline: ComputePipelineState,
        #[cfg_attr(not(test), allow(dead_code))]
        a000215_pipeline: ComputePipelineState,
        adaptive: AdaptiveBatch,
    }

    impl Gpu {
        pub fn new() -> Result<Self> {
            let device = Device::system_default().ok_or("no Metal device")?;
            let source = format!(
                "#include <metal_stdlib>\nusing namespace metal;\n{ARITH}\n\
                 kernel void sweep(constant ulong *p [[buffer(0)]], device uint *out [[buffer(1)]], uint gid [[thread_position_in_grid]]) {{ if (gid < p[2]) out[gid] = screen(p[0] + ulong(gid), p[1]); }}\n\
                 kernel void sweep_a000215(constant ulong *p [[buffer(0)]], device uint *out [[buffer(1)]], uint gid [[thread_position_in_grid]]) {{ if (gid < p[1]) out[gid] = a000215_screen(p[0] + ulong(gid)); }}"
            );
            let library = device.new_library_with_source(&source, &CompileOptions::new())?;
            let function = library.get_function("sweep", None)?;
            let pipeline = device.new_compute_pipeline_state_with_function(&function)?;
            let a000215_fn = library.get_function("sweep_a000215", None)?;
            let a000215_pipeline = device.new_compute_pipeline_state_with_function(&a000215_fn)?;
            eprintln!("GPU: {} (Metal)", device.name());
            let queue = device.new_command_queue();
            Ok(Self {
                device,
                queue,
                pipeline,
                a000215_pipeline,
                adaptive: AdaptiveBatch::new(DEFAULT_SAFE_CHUNK),
            })
        }

        pub fn effective_batch_size(&self, requested: usize) -> usize {
            requested.clamp(1, self.adaptive.current())
        }

        fn dispatch_chunk(
            &self,
            pipeline: &ComputePipelineState,
            params: &[u64],
            count: usize,
        ) -> Result<Vec<u32>> {
            objc::rc::autoreleasepool(|| {
                let param_bytes = std::mem::size_of_val(params) as u64;
                let input = self.device.new_buffer_with_data(
                    params.as_ptr().cast(),
                    param_bytes,
                    MTLResourceOptions::StorageModeShared,
                );
                let output = self
                    .device
                    .new_buffer((count * 4) as u64, MTLResourceOptions::StorageModeShared);
                let command = self.queue.new_command_buffer();
                let enc = command.new_compute_command_encoder();
                enc.set_compute_pipeline_state(pipeline);
                enc.set_buffer(0, Some(&input), 0);
                enc.set_buffer(1, Some(&output), 0);
                let width = pipeline
                    .thread_execution_width()
                    .min(pipeline.max_total_threads_per_threadgroup())
                    .min(count as u64)
                    .max(1);
                enc.dispatch_threads(MTLSize::new(count as u64, 1, 1), MTLSize::new(width, 1, 1));
                enc.end_encoding();
                command.commit();
                command.wait_until_completed();
                if command.status() != MTLCommandBufferStatus::Completed {
                    return Err("Metal command failed".into());
                }
                // SAFETY: `output` was allocated with `MTLResourceOptions::StorageModeShared`
                // for `count * size_of::<u32>()` bytes, the command buffer has completed,
                // and the returned slice is copied before `output` or the autorelease pool ends.
                let slice =
                    unsafe { std::slice::from_raw_parts(output.contents().cast::<u32>(), count) };
                Ok(slice.to_vec())
            })
        }

        pub fn screen(&self, start: u64, count: usize, cap: u64) -> Result<Vec<u32>> {
            if count == 0 {
                return Ok(Vec::new());
            }
            let mut out = Vec::with_capacity(count);
            let mut done = 0usize;
            while done < count {
                let chunk = self.adaptive.next_chunk(count - done);
                let params = [start + done as u64, cap, chunk as u64];
                let t0 = Instant::now();
                match self.dispatch_chunk(&self.pipeline, &params, chunk) {
                    Ok(part) => {
                        let elapsed = t0.elapsed();
                        out.extend(part);
                        done += chunk;
                        self.adaptive.on_success(chunk, elapsed);
                    }
                    Err(err) => {
                        if let Some(halved) = self.adaptive.on_timeout_or_error(chunk) {
                            eprintln!(
                                "Metal chunk {chunk} failed ({err}); retrying with adaptive chunk {halved}"
                            );
                        } else {
                            return Err(err);
                        }
                    }
                }
            }
            Ok(out)
        }

        #[cfg_attr(not(test), allow(dead_code))]
        pub fn screen_a000215(&self, start: u64, count: usize) -> Result<Vec<u32>> {
            if count == 0 {
                return Ok(Vec::new());
            }
            let mut out = Vec::with_capacity(count);
            let mut done = 0usize;
            while done < count {
                let chunk = self.adaptive.next_chunk(count - done);
                let params = [start + done as u64, chunk as u64];
                let t0 = Instant::now();
                match self.dispatch_chunk(&self.a000215_pipeline, &params, chunk) {
                    Ok(part) => {
                        let elapsed = t0.elapsed();
                        out.extend(part);
                        done += chunk;
                        self.adaptive.on_success(chunk, elapsed);
                    }
                    Err(err) => {
                        if let Some(halved) = self.adaptive.on_timeout_or_error(chunk) {
                            eprintln!(
                                "Metal A000215 chunk {chunk} failed ({err}); retrying with adaptive chunk {halved}"
                            );
                        } else {
                            return Err(err);
                        }
                    }
                }
            }
            Ok(out)
        }
    }

    #[allow(unexpected_cfgs)]
    pub fn thermal() -> Option<u8> {
        use objc::{class, msg_send, sel, sel_impl};
        objc::rc::autoreleasepool(|| {
            // SAFETY: `NSProcessInfo.processInfo` returns the shared Objective-C singleton
            // valid within the enclosing autorelease pool; `thermalState` takes no arguments
            // and returns an `NSInteger` (`isize`) thermal state enum.
            unsafe {
                let info: *mut objc::runtime::Object = msg_send![class!(NSProcessInfo), processInfo];
                if info.is_null() {
                    return None;
                }
                let state: isize = msg_send![info, thermalState];
                match state {
                    0 => Some(0),
                    1 => Some(1),
                    2 | 3 => Some(2),
                    _ => None,
                }
            }
        })
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use super::*;
    use ocl::{core, flags, Buffer, Device, Platform, ProQue};

    pub struct Gpu {
        q: ProQue,
    }

    impl Gpu {
        pub fn new() -> Result<Self> {
            let mut selected = None;
            for platform in core::get_platform_ids()
                .unwrap_or_default()
                .into_iter()
                .map(Platform::from)
            {
                if let Ok(devices) = Device::list(platform, Some(flags::DEVICE_TYPE_GPU)) {
                    if let Some(device) = devices.first() {
                        selected = Some((platform, *device));
                        break;
                    }
                }
            }
            let (platform, device) = selected.ok_or("no OpenCL GPU")?;
            let source = format!(
                "{ARITH}\n\
                 __kernel void sweep(ulong start, ulong cap, __global uint *out) {{ size_t i = get_global_id(0); out[i] = screen(start + (ulong)i, cap); }}\n\
                 __kernel void sweep_a000215(ulong start, __global uint *out) {{ size_t i = get_global_id(0); out[i] = a000215_screen(start + (ulong)i); }}"
            );
            eprintln!("GPU: {} (OpenCL)", device.name()?);
            Ok(Self {
                q: ProQue::builder()
                    .platform(platform)
                    .device(device)
                    .src(source)
                    .dims(1)
                    .build()?,
            })
        }

        pub fn effective_batch_size(&self, requested: usize) -> usize {
            requested.max(1)
        }

        pub fn screen(&self, start: u64, count: usize, cap: u64) -> Result<Vec<u32>> {
            if count == 0 {
                return Ok(Vec::new());
            }
            let output = Buffer::<u32>::builder()
                .queue(self.q.queue().clone())
                .len(count)
                .build()?;
            let kernel = self
                .q
                .kernel_builder("sweep")
                .arg(start)
                .arg(cap)
                .arg(&output)
                .global_work_size(count)
                .build()?;
            // SAFETY: OpenCL kernel arguments `(start, cap, output)` match `sweep`'s
            // signature, `output` has length `count == global_work_size`, and `output`
            // remains live until `queue().finish()` completes below.
            unsafe {
                kernel.enq()?;
            }
            let mut result = vec![0; count];
            output.read(&mut result).enq()?;
            self.q.queue().finish()?;
            Ok(result)
        }

        #[cfg_attr(not(test), allow(dead_code))]
        pub fn screen_a000215(&self, start: u64, count: usize) -> Result<Vec<u32>> {
            if count == 0 {
                return Ok(Vec::new());
            }
            let output = Buffer::<u32>::builder()
                .queue(self.q.queue().clone())
                .len(count)
                .build()?;
            let kernel = self
                .q
                .kernel_builder("sweep_a000215")
                .arg(start)
                .arg(&output)
                .global_work_size(count)
                .build()?;
            // SAFETY: OpenCL kernel arguments `(start, output)` match `sweep_a000215`'s
            // signature, `output` has length `count == global_work_size`, and `output`
            // remains live until `queue().finish()` completes below.
            unsafe {
                kernel.enq()?;
            }
            let mut result = vec![0; count];
            output.read(&mut result).enq()?;
            self.q.queue().finish()?;
            Ok(result)
        }
    }
}

pub use imp::*;

// Compile this parser on macOS too; only Linux calls it. Missing, malformed,
// zero/sentinel and implausible readings never count as evidence of cooling.
pub(crate) fn compute_thermal_zone(name: &str) -> bool {
    let name = name.trim().to_ascii_lowercase().replace('-', "_");
    if name == "x86_pkg_temp" {
        return true;
    }
    ["cpu", "gpu", "soc", "package", "cluster"]
        .iter()
        .any(|prefix| {
            name.strip_prefix(prefix).is_some_and(|suffix| {
                suffix.is_empty()
                    || suffix.starts_with('_')
                    || suffix.as_bytes().first().is_some_and(u8::is_ascii_digit)
            })
        })
}

pub(crate) fn compute_hwmon_driver(name: &str) -> bool {
    matches!(
        name.trim().to_ascii_lowercase().as_str(),
        "coretemp"
            | "k10temp"
            | "zenpower"
            | "amdgpu"
            | "nouveau"
            | "nvidia"
            | "i915"
            | "xe"
            | "cpu_thermal"
            | "gpu_thermal"
            | "soc_thermal"
            | "intel_soc_dts_thermal"
    )
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn linux_thermal() -> Option<u8> {
    let mut readings = Vec::new();
    let mut read = |path: std::path::PathBuf| {
        if let Some(t) = std::fs::read_to_string(path)
            .ok()
            .and_then(|s| s.trim().parse::<i64>().ok())
            .filter(|t| (1..=150_000).contains(t))
        {
            readings.push(t);
        }
    };
    if let Ok(zones) = std::fs::read_dir("/sys/class/thermal") {
        for z in zones
            .flatten()
            .filter(|z| z.file_name().to_string_lossy().starts_with("thermal_zone"))
        {
            if std::fs::read_to_string(z.path().join("type"))
                .ok()
                .is_some_and(|name| compute_thermal_zone(&name))
            {
                read(z.path().join("temp"));
            }
        }
    }
    // GPU/CPU sensors are often exposed only by hwmon (e.g. amdgpu/coretemp).
    if let Ok(devices) = std::fs::read_dir("/sys/class/hwmon") {
        for device in devices.flatten() {
            // Labels like "Sensor 2" do not establish CPU/GPU relevance.
            // Filter by driver identity so NVMe, battery and board sensors
            // cannot hold a cool compute device in thermal hysteresis.
            if !std::fs::read_to_string(device.path().join("name"))
                .ok()
                .is_some_and(|name| compute_hwmon_driver(&name))
            {
                continue;
            }
            if let Ok(files) = std::fs::read_dir(device.path()) {
                for file in files.flatten() {
                    let name = file.file_name();
                    let name = name.to_string_lossy();
                    if name
                        .strip_prefix("temp")
                        .and_then(|s| s.strip_suffix("_input"))
                        .is_some_and(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()))
                    {
                        read(file.path());
                    }
                }
            }
        }
    }
    readings.into_iter().max().map(|t| {
        if t >= 80_000 {
            2
        } else if t >= 70_000 {
            1
        } else {
            0
        }
    })
}

#[cfg(target_os = "linux")]
pub fn thermal() -> Option<u8> {
    linux_thermal()
}
