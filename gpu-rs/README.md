# Rust GPU screening worker

`cargo build --release --manifest-path lts_harness/gpu-rs/Cargo.toml` builds
`lts-gpu`. macOS uses Metal; Linux uses an OpenCL GPU (OpenCL development
loader/library required). There is no CPU fallback or CPU worker fleet.

Run explicitly with one of the subcommands (no arguments prints usage):

- `lts-gpu run` — lease and screen disjoint ranges from the hub.
- `lts-gpu self-test [START COUNT]` — cross-check GPU screening output against the
  reference CPU implementation and print a JSON report (`mismatches`,
  `gpu_rate_per_sec`, `cpu_1t_rate_per_sec`, `speedup_vs_1t_cpu`); exits non-zero
  on any mismatch.
- `lts-gpu bench [START COUNT CAP]` — benchmark local GPU screening throughput
  (defaults: `START=60000000000`, `COUNT=100000`, `CAP=512`) and emit a JSON
  `gpu_bench` report (`batch_size`, `elapsed_ms`, `ints_per_sec`, `candidates`).

Configure `LTS_HUB=http://127.0.0.1:7420` to an already established Iroh loopback
tunnel, `LTS_PEER` to a worker identity and `LTS_STATE` to a dedicated persistent
directory. `LTS_GPU_BATCH` defaults to 1024 in `run` mode (4096 in `bench`) and is
capped at 16384; `LTS_SPAN` defaults to 100000. On macOS Metal, **adaptive chunking**
splits dispatches into safe chunks (`<= 4096` integers by default) and automatically
halves chunk size on frame-time pressure or command-buffer failure to avoid GPU
watchdog timeouts. The hub's `/work/lease` allocator is the authority for disjoint
ranges. The worker does not independently authenticate Iroh or replace its tunnel.

A085053 (`lts-gpu run`) screens `n*k+1` for `1 <= k <= min(n,512)`; odd `n` skip
odd `k`, whose candidates are even and greater than 2. The shared shader
(`arithmetic.shader`) pairs a 25-prime wheel prefilter with hardware `mulhi`
64-bit high-word multiplies and Montgomery modular arithmetic across seven
Miller–Rabin bases (~207k int/s on Apple M2 Max). Host bounds guarantee
`n*512+1 <= u64::MAX`, and each input has a separate output slot so candidates are
not truncated by an atomic hit buffer.

The Metal and OpenCL backends also include **`a000215` 128-bit CIOS shader
support** (`sweep_a000215` / `a000215_screen`), using 2-limb 128-bit CIOS
Montgomery modular exponentiation to test `((n-1)^4 - 1) | (2^(n-1) - 1)` across
`u64` inputs (verified against the CPU reference in `cargo test`).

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
