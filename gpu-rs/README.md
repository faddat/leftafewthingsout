# Rust GPU screening worker

`cargo build --release --manifest-path lts_harness/gpu-rs/Cargo.toml` builds
`lts-gpu`. macOS uses Metal; Linux uses an OpenCL GPU (OpenCL development
loader/library required). There is no CPU fallback or CPU worker fleet.

Run explicitly with `lts-gpu run`; no arguments only prints usage. Configure
`LTS_HUB=http://127.0.0.1:7420` to an already established Iroh loopback tunnel,
`LTS_PEER` to a worker identity and `LTS_STATE` to a dedicated persistent directory.
`LTS_GPU_BATCH` defaults to 1024 and is capped at 16384; `LTS_SPAN` defaults to
100000. The hub's `/work/lease` allocator is the authority for disjoint ranges.
The worker does not independently authenticate Iroh or replace its tunnel.

A085053 screens `n*k+1` for `1 <= k <= min(n,512)`; odd n skip odd k,
whose candidates are even and greater than 2. Seven Miller–Rabin bases cover
u64 inputs, and modular multiplication avoids overflow. Host bounds guarantee
`n*512+1 <= u64::MAX`. Each input has a separate output slot, so candidates
are not truncated by an atomic hit buffer. A000215 is deliberately absent.

`events.jsonl` contains only unverified screening candidates and completion of
bounded screening. No full counterexample claims, Lean proofs, points claims,
site submission, or remote candidate publication occur. Independent CPU/full
predicate verification is still required. Cursor saves follow durable event
writes; crashes may duplicate candidate records, but do not skip their range.
Checkpoint saves sync the file, atomically rename it, then sync its parent
directory so the replacement directory entry is persisted. Errors propagate
instead of reporting a successful checkpoint save.
Keep state attached to its original hub allocator and do not clone it across
hosts. The process holds both `gpu.lock` and `lease.lock` using nonblocking
exclusive advisory locks until exit. The latter matches `lts-worker lease`,
preventing simultaneous CPU/GPU lease workers from modifying one directory.
Their checkpoint schemas remain different: use separate state directories;
the shared lock does not make checkpoints interchangeable.

Before GPU initialization and between dispatches, the worker pauses on macOS
serious/critical thermal pressure or a Linux sensor reading >=80 C. Linux reads
compute-related thermal zones (CPU/GPU/SoC/package/cluster) and recognized
CPU/GPU hwmon drivers such as coretemp, k10temp, amdgpu, nouveau, i915 and xe.
Unrelated devices such as NVMe, battery and generic board sensors are excluded;
an unrecognized driver does not establish usable compute thermal telemetry.
For selected inputs, unavailable, malformed, zero,
negative and implausible readings do not establish a cool state. With no valid
telemetry the worker pauses rather than dispatching. It rechecks every five
seconds and logs once per minute. After a hot or unknown state it resumes only
at macOS nominal pressure or Linux readings below 70 C, avoiding rapid cycling.
These are system sensors and do not guarantee dedicated GPU junction coverage.

Each dispatch is followed by a compositor yield of 1/999 of dispatch
time (at most 10 ms), then another
pressure check before the next dispatch. Healthy telemetry imposes no fixed
duty cap; warm telemetry adds a 500 ms delay. A submitted GPU dispatch cannot
be preempted by this process; reduce the batch for tighter responsiveness.
GPU device/shader execution must be validated separately from Rust compilation;
compile-only validation does not establish hardware results.
