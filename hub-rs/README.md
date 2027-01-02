# Iroh cluster hub (Rust)

Standalone replacement for `iroh_cluster_hub.py`. It serves the private worker and public contributor HTTP protocols, including telemetry, disjoint work ranges, contributor authentication, problem leases, submission records, settlement, and the SHA-256 credit ledger.

```sh
cargo build --release --manifest-path lts_harness/hub-rs/Cargo.toml
lts_harness/hub-rs/target/release/iroh-cluster-hub --bind 127.0.0.1 --port 7420 --fee-bps 1000
```

## Protocol fee: 10% to `@faddat`

Every verified proof's liquid points are split at settlement: **10% (`DEFAULT_FEE_BPS = 1000`, 1000 bps) is credited to the coordinator account `faddat` (`@faddat`)**, the contributor keeps the remaining 90%. `--fee-bps` defaults to `1000` (clamped to `0..=2500`), so a hub started without the flag already takes the cut; pass `--fee-bps 0` only for an explicit fee waiver. The schedule is published in `economics` (`current_fee_bps`, `steady_fee_bps`, `fee_recipient`) on `/public/info`, `/public/register` and `/public/leaderboard`; each settled submission and its `proof_settled` ledger entry records `protocol_fee_points`, `net_contributor_credit` and `fee_recipient`, and `/public/leaderboard` returns the accrued coordinator total as `coordinator`. Set `LAFTO_FEE_RECIPIENT_ADDRESS` to attach a payout address.

## Configuration and hardening

| Variable | Default | Meaning |
|---|---|---|
| `IROH_HUB_DATA_DIR` | `$HOME/oma_work` | Persistent state, ledger, and checkpoint directory |
| `IROH_COORDINATOR_SECRET` | unset | Primary coordinator secret (overrides file) |
| `IROH_COORDINATOR_SECRET_PREV` | unset | Previous coordinator secret accepted during zero-downtime key rotation |
| `IROH_COORDINATOR_SECRET_FILE` | `$HOME/.config/leftafewthingsout/coordinator_secret.txt` | Secret file path (generated locally with mode `0600`) |
| `LTS_HUB_WORKERS` | `16` | Bounded HTTP worker pool size (clamped `1..=256`) |
| `LTS_RATE_LIMIT_PER_MIN` | `120` | Per-IP / per-token 60-second sliding-window rate limit (clamped `1..=100000`; excess returns `429 rate_limit_exceeded`) |
| `LTS_CORS_ORIGINS` | unset | Comma-separated extra exact CORS origins (wildcards `*` are ignored and never reflected); loopback `http://127.0.0.1[:*]`, `http://localhost[:*]`, `tauri://localhost`, `https://tauri.localhost`, and `lts://localhost` are always allowed |
| `LAFTO_FEE_RECIPIENT_ADDRESS` | unset | Optional payout address attached to coordinator economics |

Existing JSON and JSONL state files are loaded directly. The default bind remains loopback for the dumbpipe/Iroh tunnel.

## Endpoints and versioned API

Endpoints: `GET /health`, `/metrics`, `/hits`, `/public/info`, `/public/leaderboard`, `/public/ledger`, `/public/submissions`, `/public/node/{id}`; `POST /heartbeat`, `/work/lease`, `/hit`, `/public/register`, `/public/lease`, `/public/submit`, `/public/settle`, `/public/queue/sync`; and CORS `OPTIONS`.

- **Versioned aliases (`/v1/...`)**: Every route is also served under `/v1/...` (for example `/v1/health`, `/v1/metrics`, `/v1/public/info`, `/v1/public/register`, `/v1/public/node/{id}`).
- **Prometheus metrics (`GET /metrics` / `GET /v1/metrics`)**: Exposes Prometheus text-format counters and gauges (active peers, leases, submissions, settlements, rate-limited requests, and protocol fee bps).
- **Stale peer reporting (`GET /health`)**: Exposes `stale_peers` and `stale_peers_pruned` alongside active peer telemetry so operators and CLI/dashboard tools can flag silent workers.
- **Optional payout signature (`POST /public/register`)**: Contributors with a `payout_address` may supply `payout_signature` to bind their address. Supported formats are `sha256:<64-hex>` (or bare/`0x` 64-hex) matching `SHA-256("lafto-payout-v1:{handle}:{payout_address}")` (`payout_signature_scheme: "sha256-binding"`), or a non-zero detached 64-byte Ed25519 / 65-byte ECDSA hex signature (`"detached-hex"`). Verified registrations record `payout_signature_scheme` and `payout_signature_sha256` on the node and ledger event; supplying `payout_signature` without `payout_address` is rejected.

As in the original service, public problem leases and private heartbeats are in memory; queue, nodes, cursor positions, submissions, and ledger persist. Submission queues contain candidates awaiting the separate coordinator's Lean verification; this hub does not verify or relay proofs itself.

A settlement is final. `/public/settle` appends one `proof_settled` ledger event per submission and atomically updates `public_ledger_checkpoint.json` (a compact ledger checkpoint snapshot alongside the append-only JSONL ledger). A retried identical request is answered from the ledger with `idempotent_replay: true`, and any different settlement of an already-settled submission is refused with `409 submission_already_settled` (the recorded settlement is in `recorded`). The leaderboard and the coordinator total count each submission once — its latest event — so ledgers that already contain replays from before this rule stop double-crediting without being rewritten. `cargo test` covers both.

Request bodies are capped at 2 MB, and malformed or non-object JSON receives a 400 response. Coordinator-only code access and settlement/queue endpoints retain their header authentication. Public authentication accepts a body token or Bearer token.

Linux telemetry separates `loadavg` from `cpu_pct`, calculated from successive aggregate `/proc/stat` samples (idle and iowait excluded from busy; guest ticks not counted twice). Samples are cached for at least one second, and the initial or unavailable CPU measurement is null. `cpu_sample_seconds` reports the elapsed interval.

`rust_workers.cpu` and `.gpu` expose only checkpoint `start`, `end`, `next`, `task`, and numeric lease `id` from `$HOME/oma_work/lts-rust-20270102/{cpu-state,gpu-state}/lease.json`. Separate `rust_worker_status` reports `age_seconds` and `stale` (over five minutes or unavailable). This is checkpoint freshness, not a claim that a worker process is running.

When readable Intel i915/xe DRM counters are available for `lts-gpu`, `gpu_process` reports aggregate per-engine utilization. i915 engine-time counters use wall-time deltas; xe cycle counters use GPU total-cycle deltas. Shared DRM clients are counted once across duplicated descriptors and processes, and temporary counter regressions retain their high-water marks. New clients and changed process lifetimes require a second sample. Aggregate `percent` can exceed 100 across engines; `busiest_engine_percent` normalizes each engine group by its advertised capacity and bounds the estimate to 0–100.

`gpu_pct` prefers device-wide sysfs busy sensors. When unavailable, it uses the `lts-gpu` busiest-engine estimate, with `gpu_pct_source: "proc_fdinfo_lts_gpu"` and an explicit label distinguishing this process estimate from device-wide busy. Missing or invalid sensors and first samples omit utilization instead of fabricating zero.

Legacy engine log tails are bounded to 8 KiB and omitted from `engines` when older than five minutes. `engine_status` preserves age and stale metadata for each configured log.
