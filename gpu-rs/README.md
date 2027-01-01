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
Keep state attached to its original hub allocator and do not clone it across
hosts. A local advisory lock prevents simultaneous use of one state directory.

Between dispatches the worker pauses on macOS serious/critical thermal pressure
or a Linux thermal-zone reading >=80 C, and always yields 100 ms. Linux systems
without exposed thermal-zone telemetry have only the fixed yield. A submitted
GPU dispatch cannot be preempted by this process; reduce the batch for tighter
responsiveness. GPU device/shader execution must be validated separately from
Rust compilation; compile-only validation does not establish hardware results.
