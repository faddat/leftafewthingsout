# Iroh cluster hub (Rust)

Standalone replacement for `iroh_cluster_hub.py`. It serves the private worker and public contributor HTTP protocols, including telemetry, disjoint work ranges, contributor authentication, problem leases, submission records, settlement, and the SHA-256 credit ledger.

```sh
cargo build --release --manifest-path lts_harness/hub-rs/Cargo.toml
lts_harness/hub-rs/target/release/iroh-cluster-hub --bind 127.0.0.1 --port 7420 --fee-bps 1000
```

## Protocol fee: 10% to `faddat`

Every verified proof's liquid points are split at settlement: **10% (1000 bps) is credited to the coordinator account `faddat` (`@faddat`)**, the contributor keeps the remaining 90%. `--fee-bps` defaults to 1000 (clamped to 0..2500), so a hub started without the flag already takes the cut; pass `--fee-bps 0` only for an explicit fee waiver. The schedule is published in `economics` (`current_fee_bps`, `steady_fee_bps`, `fee_recipient`) on `/public/info`, `/public/register` and `/public/leaderboard`; each settled submission and its `proof_settled` ledger entry records `protocol_fee_points`, `net_contributor_credit` and `fee_recipient`, and `/public/leaderboard` returns the accrued coordinator total as `coordinator`. Set `LAFTO_FEE_RECIPIENT_ADDRESS` to attach a payout address.

Configuration retains `IROH_HUB_DATA_DIR` (default `$HOME/oma_work`), `IROH_COORDINATOR_SECRET`, and `IROH_COORDINATOR_SECRET_FILE` (default `$HOME/.config/leftafewthingsout/coordinator_secret.txt`). Existing JSON and JSONL state files are loaded directly. Secrets generated locally use mode 0600. The default bind remains loopback for the dumbpipe/Iroh tunnel.

Endpoints: `GET /health`, `/hits`, `/public/info`, `/public/leaderboard`, `/public/ledger`, `/public/submissions`, `/public/node/{id}`; `POST /heartbeat`, `/work/lease`, `/hit`, `/public/register`, `/public/lease`, `/public/submit`, `/public/settle`, `/public/queue/sync`; and CORS `OPTIONS`.

As in the original service, public problem leases and private heartbeats are in memory; queue, nodes, cursor positions, submissions, and ledger persist. Submission queues contain candidates awaiting the separate coordinator's Lean verification; this hub does not verify or relay proofs itself.

A settlement is final. `/public/settle` appends one `proof_settled` ledger event per submission; a retried identical request is answered from the ledger with `idempotent_replay: true`, and any different settlement of an already-settled submission is refused with `409 submission_already_settled` (the recorded settlement is in `recorded`). The leaderboard and the coordinator total count each submission once — its latest event — so ledgers that already contain replays from before this rule stop double-crediting without being rewritten. `cargo test` covers both.

Request bodies are capped at 2 MB, and malformed or non-object JSON receives a 400 response. Coordinator-only code access and settlement/queue endpoints retain their header authentication. Public authentication accepts a body token or Bearer token.

Linux telemetry separates `loadavg` from `cpu_pct`, calculated from successive aggregate `/proc/stat` samples (idle and iowait excluded from busy; guest ticks not counted twice). Samples are cached for at least one second, and the initial or unavailable CPU measurement is null. `cpu_sample_seconds` reports the elapsed interval.

`rust_workers.cpu` and `.gpu` expose only checkpoint `start`, `end`, `next`, `task`, and numeric lease `id` from `$HOME/oma_work/lts-rust-20270102/{cpu-state,gpu-state}/lease.json`. Separate `rust_worker_status` reports `age_seconds` and `stale` (over five minutes or unavailable). This is checkpoint freshness, not a claim that a worker process is running.

When readable Intel i915/xe DRM nanosecond counters are available for `lts-gpu`, `gpu_process` reports its engine-time delta divided by elapsed wall time, per engine and summed. Duplicate descriptors are deduplicated by process lifetime, device, client and engine; newly seen counters need a second sample. This process engine-time share is distinct from `gpu_pct` (the existing device busy sysfs metric), and the sum can exceed 100% across engines. Absent or inaccessible counters omit `gpu_process` rather than fabricating zero.

Legacy engine log tails are bounded to 8 KiB and omitted from `engines` when older than five minutes. `engine_status` preserves age and stale metadata for each configured log.
