# Iroh cluster hub (Rust)

Standalone replacement for `iroh_cluster_hub.py`. It serves the private worker and public contributor HTTP protocols, including telemetry, disjoint work ranges, contributor authentication, problem leases, submission records, settlement, and the SHA-256 credit ledger.

```sh
cargo build --release --manifest-path lts_harness/hub-rs/Cargo.toml
lts_harness/hub-rs/target/release/iroh-cluster-hub --bind 127.0.0.1 --port 7420 --fee-bps 0
```

Configuration retains `IROH_HUB_DATA_DIR` (default `$HOME/oma_work`), `IROH_COORDINATOR_SECRET`, and `IROH_COORDINATOR_SECRET_FILE` (default `$HOME/.config/leftafewthingsout/coordinator_secret.txt`). Existing JSON and JSONL state files are loaded directly. Secrets generated locally use mode 0600. The default bind remains loopback for the dumbpipe/Iroh tunnel.

Endpoints: `GET /health`, `/hits`, `/public/info`, `/public/leaderboard`, `/public/ledger`, `/public/submissions`, `/public/node/{id}`; `POST /heartbeat`, `/work/lease`, `/hit`, `/public/register`, `/public/lease`, `/public/submit`, `/public/settle`, `/public/queue/sync`; and CORS `OPTIONS`.

As in the original service, public problem leases and private heartbeats are in memory; queue, nodes, cursor positions, submissions, and ledger persist. Submission queues contain candidates awaiting the separate coordinator's Lean verification; this hub does not verify or relay proofs itself. Existing settlement behavior is retained, including appending a ledger event for each settlement request.

Request bodies are capped at 2 MB, and malformed or non-object JSON receives a 400 response. Coordinator-only code access and settlement/queue endpoints retain their header authentication. Public authentication accepts a body token or Bearer token.

Linux telemetry separates `loadavg` from `cpu_pct`, calculated from successive aggregate `/proc/stat` samples (idle and iowait excluded from busy; guest ticks not counted twice). Samples are cached for at least one second, and the initial or unavailable CPU measurement is null. `cpu_sample_seconds` reports the elapsed interval.

`rust_workers.cpu` and `.gpu` expose only checkpoint `start`, `end`, `next`, `task`, and numeric lease `id` from `$HOME/oma_work/lts-rust-20270102/{cpu-state,gpu-state}/lease.json`. Separate `rust_worker_status` reports `age_seconds` and `stale` (over five minutes or unavailable). This is checkpoint freshness, not a claim that a worker process is running.

When readable Intel i915/xe DRM nanosecond counters are available for `lts-gpu`, `gpu_process` reports its engine-time delta divided by elapsed wall time, per engine and summed. Duplicate descriptors are deduplicated by process lifetime, device, client and engine; newly seen counters need a second sample. This process engine-time share is distinct from `gpu_pct` (the existing device busy sysfs metric), and the sum can exceed 100% across engines. Absent or inaccessible counters omit `gpu_process` rather than fabricating zero.

Legacy engine log tails are bounded to 8 KiB and omitted from `engines` when older than five minutes. `engine_status` preserves age and stale metadata for each configured log.

The RAM and mixed workers expose epoch, window size, and next f through their sextic checkpoints. Set LTS_WORKER_ROOT to override the default parent of cpu-state, gpu-state, ram-state and mixed-state. Linux package temperature is reported when available.
