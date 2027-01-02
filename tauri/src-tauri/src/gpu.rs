//! 0-token GPU counterexample hunter via wgpu compute (Metal 2.3+ / Vulkan / DX12 with
//! [`wgpu::Features::SHADER_INT64`]; adapters without 64-bit shader integers, e.g. GLES, are
//! reported as "no GPU engine" and the CPU hunter carries on).
//!
//! One WGSL module ([`HUNTER_WGSL`]) with two kernels replaces the separate Metal
//! (`native/ios/HunterShaders.metal`) and Android GLES (`native/android/*.kt`) shaders.
//! Every GPU candidate is re-verified on the CPU with exact arithmetic before it is
//! reported — same contract as `mobile/src/engines/gpuBridge.ts`, but without the u64
//! `k*k` overflow: `a000215` only dispatches to the GPU below [`hunter::GPU_A000215_MAX_N`]
//! (`n < 2^32`) and automatically routes `n >= 2^32` to the exact `u128` CPU path.
//!
//! wgpu is initialised in exactly one place — the startup probe thread
//! (`commands::spawn_gpu_probe`), which caches the outcome in `AppState::gpu`; every other
//! call site only reads that cache. Without the `gpu` feature the types below still exist as
//! data / placeholders, so the rest of the crate compiles unchanged.

#[cfg(feature = "gpu")]
use crate::hunter;
#[cfg(feature = "gpu")]
use std::time::Instant;

/// Result of one GPU dispatch: plain data, so every call site also compiles without the
/// `gpu` feature.
#[derive(Clone, Debug, serde::Serialize)]
pub struct GpuBatch {
    pub task: String,
    pub tested: u64,
    pub elapsed_ms: u64,
    /// CPU-confirmed witnesses, same `n=<value>` shape as the CPU engine.
    pub hits: Vec<crate::hunter::Hit>,
    pub backend: String,
    pub device_name: String,
}

/// Answer of the `gpu_probe` command.
#[derive(Clone, Debug, serde::Serialize)]
pub struct GpuProbe {
    pub available: bool,
    pub backend: Option<String>,
    pub device_name: Option<String>,
    pub driver: Option<String>,
    pub reason: Option<String>,
}

#[cfg(feature = "gpu")]
mod imp {
    use super::*;
    use std::sync::Mutex;

    pub const HUNTER_WGSL: &str = include_str!("hunter.wgsl");
    const MAX_ITEMS: u32 = 1_048_576;
    const WG: u32 = 64;
    const HIT_CAPACITY: usize = 64;
    const HIT_BYTES: usize = 8 + HIT_CAPACITY * 8;
    /// Maximum odd `n` safely routed to `hunter::check_a000215` (`k^2 + 1 < 2^126 < 2^127`,
    /// keeping `2 * m < 2^128` in `hunter::mul_mod_ref`).
    const A000215_CPU_MAX_N: u64 = (1u64 << 63) - 1;

    /// Fixed-size scratch storage, shared only while a dispatch is in flight.
    /// Retains 1,064 buffer bytes regardless of requested batch size.
    struct DispatchResources {
        params: wgpu::Buffer,
        hits: wgpu::Buffer,
        staging: wgpu::Buffer,
        bindings_a085053: wgpu::BindGroup,
        bindings_a000215: wgpu::BindGroup,
    }

    impl DispatchResources {
        fn new(device: &wgpu::Device, a085053: &wgpu::ComputePipeline, a000215: &wgpu::ComputePipeline) -> Self {
            let params = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("lafto-params"), size: 24,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let hits = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("lafto-hits"), size: HIT_BYTES as u64,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let staging = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("lafto-hits-staging"), size: HIT_BYTES as u64,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            let bind = |pipeline: &wgpu::ComputePipeline| device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("lafto-bindings"),
                layout: &pipeline.get_bind_group_layout(0),
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: params.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: hits.as_entire_binding() },
                ],
            });
            let bindings_a085053 = bind(a085053);
            let bindings_a000215 = bind(a000215);
            Self { params, hits, staging, bindings_a085053, bindings_a000215 }
        }
    }

    pub struct GpuHunter {
        device: wgpu::Device,
        queue: wgpu::Queue,
        pipe_a085053: wgpu::ComputePipeline,
        pipe_a000215: wgpu::ComputePipeline,
        backend: String,
        device_name: String,
        scratch: Mutex<DispatchResources>,
    }

    #[derive(Clone, Copy, Debug)]
    pub enum Task {
        A085053,
        A000215,
    }

    impl Task {
        fn stride(self) -> u64 {
            match self { Task::A085053 => 1, Task::A000215 => 2 }
        }

        fn entry(self) -> &'static str {
            match self {
                Task::A085053 => "hunt_a085053",
                Task::A000215 => "hunt_a000215",
            }
        }
    }

    fn dispatch_range(task: Task, start: u64, count: u32) -> Result<(u64, u64), String> {
        if count == 0 || count > MAX_ITEMS {
            return Err(format!("count must be 1..={MAX_ITEMS}"));
        }
        let start = match task { Task::A000215 => start | 1, Task::A085053 => start.max(2) };
        let limit = start.checked_add(task.stride() * count as u64)
            .ok_or("GPU dispatch range overflows u64")?;
        let last = limit - task.stride();
        match task {
            Task::A000215 if last > hunter::GPU_A000215_MAX_N => {
                return Err(format!("a000215 needs n < 2^32 on the GPU (u64 k*k); use the CPU engine above {}", hunter::GPU_A000215_MAX_N));
            }
            // The shader evaluates k<=512 and performs one final unused increment
            // (up to k=514 for odd n). Bound even that increment, not just n*512.
            Task::A085053 if last > (u64::MAX - 1) / 514 => {
                return Err("a085053 GPU range would overflow n*k+1; use the CPU engine".into());
            }
            _ => {}
        }
        Ok((start, limit))
    }

    /// Split an `oeis-a000215` batch `(start_n, count)` at [`hunter::GPU_A000215_MAX_N`]
    /// (`2^32 - 1`).
    ///
    /// The WGSL `hunt_a000215` kernel computes `k * k` in `u64` (exact iff `n < 2^32`, where
    /// `k = n - 1 <= 2^32 - 2` and `k^2 + 1 < 2^64`). Any odd `n >= 2^32` is routed to the
    /// exact `u128` CPU path (`hunter::check_a000215`), which checks the coprime factorized
    /// moduli `m^2 - 1` and `m^2 + 1` (for even `m = n - 1`) without overflow.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct A000215Plan {
        gpu: Option<(u64, u32)>,
        cpu: Option<(u64, u32)>,
    }

    fn plan_a000215_dispatch(start_n: u64, count: u32) -> Result<A000215Plan, String> {
        if count == 0 || count > MAX_ITEMS {
            return Err(format!("count must be 1..={MAX_ITEMS}"));
        }
        let start = start_n | 1;
        // Every tested odd value is start + 2*i for i in 0..count; verify last fits
        // within the exact u128 CPU predicate bound (k^2 + 1 < 2^127).
        let span = 2u64 * (count as u64 - 1);
        let last = start.checked_add(span).ok_or("GPU dispatch range overflows u64")?;
        if last > A000215_CPU_MAX_N {
            return Err(format!(
                "a000215 dispatch range exceeds exact u128 CPU bound ({A000215_CPU_MAX_N})"
            ));
        }

        if start > hunter::GPU_A000215_MAX_N {
            return Ok(A000215Plan { gpu: None, cpu: Some((start, count)) });
        }
        let max_gpu = (hunter::GPU_A000215_MAX_N - start) / 2 + 1;
        let gpu_count = max_gpu.min(count as u64) as u32;
        let cpu_count = count - gpu_count;
        let cpu = if cpu_count > 0 {
            let cpu_start = start + 2 * gpu_count as u64;
            Some((cpu_start, cpu_count))
        } else {
            None
        };
        Ok(A000215Plan { gpu: Some((start, gpu_count)), cpu })
    }

    /// Exact `u128` CPU path for `oeis-a000215` candidates with `n >= 2^32`.
    ///
    /// Evaluates non-Fermat odd `n > 5` for `((n-1)^4 - 1) | (2^(n-1) - 1)` via the coprime
    /// factorized moduli `(m^2 + 1)` and `(m^2 - 1)` (`m = n - 1`) in exact `u128` arithmetic.
    fn dispatch_a000215_cpu(start: u64, count: u32, hits: &mut Vec<hunter::Hit>) {
        let mut n = start as u128;
        for _ in 0..count {
            if hunter::check_a000215(n) {
                hits.push(hunter::Hit {
                    problem_id: "oeis-a000215".into(),
                    liquid_points: hunter::A000215_POINTS,
                    witness: format!("n={n}"),
                    engine: "cpu-u128".into(),
                    timestamp_ms: hunter::now_ms(),
                    fully_verified: true,
                });
            }
            n += 2;
        }
    }

    /// Retry only overflowing output rings (`Hits.count > 64`), retaining normal large dispatches.
    /// The pending stack is logarithmic; no batch-sized readback is retained, and hits are never
    /// silently dropped when the 64-entry atomic ring saturates.
    fn visit_candidates(
        task: Task, start: u64, count: u32,
        mut run: impl FnMut(u64, u32) -> Result<[u8; HIT_BYTES], String>,
        mut visit: impl FnMut(u64),
    ) -> Result<(), String> {
        let (start, _) = dispatch_range(task, start, count)?;
        // Normal dispatches never allocate a retry stack; allocate only if an
        // actual ring overflow requires a second segment.
        let mut pending = Vec::new();
        let mut next = Some((start, count));
        while let Some((base, count)) = next.take() {
            let raw = run(base, count)?;
            let found = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
            if found > count { return Err("GPU returned more candidates than work items".into()); }
            if found as usize > HIT_CAPACITY {
                log::debug!(
                    "GPU hit ring overflow ({found} > {HIT_CAPACITY}) at base={base} count={count}; subdividing"
                );
                let left = count / 2;
                pending.push((base + task.stride() * left as u64, count - left));
                next = Some((base, left));
                continue;
            }
            let mut candidates = [0; HIT_CAPACITY];
            for (i, n) in candidates[..found as usize].iter_mut().enumerate() {
                let slot: [u8; 8] = raw[8 + i * 8..16 + i * 8]
                    .try_into()
                    .map_err(|_| "GPU hit buffer truncated".to_string())?;
                *n = u64::from_le_bytes(slot);
                let offset = n.checked_sub(base).ok_or("GPU candidate is outside the submitted range")?;
                if offset % task.stride() != 0 || offset / task.stride() >= count as u64 {
                    return Err("GPU candidate is outside the submitted range".into());
                }
            }
            let candidates = &mut candidates[..found as usize];
            candidates.sort_unstable();
            if candidates.windows(2).any(|w| w[0] == w[1]) {
                return Err("GPU returned duplicate candidates".into());
            }
            for &n in candidates.iter() { visit(n); }
            next = pending.pop();
        }
        Ok(())
    }

    impl GpuHunter {
        pub fn new() -> Result<Self, String> {
            let (device, queue, backend, device_name) = pollster::block_on(init())?;
            pollster::block_on(Self::build(device, queue, backend, device_name))
        }

        /// Compile the module and both pipelines inside validation error scopes, so a rejected
        /// shader is an `Err` carrying Naga's own message — never a panic, which the release
        /// profile (`panic = "abort"`) would turn into a dead app.
        async fn build(device: wgpu::Device, queue: wgpu::Queue, backend: String, device_name: String) -> Result<Self, String> {
            let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
            let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("lafto-hunter"),
                source: wgpu::ShaderSource::Wgsl(HUNTER_WGSL.into()),
            });
            if scope.pop().await.is_some() {
                // A failed module is kept as "invalid" with the validator's messages attached.
                let info = module.get_compilation_info().await;
                let detail: Vec<String> = info
                    .messages
                    .iter()
                    .filter(|m| m.message_type == wgpu::CompilationMessageType::Error)
                    .map(|m| m.message.clone())
                    .collect();
                let detail = if detail.is_empty() { "shader validation failed".to_owned() } else { detail.join("; ") };
                return Err(format!("hunter.wgsl rejected by the GPU compiler: {detail}"));
            }
            let pipe_a085053 = pipeline(&device, &module, Task::A085053.entry()).await?;
            let pipe_a000215 = pipeline(&device, &module, Task::A000215.entry()).await?;
            let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
            let scratch = Mutex::new(DispatchResources::new(&device, &pipe_a085053, &pipe_a000215));
            if let Some(error) = scope.pop().await {
                return Err(format!("GPU dispatch resources rejected: {error}"));
            }
            Ok(Self { device, queue, pipe_a085053, pipe_a000215, backend, device_name, scratch })
        }

        pub fn backend(&self) -> &str {
            &self.backend
        }

        pub fn device_name(&self) -> &str {
            &self.device_name
        }

        /// One physical dispatch using fixed-size shared scratch buffers.
        fn dispatch_raw(&self, task: Task, start_n: u64, count: u32) -> Result<[u8; HIT_BYTES], String> {
            // The caller validated the complete range before splitting it.
            let limit_n = start_n + task.stride() * count as u64;
            // WGSL `Params { base_n: u64, limit_n: u64, count: u32, pad: u32 }` — 24 bytes, std140-ish packing.
            let mut param_bytes = [0u8; 24];
            param_bytes[0..8].copy_from_slice(&start_n.to_le_bytes());
            param_bytes[8..16].copy_from_slice(&limit_n.to_le_bytes());
            param_bytes[16..20].copy_from_slice(&count.to_le_bytes());
            // Keep writes, submission and readback together; concurrent callers may
            // share this hunter, but must never overwrite another dispatch's params.
            {
                let scratch = self.scratch.lock().map_err(|_| "GPU dispatch resources poisoned")?;
                self.queue.write_buffer(&scratch.params, 0, &param_bytes);
                let (pipeline, bindings) = match task {
                    Task::A085053 => (&self.pipe_a085053, &scratch.bindings_a085053),
                    Task::A000215 => (&self.pipe_a000215, &scratch.bindings_a000215),
                };
                let mut enc = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("lafto-enc") });
                // Clear on the GPU before every dispatch, including alternating tasks.
                enc.clear_buffer(&scratch.hits, 0, None);
                {
                    let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("lafto-hunt"), timestamp_writes: None });
                    pass.set_pipeline(pipeline);
                    pass.set_bind_group(0, bindings, &[]);
                    pass.dispatch_workgroups(count.div_ceil(WG), 1, 1);
                }
                enc.copy_buffer_to_buffer(&scratch.hits, 0, &scratch.staging, 0, HIT_BYTES as u64);
                self.queue.submit(Some(enc.finish()));
                let (tx, rx) = std::sync::mpsc::channel();
                scratch.staging.slice(..).map_async(wgpu::MapMode::Read, move |r| {
                    let _ = tx.send(r);
                });
                let result = (|| -> Result<[u8; HIT_BYTES], String> {
                    self.device.poll(wgpu::PollType::wait_indefinitely())
                        .map_err(|e| format!("wgpu poll failed: {e}"))?;
                    rx.recv().map_err(|_| "wgpu map callback dropped")?
                        .map_err(|e| format!("wgpu map failed: {e}"))?;
                    let mapped = scratch.staging.slice(..).get_mapped_range()
                        .map_err(|e| format!("wgpu read staging buffer: {e}"))?;
                    let mut raw = [0; HIT_BYTES];
                    raw.copy_from_slice(&mapped);
                    Ok(raw)
                })();
                // Unmap on errors as well, so a retry never inherits a pending map.
                scratch.staging.unmap();
                result
            } // Release the scratch lock before any CPU confirmation.

        }

        /// Run a bounded batch, retrying overflowing candidate rings without loss,
        /// routing `oeis-a000215` ranges with `n >= 2^32` to the exact `u128` CPU path,
        /// and confirming every GPU candidate with the exact CPU predicates.
        pub fn dispatch(&self, task: Task, start_n: u64, count: u32) -> Result<GpuBatch, String> {
            let t0 = Instant::now();
            let mut hits = Vec::new();
            match task {
                Task::A000215 => {
                    let plan = plan_a000215_dispatch(start_n, count)?;
                    if let Some((gpu_start, gpu_count)) = plan.gpu {
                        visit_candidates(
                            Task::A000215,
                            gpu_start,
                            gpu_count,
                            |base, size| self.dispatch_raw(Task::A000215, base, size),
                            |n| {
                                if hunter::check_a000215(n as u128) {
                                    hits.push(hunter::Hit {
                                        problem_id: "oeis-a000215".into(),
                                        liquid_points: hunter::A000215_POINTS,
                                        witness: format!("n={n}"),
                                        engine: format!("gpu-{}", self.backend),
                                        timestamp_ms: hunter::now_ms(),
                                        fully_verified: true,
                                    });
                                }
                            },
                        )?;
                    }
                    if let Some((cpu_start, cpu_count)) = plan.cpu {
                        dispatch_a000215_cpu(cpu_start, cpu_count, &mut hits);
                    }
                }
                Task::A085053 => {
                    visit_candidates(
                        Task::A085053,
                        start_n,
                        count,
                        |base, size| self.dispatch_raw(Task::A085053, base, size),
                        |n| {
                            if let hunter::A085053Verdict::Candidate { verified_k } = hunter::check_a085053(n) {
                                hits.push(hunter::Hit {
                                    problem_id: "oeis-a085053".into(),
                                    liquid_points: hunter::A085053_POINTS,
                                    witness: format!("n={n} (no prime n*k+1 for k<={verified_k})"),
                                    engine: format!("gpu-{}", self.backend),
                                    timestamp_ms: hunter::now_ms(),
                                    fully_verified: verified_k >= n,
                                });
                            }
                        },
                    )?;
                }
            }
            Ok(GpuBatch {
                task: match task { Task::A085053 => "oeis-a085053".into(), Task::A000215 => "oeis-a000215".into() },
                tested: count as u64,
                elapsed_ms: t0.elapsed().as_millis() as u64,
                hits,
                backend: self.backend.clone(),
                device_name: self.device_name.clone(),
            })
        }
    }

    async fn pipeline(device: &wgpu::Device, module: &wgpu::ShaderModule, entry: &str) -> Result<wgpu::ComputePipeline, String> {
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let pipe = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some(&format!("lafto-{entry}")),
            layout: None,
            module,
            entry_point: Some(entry),
            compilation_options: Default::default(),
            cache: None,
        });
        match scope.pop().await {
            Some(e) => Err(format!("compute pipeline {entry}: {e}")),
            None => Ok(pipe),
        }
    }

    async fn adapter() -> Result<wgpu::Adapter, String> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                force_fallback_adapter: false,
                compatible_surface: None,
                apply_limit_buckets: false,
            })
            .await
            .map_err(|e| format!("no suitable GPU adapter: {e}"))
    }

    /// Device with default limits. A failure here just means "no GPU engine".
    async fn device(adapter: &wgpu::Adapter, features: wgpu::Features) -> Result<(wgpu::Device, wgpu::Queue), String> {
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("lafto-hunter"),
                required_features: features,
                required_limits: wgpu::Limits::downlevel_defaults(),
                memory_hints: wgpu::MemoryHints::MemoryUsage,
                ..Default::default()
            })
            .await
            .map_err(|e| format!("GPU device request failed: {e}"))?;
        // wgpu's default handler for an uncaptured error is a panic. The release profile aborts
        // on panic, so every later GPU error goes to the log and the CPU engine carries on.
        device.on_uncaptured_error(std::sync::Arc::new(|e| log::error!("wgpu: {e}")));
        Ok((device, queue))
    }

    /// The kernels do exact 64-bit modular arithmetic, and WGSL only allows `u64` when the
    /// device is created with [`wgpu::Features::SHADER_INT64`] (Vulkan, DX12/DXC, MSL 2.3+).
    /// An adapter without it gets no GPU engine; the CPU hunter still runs.
    async fn init() -> Result<(wgpu::Device, wgpu::Queue, String, String), String> {
        let adapter = adapter().await?;
        let info = adapter.get_info();
        if !adapter.features().contains(wgpu::Features::SHADER_INT64) {
            return Err(format!("{} ({:?}) has no 64-bit integer shaders; CPU engine only", info.name, info.backend));
        }
        let (device, queue) = device(&adapter, wgpu::Features::SHADER_INT64).await?;
        Ok((device, queue, format!("{:?}", info.backend), info.name))
    }

    /// Test-only: the same adapter on a device that lacks `SHADER_INT64`.
    #[cfg(test)]
    async fn init_without_int64() -> Result<(wgpu::Device, wgpu::Queue, String, String), String> {
        let adapter = adapter().await?;
        let info = adapter.get_info();
        let (device, queue) = device(&adapter, wgpu::Features::empty()).await?;
        Ok((device, queue, format!("{:?}", info.backend), info.name))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        // ───────── bit-exact Rust mirror of hunter.wgsl arithmetic ─────────

        fn wgsl_mul_wide64(a: u64, b: u64) -> (u64, u64) {
            let a_lo = a & 0xffff_ffff;
            let a_hi = a >> 32;
            let b_lo = b & 0xffff_ffff;
            let b_hi = b >> 32;

            let p0 = a_lo.wrapping_mul(b_lo);
            let p1a = a_hi.wrapping_mul(b_lo);
            let p1b = a_lo.wrapping_mul(b_hi);
            let p2 = a_hi.wrapping_mul(b_hi);

            let mid = p1a.wrapping_add(p1b);
            let mid_carry = if mid < p1a { 1u64 << 32 } else { 0 };

            let lo = p0.wrapping_add(mid << 32);
            let lo_carry = if lo < p0 { 1u64 } else { 0 };

            let hi = p2
                .wrapping_add(mid >> 32)
                .wrapping_add(mid_carry)
                .wrapping_add(lo_carry);
            (hi, lo)
        }

        fn wgsl_rem96_step(un_hi: u64, un_mid: u64, vn: u64, vn1: u64, vn0: u64) -> u64 {
            let q = (un_hi / vn1).min(0xffff_ffff);
            let r_hat = un_hi.wrapping_sub(q.wrapping_mul(vn1));
            let d_hi = r_hat >> 32;
            let d_lo = (r_hat << 32) | un_mid;
            let sub = q.wrapping_mul(vn0);
            let borrow = if d_lo < sub { 1u64 } else { 0 };
            let mut rem = d_lo.wrapping_sub(sub);
            if d_hi < borrow {
                let r1 = rem.wrapping_add(vn);
                rem = if r1 < rem { r1 } else { r1.wrapping_add(vn) };
            }
            rem
        }

        fn wgsl_mul_mod64(a0: u64, b0: u64, m: u64) -> u64 {
            let a = a0 % m;
            let b = b0 % m;
            if (a | b) < (1u64 << 32) {
                return a.wrapping_mul(b) % m;
            }
            let (prod_hi, prod_lo) = wgsl_mul_wide64(a, b);
            if prod_hi == 0 {
                return prod_lo % m;
            }
            let s = ((m >> 32) as u32).leading_zeros();
            let (vn, un_hi, un_lo) = if s != 0 {
                (m << s, (prod_hi << s) | (prod_lo >> (64 - s)), prod_lo << s)
            } else {
                (m, prod_hi, prod_lo)
            };
            let vn1 = vn >> 32;
            let vn0 = vn & 0xffff_ffff;
            let r1 = wgsl_rem96_step(un_hi, un_lo >> 32, vn, vn1, vn0);
            let r2 = wgsl_rem96_step(r1, un_lo & 0xffff_ffff, vn, vn1, vn0);
            r2 >> s
        }

        fn wgsl_mont_inv64(m: u64) -> u64 {
            let mut x = m;
            for _ in 0..5 {
                x = x.wrapping_mul(2u64.wrapping_sub(m.wrapping_mul(x)));
            }
            0u64.wrapping_sub(x)
        }

        fn wgsl_mont_mul64(a: u64, b: u64, m: u64, m_inv: u64) -> u64 {
            let (t_hi, t_lo) = wgsl_mul_wide64(a, b);
            let q = t_lo.wrapping_mul(m_inv);
            let (qm_hi, _) = wgsl_mul_wide64(q, m);
            let carry = if t_lo != 0 { 1u64 } else { 0 };
            let u = qm_hi.wrapping_add(carry);
            let s = t_hi.wrapping_add(u);
            let overflow = s < t_hi;
            if overflow || s >= m { s.wrapping_sub(m) } else { s }
        }

        fn wgsl_pow_mont64(base_m: u64, mut e: u64, m: u64, m_inv: u64, r1: u64) -> u64 {
            let mut r = r1;
            let mut a = base_m;
            while e > 0 {
                if (e & 1) != 0 {
                    r = wgsl_mont_mul64(r, a, m, m_inv);
                }
                a = wgsl_mont_mul64(a, a, m, m_inv);
                e >>= 1;
            }
            r
        }

        fn wgsl_pow_mod64(a0: u64, mut e: u64, m: u64) -> u64 {
            if m == 1 {
                return 0;
            }
            let mut a = a0 % m;
            if m <= (1u64 << 32) {
                let mut r = 1u64;
                while e > 0 {
                    if (e & 1) != 0 {
                        r = r.wrapping_mul(a) % m;
                    }
                    a = a.wrapping_mul(a) % m;
                    e >>= 1;
                }
                return r;
            }
            if (m & 1) != 0 {
                let m_inv = wgsl_mont_inv64(m);
                let r1 = 0u64.wrapping_sub(m) % m;
                let r2 = wgsl_mul_mod64(r1, r1, m);
                let base_m = wgsl_mont_mul64(a, r2, m, m_inv);
                let res_m = wgsl_pow_mont64(base_m, e, m, m_inv, r1);
                return wgsl_mont_mul64(res_m, 1, m, m_inv);
            }
            let mut r = 1u64;
            while e > 0 {
                if (e & 1) != 0 {
                    r = wgsl_mul_mod64(r, a, m);
                }
                a = wgsl_mul_mod64(a, a, m);
                e >>= 1;
            }
            r
        }

        fn wgsl_is_prime_mr(n: u64) -> bool {
            const SMALL: [u64; 25] = [
                2, 3, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37, 41, 43, 47, 53, 59, 61, 67, 71, 73, 79,
                83, 89, 97,
            ];
            if n < 2 {
                return false;
            }
            for &p in &SMALL {
                if n % p == 0 {
                    return n == p;
                }
            }
            let nm1 = n - 1;
            let mut d = nm1;
            let mut s = 0u32;
            while (d & 1) == 0 {
                d >>= 1;
                s += 1;
            }
            const BASES: [u64; 7] = [2, 325, 9375, 28178, 450775, 9780504, 1795265022];
            if n <= (1u64 << 32) {
                for &b in &BASES {
                    let a = b % n;
                    if a == 0 {
                        continue;
                    }
                    let mut x = wgsl_pow_mod64(a, d, n);
                    if x == 1 || x == nm1 {
                        continue;
                    }
                    let mut comp = true;
                    for _ in 1..s {
                        x = x.wrapping_mul(x) % n;
                        if x == nm1 {
                            comp = false;
                            break;
                        }
                    }
                    if comp {
                        return false;
                    }
                }
                return true;
            }
            let m_inv = wgsl_mont_inv64(n);
            let r1 = 0u64.wrapping_sub(n) % n;
            let nm1_m = n - r1;
            let r2 = wgsl_mul_mod64(r1, r1, n);
            for &b in &BASES {
                let base_m = wgsl_mont_mul64(b, r2, n, m_inv);
                let mut x = wgsl_pow_mont64(base_m, d, n, m_inv, r1);
                if x == r1 || x == nm1_m {
                    continue;
                }
                let mut comp = true;
                for _ in 1..s {
                    x = wgsl_mont_mul64(x, x, n, m_inv);
                    if x == nm1_m {
                        comp = false;
                        break;
                    }
                }
                if comp {
                    return false;
                }
            }
            true
        }

        #[test]
        fn wgsl_module_parses_and_validates_with_shader_int64() {
            let module = wgpu::naga::front::wgsl::parse_str(HUNTER_WGSL)
                .expect("hunter.wgsl must parse as valid WGSL");
            let entry_names: Vec<&str> = module.entry_points.iter().map(|e| e.name.as_str()).collect();
            assert!(entry_names.contains(&Task::A085053.entry()));
            assert!(entry_names.contains(&Task::A000215.entry()));

            let mut valid_with_i64 = wgpu::naga::valid::Validator::new(
                wgpu::naga::valid::ValidationFlags::all(),
                wgpu::naga::valid::Capabilities::SHADER_INT64,
            );
            valid_with_i64
                .validate(&module)
                .expect("hunter.wgsl must pass full Naga validation with SHADER_INT64");

            let mut valid_without_i64 = wgpu::naga::valid::Validator::new(
                wgpu::naga::valid::ValidationFlags::all(),
                wgpu::naga::valid::Capabilities::empty(),
            );
            assert!(
                valid_without_i64.validate(&module).is_err(),
                "hunter.wgsl must require SHADER_INT64 capability"
            );
        }

        #[test]
        fn wgsl_mul_mod64_and_montgomery_match_u128_across_edge_cases() {
            let edges: &[u64] = &[
                0,
                1,
                2,
                3,
                5,
                0xffff_ffff,
                1u64 << 32,
                (1u64 << 32) + 1,
                (1u64 << 32) + 2,
                (1u64 << 33) - 1,
                (1u64 << 63) - 1,
                1u64 << 63,
                (1u64 << 63) + 1,
                (1u64 << 63) + 0xffff_ffff, // Knuth worst-case vn1 = 2^31, vn0 = 2^32 - 1
                (1u64 << 63) + 0xffff_fffe,
                u64::MAX - 59,
                u64::MAX - 58, // largest 64-bit prime
                u64::MAX - 2,
                u64::MAX - 1,
                u64::MAX,
            ];
            for &m in edges {
                if m == 0 {
                    continue;
                }
                for &a in edges {
                    for &b in edges {
                        let expected = ((a as u128 * b as u128) % m as u128) as u64;
                        assert_eq!(
                            wgsl_mul_mod64(a, b, m),
                            expected,
                            "mul_mod64({a}, {b}, {m})"
                        );
                    }
                }
                // Verify Montgomery round-trip for every odd modulus edge case.
                if (m & 1) == 1 && m > 1 {
                    let m_inv = wgsl_mont_inv64(m);
                    assert_eq!(m.wrapping_mul(m_inv), u64::MAX, "mont_inv64({m})");
                    let r1 = 0u64.wrapping_sub(m) % m;
                    let r2 = wgsl_mul_mod64(r1, r1, m);
                    for &a in edges {
                        let am = wgsl_mont_mul64(a % m, r2, m, m_inv);
                        for &b in edges {
                            let bm = wgsl_mont_mul64(b % m, r2, m, m_inv);
                            let pm = wgsl_mont_mul64(am, bm, m, m_inv);
                            let got = wgsl_mont_mul64(pm, 1, m, m_inv);
                            let expected = ((a as u128 * b as u128) % m as u128) as u64;
                            assert_eq!(got, expected, "mont_mul64({a}, {b}, {m})");
                        }
                    }
                }
            }

            // Explicit Knuth q_hat == q_exact + 2 and exact multiple (r_exact == 0) stress cases.
            let knuth_moduli = [
                (1u64 << 63) + 0xffff_ffff,
                (1u64 << 63) + 0xffff_fffd,
                ((1u64 << 31) << 32) | 0xffff_ffff,
                u64::MAX,
                u64::MAX - 1,
            ];
            for &m in &knuth_moduli {
                for a in [m - 1, m - 2, m / 2, (1u64 << 63) - 1, u64::MAX] {
                    for b in [m - 1, m - 2, (1u64 << 32) + 1, u64::MAX] {
                        let expected = ((a as u128 * b as u128) % m as u128) as u64;
                        assert_eq!(wgsl_mul_mod64(a, b, m), expected);
                    }
                }
            }

            // Deterministic splitmix64 fuzz across 10,000 arbitrary u64 triples.
            let mut state = 0x9e37_79b9_7f4a_7c15u64;
            let mut next_u64 = || {
                state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
                let mut z = state;
                z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
                z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
                z ^ (z >> 31)
            };
            for i in 0..10_000 {
                let a = next_u64();
                let b = next_u64();
                let m = match i % 5 {
                    0 => next_u64().max(1),
                    1 => next_u64() | (1u64 << 63), // MSB set (s == 0)
                    2 => (next_u64() >> (i % 32)).max(1),
                    3 => (next_u64() | 1).max(3), // odd
                    _ => (next_u64() & !1).max(2), // even
                };
                let expected = ((a as u128 * b as u128) % m as u128) as u64;
                assert_eq!(wgsl_mul_mod64(a, b, m), expected, "fuzz #{i}: a={a} b={b} m={m}");
            }

            // pow_mod64 parity with exact u128 reference across odd, even, and near-u64::MAX moduli.
            for &m in &[
                1u64,
                2,
                35,
                37,
                (1u64 << 32) - 1,
                1u64 << 32,
                (1u64 << 32) + 1,
                (1u64 << 32) + 2,
                (1u64 << 63) + 1,
                u64::MAX - 58,
                u64::MAX - 1,
                u64::MAX,
            ] {
                for &base in &[0u64, 1, 2, 325, u64::MAX - 3] {
                    for &exp in &[0u64, 1, 2, 6, 37, (1u64 << 32) - 2, u64::MAX - 1] {
                        let expected = hunter::pow_mod_ref(base as u128, exp, m as u128) as u64;
                        assert_eq!(
                            wgsl_pow_mod64(base, exp, m),
                            expected,
                            "pow_mod64({base}, {exp}, {m})"
                        );
                    }
                }
            }

            // Miller-Rabin parity with hunter::is_prime_u64 across primes, composites,
            // Carmichael numbers, and 64-bit boundary primes.
            let mr_cases: &[u64] = &[
                0,
                1,
                2,
                3,
                4,
                97,
                99,
                101,
                561,
                1105,
                1729,
                2465,
                2821,
                6601,
                4_294_967_291,       // largest prime < 2^32
                4_294_967_295,       // 2^32 - 1 (composite)
                4_294_967_297,       // Fermat F5 = 641 * 6700417
                4_294_967_311,       // smallest prime > 2^32
                341_550_071_728_321, // strong pseudoprime to first 7 prime bases
                3_825_123_056_546_413_051, // strong pseudoprime to first 9 prime bases
                (1u64 << 63) - 25,   // prime < 2^63
                (1u64 << 63) + 29,   // prime > 2^63
                u64::MAX - 58,       // largest u64 prime
                u64::MAX - 56,
                u64::MAX - 2,
                u64::MAX,
            ];
            for &n in mr_cases {
                assert_eq!(
                    wgsl_is_prime_mr(n),
                    hunter::is_prime_u64(n),
                    "is_prime_mr({n})"
                );
            }
        }

        #[test]
        fn dispatch_ranges_bound_all_shader_arithmetic() {
            assert_eq!(dispatch_range(Task::A085053, 0, 4).unwrap(), (2, 6));
            assert_eq!(dispatch_range(Task::A000215, 0, 4).unwrap(), (1, 9));
            let max = (u64::MAX - 1) / 514;
            assert!(dispatch_range(Task::A085053, max, 1).is_ok());
            assert!(dispatch_range(Task::A085053, max, 2).is_err());
            assert!(dispatch_range(Task::A085053, u64::MAX, 1).is_err());
            assert!(dispatch_range(Task::A000215, hunter::GPU_A000215_MAX_N, 1).is_ok());
            assert!(dispatch_range(Task::A000215, hunter::GPU_A000215_MAX_N, 2).is_err());
            for task in [Task::A085053, Task::A000215] {
                assert!(dispatch_range(task, 2, 0).is_err());
                assert!(dispatch_range(task, 2, MAX_ITEMS + 1).is_err());
            }
        }

        #[test]
        fn overflowing_rings_are_split_without_lost_or_duplicate_candidates() {
            for task in [Task::A085053, Task::A000215] {
                for count in [1, 64, 65, 127, 129, 259, 513] {
                    let mut got = Vec::new();
                    let mut dispatches = 0;
                    visit_candidates(task, 7, count, |base, size| {
                        dispatches += 1;
                        let mut raw = [0; HIT_BYTES];
                        raw[..4].copy_from_slice(&size.to_le_bytes());
                        // Simulate every item qualifying and reversed atomic arrival order.
                        for i in 0..(size as usize).min(HIT_CAPACITY) {
                            let n = base + task.stride() * (size as u64 - 1 - i as u64);
                            raw[8 + i * 8..16 + i * 8].copy_from_slice(&n.to_le_bytes());
                        }
                        Ok(raw)
                    }, |n| got.push(n)).unwrap();
                    let expected: Vec<_> = (0..count).map(|i| 7 + task.stride() * i as u64).collect();
                    assert_eq!(got, expected);
                    assert_eq!(dispatches == 1, count <= HIT_CAPACITY as u32);
                }
            }

            // Sparse overflow: 70 hits concentrated in the upper half of a 256-item batch.
            // Initial dispatch reports 70 > 64 -> splits into [0..128) (0 hits, stops) and
            // [128..256) (70 hits > 64 -> splits into [128..192) and [192..256), both <= 64).
            let mut got = Vec::new();
            let mut dispatches = 0;
            visit_candidates(Task::A085053, 100, 256, |base, size| {
                dispatches += 1;
                let mut raw = [0; HIT_BYTES];
                let matches: Vec<u64> = (base..base + size as u64)
                    .filter(|&n| n >= 100 + 186) // 70 hits in [286..356)
                    .collect();
                raw[..4].copy_from_slice(&(matches.len() as u32).to_le_bytes());
                for (i, &n) in matches.iter().take(HIT_CAPACITY).enumerate() {
                    raw[8 + i * 8..16 + i * 8].copy_from_slice(&n.to_le_bytes());
                }
                Ok(raw)
            }, |n| got.push(n)).unwrap();
            let expected: Vec<u64> = (286..356).collect();
            assert_eq!(got, expected);
            assert_eq!(dispatches, 5);
        }

        #[test]
        fn a000215_routes_below_and_above_2_to_32_without_overflow() {
            // Entirely below 2^32 -> GPU only.
            assert_eq!(
                plan_a000215_dispatch(7, 4096).unwrap(),
                A000215Plan { gpu: Some((7, 4096)), cpu: None }
            );
            // Exact upper GPU boundary (2^32 - 1) -> GPU only for count=1, split for count=2.
            assert_eq!(
                plan_a000215_dispatch(hunter::GPU_A000215_MAX_N, 1).unwrap(),
                A000215Plan { gpu: Some((hunter::GPU_A000215_MAX_N, 1)), cpu: None }
            );
            assert_eq!(
                plan_a000215_dispatch(hunter::GPU_A000215_MAX_N, 2).unwrap(),
                A000215Plan {
                    gpu: Some((hunter::GPU_A000215_MAX_N, 1)),
                    cpu: Some((hunter::GPU_A000215_MAX_N + 2, 1)),
                }
            );
            // Straddling 2^32 from an odd start -> exact disjoint partition.
            assert_eq!(
                plan_a000215_dispatch(hunter::GPU_A000215_MAX_N - 4, 10).unwrap(),
                A000215Plan {
                    gpu: Some((hunter::GPU_A000215_MAX_N - 4, 3)),
                    cpu: Some((hunter::GPU_A000215_MAX_N + 2, 7)),
                }
            );
            // Straddling from an even start (normalized via `| 1` to GPU_A000215_MAX_N).
            assert_eq!(
                plan_a000215_dispatch(hunter::GPU_A000215_MAX_N - 1, 64).unwrap(),
                A000215Plan {
                    gpu: Some((hunter::GPU_A000215_MAX_N, 1)),
                    cpu: Some((hunter::GPU_A000215_MAX_N + 2, 63)),
                }
            );
            // Entirely >= 2^32 -> CPU u128 only (GPU kernel never invoked).
            assert_eq!(
                plan_a000215_dispatch(1u64 << 32, 64).unwrap(),
                A000215Plan { gpu: None, cpu: Some(((1u64 << 32) + 1, 64)) }
            );
            assert_eq!(
                plan_a000215_dispatch(50_000_000_001, 1024).unwrap(),
                A000215Plan { gpu: None, cpu: Some((50_000_000_001, 1024)) }
            );
            assert_eq!(
                plan_a000215_dispatch(A000215_CPU_MAX_N - 2, 2).unwrap(),
                A000215Plan { gpu: None, cpu: Some((A000215_CPU_MAX_N - 2, 2)) }
            );
            // Overflow past exact u128 CPU bound / u64::MAX and invalid counts rejected cleanly.
            assert!(plan_a000215_dispatch(A000215_CPU_MAX_N, 2).is_err());
            assert!(plan_a000215_dispatch(u64::MAX, 2).is_err());
            assert!(plan_a000215_dispatch(7, 0).is_err());
            assert!(plan_a000215_dispatch(7, MAX_ITEMS + 1).is_err());

            // Parity check: verify factorized (m^2 - 1) and (m^2 + 1) divisibility in exact
            // u128 arithmetic matches hunter::check_a000215 and WGSL below 2^32, and runs
            // cleanly without overflow for n >= 2^32 (including n > 2^48 where d > 2^96).
            let factorized_u128 = |n: u128| -> bool {
                if n <= 5 || n & 1 == 0 {
                    return false;
                }
                let m = n - 1;
                if (m & (m - 1)) == 0 {
                    return false; // Fermat numbers 2^(2^j) + 1
                }
                let m2 = m * m;
                let d_minus = m2 - 1;
                let d_plus = m2 + 1;
                hunter::pow_mod_ref(2, m as u64, d_plus) == 1
                    && hunter::pow_mod_ref(2, m as u64, d_minus) == 1
            };

            let sample_ranges = [
                (1u64, 32u32),
                (hunter::GPU_A000215_MAX_N - 10, 12),
                ((1u64 << 32) + 1, 16),
                (50_000_000_001, 16),
                ((1u64 << 48) + 1, 8),
                (A000215_CPU_MAX_N - 6, 4),
            ];
            for (start, count) in sample_ranges {
                let start = start | 1;
                let mut cpu_hits = Vec::new();
                dispatch_a000215_cpu(start, count, &mut cpu_hits);
                let mut expected = Vec::new();
                for i in 0..count {
                    let n = start + 2 * i as u64;
                    let f = factorized_u128(n as u128);
                    assert_eq!(hunter::check_a000215(n as u128), f, "check_a000215({n})");
                    if n <= hunter::GPU_A000215_MAX_N {
                        // Also check WGSL u64 mirror parity below 2^32.
                        let wgsl_ok = if n <= 5 {
                            false
                        } else {
                            let k = n - 1;
                            if (k & (k - 1)) == 0 {
                                false
                            } else {
                                let k2 = k * k;
                                wgsl_pow_mod64(2, k, k2 + 1) == 1
                                    && wgsl_pow_mod64(2, k, k2 - 1) == 1
                            }
                        };
                        assert_eq!(wgsl_ok, f, "wgsl a000215 parity at n={n}");
                    }
                    if f {
                        expected.push(n);
                    }
                }
                let got: Vec<u64> = cpu_hits.iter().map(|h| n_of(&h.witness)).collect();
                assert_eq!(got, expected, "dispatch_a000215_cpu({start}, {count})");
            }
        }

        #[test]
        fn malformed_gpu_results_fail_instead_of_claiming_progress() {
            for (task, found, values) in [
                (Task::A085053, 3u32, [7u64, 8]), // more hits than work items
                (Task::A085053, 1, [9, 0]),       // exclusive upper bound
                (Task::A085053, 1, [6, 0]),       // below range
                (Task::A085053, 2, [7, 7]),       // duplicate
                (Task::A000215, 1, [8, 0]),       // wrong parity
            ] {
                let mut visits = 0;
                let result = visit_candidates(task, 7, 2, |_, _| {
                    let mut raw = [0; HIT_BYTES];
                    raw[..4].copy_from_slice(&found.to_le_bytes());
                    for (i, n) in values.iter().enumerate() {
                        raw[8 + i * 8..16 + i * 8].copy_from_slice(&n.to_le_bytes());
                    }
                    Ok(raw)
                }, |_| visits += 1);
                assert!(result.is_err());
                assert_eq!(visits, 0);
            }
        }

        /// Host routing only, with synthetic empty results; not a GPU speed claim.
        #[test]
        #[ignore = "manual host-side candidate routing profile"]
        fn candidate_routing_profile() {
            for sample in 0..5 {
                let started = Instant::now();
                for _ in 0..100_000 {
                    visit_candidates(Task::A085053, std::hint::black_box(7), std::hint::black_box(4096),
                        |_, _| Ok(std::hint::black_box([0; HIT_BYTES])),
                        |_| panic!("empty synthetic ring returned a candidate"),
                    ).unwrap();
                }
                eprintln!("GPU_HOST_PROFILE sample={sample} batches=100000 elapsed_ms={:.3}", started.elapsed().as_secs_f64() * 1000.);
            }
        }

        /// Small local-only dispatch timing; never touches providers or the hub.
        #[test]
        #[ignore = "manual local GPU dispatch profiling"]
        fn dispatch_overhead_profile() {
            let g = match GpuHunter::new() {
                Ok(g) => g,
                Err(reason) => {
                    eprintln!("PROFILE_UNAVAILABLE: {reason}");
                    return;
                }
            };
            for count in [256, 1024] {
                g.dispatch(Task::A085053, 2, count).expect("warmup dispatch");
                let started = Instant::now();
                for _ in 0..16 {
                    let batch = g.dispatch(Task::A085053, 2, count).expect("profile dispatch");
                    assert_eq!(batch.tested, count as u64);
                    std::hint::black_box(batch);
                }
                eprintln!("GPU_PROFILE count={count} batches=16 total_ms={:.3} backend={} device={}",
                    started.elapsed().as_secs_f64() * 1000., g.backend(), g.device_name());
            }
        }

        fn n_of(witness: &str) -> u64 {
            witness.trim_start_matches("n=").split(' ').next().unwrap().parse().unwrap()
        }

        /// Real device, real validator. The first bundled launch died here: the kernels use
        /// `u64`, which the device had not been created for, and the resulting wgpu panic
        /// aborted the process. Skipped (passing) on machines without a 64-bit-capable GPU;
        /// a rejected shader fails on every machine that has one.
        #[test]
        fn kernels_compile_and_match_the_cpu_engine() {
            let (device, queue, backend, device_name) = match pollster::block_on(init()) {
                Ok(found) => found,
                Err(reason) => {
                    eprintln!("gpu test skipped: {reason}");
                    return;
                }
            };
            let g = pollster::block_on(GpuHunter::build(device, queue, backend, device_name))
                .expect("hunter.wgsl must compile on a 64-bit-capable device");
            eprintln!("gpu test on {} ({})", g.device_name(), g.backend());

            // A device created without SHADER_INT64 must be reported, not crash the app: this is
            // the exact failure of the first bundled launch.
            if let Ok((d, q, b, name)) = pollster::block_on(init_without_int64()) {
                let err = pollster::block_on(GpuHunter::build(d, q, b, name)).err().expect("u64 kernels cannot compile without SHADER_INT64");
                assert!(err.contains("hunter.wgsl rejected"), "{err}");
                eprintln!("without SHADER_INT64: {err}");
            }

            // a085053: GPU candidates == CPU candidates under the sieve bound.
            for (start_n, count) in [(2u64, 1u32 << 18), (50_000_000_000u64, 1 << 12)] {
                let batch = g.dispatch(Task::A085053, start_n, count).expect("dispatch a085053");
                assert_eq!(batch.tested, count as u64);
                let expect: Vec<u64> = (start_n..start_n + count as u64)
                    .filter(|&n| hunter::a085053_prime_witness(n, hunter::A085053_SIEVE_K.min(n)).is_none())
                    .collect();
                assert!(expect.len() <= 64, "hit ring overflows the test range");
                let mut got: Vec<u64> = batch.hits.iter().map(|h| n_of(&h.witness)).collect();
                got.sort_unstable();
                assert_eq!(got, expect, "a085053 from {start_n}");
            }

            // a000215 (odd n from 7, two per work item).
            let count = 1u32 << 12;
            let batch = g.dispatch(Task::A000215, 7, count).expect("dispatch a000215");
            assert_eq!(batch.tested, count as u64);
            let expect: Vec<u64> = (7u128..7 + 2 * count as u128)
                .step_by(2)
                .filter(|&n| hunter::check_a000215(n))
                .map(|n| n as u64)
                .collect();
            let mut got: Vec<u64> = batch.hits.iter().map(|h| n_of(&h.witness)).collect();
            got.sort_unstable();
            assert_eq!(got, expect, "a000215 from 7");
        }

        #[test]
        fn a000215_dispatch_routes_above_2_to_32_to_cpu_path() {
            // The GPU kernel only accepts n < 2^32 (dispatch_range rejects >= 2^32), while
            // GpuHunter::dispatch cleanly splits/routes n >= 2^32 to the exact u128 CPU path.
            let g = match GpuHunter::new() {
                Ok(g) => g,
                Err(reason) => {
                    eprintln!("gpu test skipped: {reason}");
                    return;
                }
            };
            // Straddling 2^32: GPU handles <= 2^32 - 1, CPU u128 handles >= 2^32 + 1.
            let straddle = g
                .dispatch(Task::A000215, hunter::GPU_A000215_MAX_N - 4, 64)
                .expect("straddling a000215 dispatch must route cleanly");
            assert_eq!(straddle.tested, 64);

            // Entirely above 2^32: routed 100% to exact u128 CPU path without overflow.
            let high = g
                .dispatch(Task::A000215, 50_000_000_001, 64)
                .expect("high a000215 dispatch must route to CPU u128");
            assert_eq!(high.tested, 64);
            let expect_high: Vec<u64> = (50_000_000_001u128..50_000_000_001 + 128)
                .step_by(2)
                .filter(|&n| hunter::check_a000215(n))
                .map(|n| n as u64)
                .collect();
            let got_high: Vec<u64> = high.hits.iter().map(|h| n_of(&h.witness)).collect();
            assert_eq!(got_high, expect_high);
        }

        /// The app builds the hunter on its short-lived probe thread and dispatches from
        /// blocking-pool threads; wgpu has to be happy with that split and the probe thread
        /// being gone.
        #[test]
        fn hunter_built_on_one_thread_dispatches_on_another() {
            let g = match std::thread::spawn(GpuHunter::new).join().unwrap() {
                Ok(g) => g,
                Err(reason) => {
                    eprintln!("gpu test skipped: {reason}");
                    return;
                }
            };
            let count = 1u32 << 12;
            let batch = std::thread::spawn(move || g.dispatch(Task::A085053, 2, count)).join().unwrap().expect("dispatch from another thread");
            assert_eq!(batch.tested, count as u64);
            let expect: Vec<u64> = (2..2 + count as u64)
                .filter(|&n| hunter::a085053_prime_witness(n, hunter::A085053_SIEVE_K.min(n)).is_none())
                .collect();
            let mut got: Vec<u64> = batch.hits.iter().map(|h| n_of(&h.witness)).collect();
            got.sort_unstable();
            assert_eq!(got, expect);
        }
    }
}

#[cfg(feature = "gpu")]
pub use imp::{GpuHunter, Task};

/// Type-level placeholder so every call site compiles without the `gpu` feature. It has no
/// constructor, so nothing can ever be built from it; the CPU hunter does all the work.
#[cfg(not(feature = "gpu"))]
pub struct GpuHunter;

#[cfg(not(feature = "gpu"))]
impl GpuHunter {
    pub fn backend(&self) -> &str {
        "none"
    }

    pub fn device_name(&self) -> &str {
        "built without the `gpu` feature"
    }
}
