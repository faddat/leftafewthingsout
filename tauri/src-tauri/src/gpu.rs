//! 0-token GPU counterexample hunter via wgpu compute (Metal 2.3+ / Vulkan / DX12 with
//! [`wgpu::Features::SHADER_INT64`]; adapters without 64-bit shader integers, e.g. GLES, are
//! reported as "no GPU engine" and the CPU hunter carries on).
//!
//! One WGSL module ([`HUNTER_WGSL`]) with two kernels replaces the separate Metal
//! (`native/ios/HunterShaders.metal`) and Android GLES (`native/android/*.kt`) shaders.
//! Every GPU candidate is re-verified on the CPU with exact arithmetic before it is
//! reported — same contract as `mobile/src/engines/gpuBridge.ts`, but without the u64
//! `k*k` overflow: `a000215` is only dispatched below [`GPU_A000215_MAX_N`].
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

    /// Retry only overflowing output rings, retaining normal large dispatches.
    /// The pending stack is logarithmic; no batch-sized readback is retained.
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
            let found = u32::from_le_bytes(raw[..4].try_into().unwrap());
            if found > count { return Err("GPU returned more candidates than work items".into()); }
            if found as usize > HIT_CAPACITY {
                let left = count / 2;
                pending.push((base + task.stride() * left as u64, count - left));
                next = Some((base, left));
                continue;
            }
            let mut candidates = [0; HIT_CAPACITY];
            for (i, n) in candidates[..found as usize].iter_mut().enumerate() {
                *n = u64::from_le_bytes(raw[8 + i * 8..16 + i * 8].try_into().unwrap());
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
        /// and confirm every returned candidate with the exact CPU predicates.
        pub fn dispatch(&self, task: Task, start_n: u64, count: u32) -> Result<GpuBatch, String> {
            let t0 = Instant::now();
            let mut hits = Vec::new();
            visit_candidates(task, start_n, count,
                |base, size| self.dispatch_raw(task, base, size),
                |n| {
                let hit = match task {
                    Task::A000215 => {
                        if hunter::check_a000215(n as u128) {
                            Some(hunter::Hit {
                                problem_id: "oeis-a000215".into(),
                                liquid_points: hunter::A000215_POINTS,
                                witness: format!("n={n}"),
                                engine: format!("gpu-{}", self.backend),
                                timestamp_ms: hunter::now_ms(),
                                fully_verified: true,
                            })
                        } else {
                            None
                        }
                    }
                    Task::A085053 => match hunter::check_a085053(n) {
                        hunter::A085053Verdict::Candidate { verified_k } => Some(hunter::Hit {
                            problem_id: "oeis-a085053".into(),
                            liquid_points: hunter::A085053_POINTS,
                            witness: format!("n={n} (no prime n*k+1 for k<={verified_k})"),
                            engine: format!("gpu-{}", self.backend),
                            timestamp_ms: hunter::now_ms(),
                            fully_verified: verified_k >= n,
                        }),
                        hunter::A085053Verdict::Witness(_) => None,
                    },
                };
                if let Some(h) = hit {
                    hits.push(h);
                }
                },
            )?;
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
                for count in [1, 64, 65, 127, 129, 259] {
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
        fn a000215_dispatch_refuses_the_u64_k_squared_overflow_range() {
            // The kernel computes k*k in u64, so n >= 2^32 must stay on the CPU engine.
            let g = match GpuHunter::new() {
                Ok(g) => g,
                Err(reason) => {
                    eprintln!("gpu test skipped: {reason}");
                    return;
                }
            };
            let err = g.dispatch(Task::A000215, hunter::GPU_A000215_MAX_N - 1, 64).unwrap_err();
            assert!(err.contains("a000215 needs n < 2^32"), "{err}");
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
