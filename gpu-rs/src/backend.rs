use crate::Result;
const ARITH: &str = include_str!("arithmetic.shader");

#[cfg(target_os = "macos")]
mod imp {
    use super::*;
    use metal::*;
    pub struct Gpu {
        device: Device,
        queue: CommandQueue,
        pipeline: ComputePipelineState,
    }
    impl Gpu {
        pub fn new() -> Result<Self> {
            let device = Device::system_default().ok_or("no Metal device")?;
            let source=format!("#include <metal_stdlib>\nusing namespace metal;\n{ARITH}\nkernel void sweep(constant ulong *p [[buffer(0)]], device uint *out [[buffer(1)]], uint gid [[thread_position_in_grid]]) {{ if(gid<p[2]) out[gid]=screen(p[0]+ulong(gid),p[1]); }}");
            let library = device.new_library_with_source(&source, &CompileOptions::new())?;
            let function = library.get_function("sweep", None)?;
            let pipeline = device.new_compute_pipeline_state_with_function(&function)?;
            eprintln!("GPU: {} (Metal)", device.name());
            let queue = device.new_command_queue();
            Ok(Self {
                device,
                queue,
                pipeline,
            })
        }
        pub fn screen(&self, start: u64, count: usize, cap: u64) -> Result<Vec<u32>> {
            objc::rc::autoreleasepool(|| {
                let params = [start, cap, count as u64];
                let input = self.device.new_buffer_with_data(
                    params.as_ptr().cast(),
                    24,
                    MTLResourceOptions::StorageModeShared,
                );
                let output = self
                    .device
                    .new_buffer((count * 4) as u64, MTLResourceOptions::StorageModeShared);
                let command = self.queue.new_command_buffer();
                let enc = command.new_compute_command_encoder();
                enc.set_compute_pipeline_state(&self.pipeline);
                enc.set_buffer(0, Some(&input), 0);
                enc.set_buffer(1, Some(&output), 0);
                let width = self
                    .pipeline
                    .thread_execution_width()
                    .min(self.pipeline.max_total_threads_per_threadgroup());
                enc.dispatch_threads(MTLSize::new(count as u64, 1, 1), MTLSize::new(width, 1, 1));
                enc.end_encoding();
                command.commit();
                command.wait_until_completed();
                if command.status() != MTLCommandBufferStatus::Completed {
                    return Err("Metal command failed".into());
                }
                Ok(
                    unsafe { std::slice::from_raw_parts(output.contents().cast::<u32>(), count) }
                        .to_vec(),
                )
            })
        }
    }
    pub fn hot() -> bool {
        use objc::{class, msg_send, sel, sel_impl};
        objc::rc::autoreleasepool(|| unsafe {
            let info: *mut objc::runtime::Object = msg_send![class!(NSProcessInfo), processInfo];
            let state: isize = msg_send![info, thermalState];
            state >= 2
        })
    }
}
#[cfg(target_os = "linux")]
mod imp {
    use super::*;
    use ocl::{flags, Buffer, Device, Platform, ProQue};
    pub struct Gpu {
        q: ProQue,
    }
    impl Gpu {
        pub fn new() -> Result<Self> {
            let mut selected = None;
            for platform in Platform::list() {
                if let Ok(devices) = Device::list(platform, Some(flags::DEVICE_TYPE_GPU)) {
                    if let Some(device) = devices.first() {
                        selected = Some((platform, *device));
                        break;
                    }
                }
            }
            let (platform, device) = selected.ok_or("no OpenCL GPU")?;
            let source=format!("{ARITH}\n__kernel void sweep(ulong start,ulong cap,__global uint *out) {{ size_t i=get_global_id(0);out[i]=screen(start+(ulong)i,cap); }}");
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
        pub fn screen(&self, start: u64, count: usize, cap: u64) -> Result<Vec<u32>> {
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
            unsafe {
                kernel.enq()?;
            }
            let mut result = vec![0; count];
            output.read(&mut result).enq()?;
            self.q.queue().finish()?;
            Ok(result)
        }
    }
    pub fn hot() -> bool {
        let Ok(zones) = std::fs::read_dir("/sys/class/thermal") else {
            return false;
        };
        zones
            .flatten()
            .filter(|z| z.file_name().to_string_lossy().starts_with("thermal_zone"))
            .any(|z| {
                std::fs::read_to_string(z.path().join("temp"))
                    .ok()
                    .and_then(|s| s.trim().parse::<u64>().ok())
                    .is_some_and(|t| t >= 80000)
            })
    }
}
pub use imp::*;
