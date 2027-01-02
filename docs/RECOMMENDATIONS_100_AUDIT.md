# 100-Recommendation Completion Matrix (`main`)

Authoritative completion audit of all **100** engineering, security, performance, deployment, CI/CD, and documentation recommendations implemented on `main` for **LeftAFewThingsOut**.

## Summary by Category

| Category | Range | Scope | Completed |
| --- | --- | --- | ---: |
| 1. Workspace Architecture, Shared Protocol & Crate Hygiene | #1–#10 | Root Cargo workspace, `lafto-protocol`, canonical 10% fee & math, OSS governance, Lean pins | 10 / 10 |
| 2. Hub Reliability, Persistence, API & Security Hardening | #11–#20 | Restart safety, rate limiting, CORS, secret rotation, `/v1` API, Prometheus `/metrics`, ledger checkpoints | 10 / 10 |
| 3. Public Iroh Gateway, Transport Isolation & Fleet Control | #21–#30 | ALPN separation, signed `GatewayManifest`, `doctor`, replay-safe `control-rs`, `lts-fleet status`, `iroh-mesh` | 10 / 10 |
| 4. GPU Acceleration, CPU Workers, Thermal Safety & Benchmarks | #31–#40 | 64/128-bit Montgomery shaders (~9.0× Metal), adaptive chunking, `LTS_HARD_TEMP_C`, `run_bench.sh`, `sweep-rs` | 10 / 10 |
| 5. Proof Harness, Static Linting, Intake & Receipts Integrity | #41–#50 | Native Lean linter, toolchain check, `setrlimit`, dead-letter quarantine, catalog parity, `fs2` receipt locks | 10 / 10 |
| 6. Tauri Desktop/Mobile App, Core Runtime & TUI | #51–#60 | Script-free CSP, encrypted fallback secrets, PKCE guard, `ComputeGuard`, WGSL hunter, `last-math-tui` | 10 / 10 |
| 7. Swarm Visualizer & Operator Observability | #61–#70 | SSE `/api/events`, `/api/status`, 4 badges, `>300s` dead-man alert, dark/light responsive UI, telemetry semantics | 10 / 10 |
| 8. Deployment, Packaging, Containers & Host Hardening | #71–#80 | Parameterized systemd (`hub`/`jacob`), atomic backups, `deploy_host.sh`, Docker Compose, macOS `launchd` | 10 / 10 |
| 9. CI/CD, Multi-Platform Releases & Supply-Chain Security | #81–#90 | Core Crates CI, secret scan, Dependabot, Public Iroh mobile targets, decoupled Tauri CI, `SHA256SUMS.txt` | 10 / 10 |
| 10. Documentation, Schemas, Economics & Auditability | #91–#100 | Root architecture, 10% fee spec, OpenAPI 3.1, catalog/transport/CI/lab-notes guides, release & audit index | 10 / 10 |
| **Total** | **#1–#100** | **All 10 categories** | **100 / 100 (100%)** |

> **Preserved Invariants:** `DEFAULT_FEE_BPS = 1000` (10% protocol fee credited to `@faddat`, contributors retain 90%) is preserved across `crates/lafto-protocol`, `hub-rs`, `public-iroh-rs`, and `tauri/src-tauri/src/fees.rs`. No files under `tauri/` were deleted, moved, or archived. No secrets, Iroh tickets, API keys, or tokens are committed or logged.

---

## 1. Workspace Architecture, Shared Protocol & Crate Hygiene (#1–#10)

| # | Recommendation | Concrete Files on `main` | Verification Method | Status |
| ---: | --- | --- | --- | --- |
| 1 | Unify all 12 core Rust crates plus shared protocol crate into a root Cargo workspace (cleanly excluding standalone `tauri/` and `public-iroh-rs/`) | `Cargo.toml`, `Cargo.lock`, `{hub,worker,gpu,sweep,fleet,intake,prover,receipts,artifact,control,control-client}-rs/Cargo.toml`, `visualizer/Cargo.toml` | `cargo test --workspace --locked`, `cargo check --workspace` | Done |
| 2 | Pin Rust toolchain and configure workspace release profile (`edition = "2021"`, `lto = "thin"`, `codegen-units = 1`) | `rust-toolchain.toml`, `Cargo.toml` | `cargo check --workspace --release`, CI `dtolnay/rust-toolchain` | Done |
| 3 | Create shared `lafto-protocol` crate with `#![deny(clippy::unwrap_used, clippy::expect_used)]` and canonical constants (`API_VERSION`, `PROTOCOL_EPOCH`, `ALPN_PUBLIC`, `ALPN_CONTROL`) | `crates/lafto-protocol/Cargo.toml`, `crates/lafto-protocol/src/lib.rs` | `cargo clippy -p lafto-protocol --all-targets -- -D warnings`, `cargo fmt -p lafto-protocol -- --check` | Done |
| 4 | Centralize canonical 10% (`DEFAULT_FEE_BPS = 1000`, `MAX_FEE_BPS = 2500`) fee accounting and IEEE-754 ties-to-even `round4` credited to `@faddat` | `crates/lafto-protocol/src/fees.rs`, `hub-rs/src/main.rs`, `tauri/src-tauri/src/fees.rs`, `public-iroh-rs/src/manifest.rs` | Unit & boundary tests (`cargo test -p lafto-protocol`, `cargo test -p iroh-cluster-hub`, Tauri `fees` tests) | Done |
| 5 | Centralize exact `u64`/`u128` number-theory kernels (7-base deterministic Miller–Rabin, A085053 screening, A000215 divisibility) | `crates/lafto-protocol/src/math.rs`, `worker-rs/src/bench.rs`, `gpu-rs/src/main.rs` | Unit & differential reference tests (`cargo test -p lafto-protocol`, `lts-gpu self-test`) | Done |
| 6 | Centralize constant-time secret comparison (`ct_eq` via `subtle`), zero-downtime `TokenRing`, `Redacted` wrapper, and `sanitize_log_line` | `crates/lafto-protocol/src/security.rs` | Unit tests covering constant-time match, rotation, and secret redaction | Done |
| 7 | Centralize crash-safe `fsync` atomic persistence (`atomic_write_synced`, `append_jsonl_synced`) and SHA-256 ledger hash-chain verification (`verify_ledger_chain`) | `crates/lafto-protocol/src/storage.rs` | Unit & tamper-detection tests (`cargo test -p lafto-protocol`) | Done |
| 8 | Remove stale experimental transport lockfiles to eliminate all 10 Dependabot advisories on `main` | Removed `public-iroh-rs/transports/{ble,nym,tor}/Cargo.lock`; updated `.gitignore` | `git status` verification, `cargo audit` on active lockfiles | Done |
| 9 | Add standard OSS governance, security disclosure, changelog, contributing guide, and developer task runner | `LICENSE`, `SECURITY.md`, `CONTRIBUTING.md`, `CHANGELOG.md`, `justfile` | `just --list`, markdown & command verification | Done |
| 10 | Pin Lean 4, Mathlib, `formal-conjectures` revisions, and `MAX_SUBMIT_BATCH = 200` in a shared machine-readable manifest | `configs/lean-toolchain.pins` | `scripts/validate_catalog.sh`, `prover-rs` & `receipts-rs` pin parser unit tests | Done |

---

## 2. Hub Reliability, Persistence, API & Security Hardening (#11–#20)

| # | Recommendation | Concrete Files on `main` | Verification Method | Status |
| ---: | --- | --- | --- | --- |
| 11 | Make `hub-rs` restart-safe with synced atomic writes, durable `public_leases.json`, `iroh_cluster_hits.jsonl`, and `/work/lease` rollback on write failure | `hub-rs/src/main.rs`, `crates/lafto-protocol/src/storage.rs` | Restart & crash-recovery unit tests (`cargo test -p iroh-cluster-hub`) | Done |
| 12 | Add graceful `SIGINT`/`SIGTERM` shutdown handling and bounded HTTP worker pool (`LTS_HUB_WORKERS`, clamped `1..=256`) | `hub-rs/src/main.rs` | `cargo clippy -p iroh-cluster-hub --all-targets -- -D warnings`, server dispatch unit tests | Done |
| 13 | Enforce per-IP and per-token 60-second sliding-window rate limiting (`LTS_RATE_LIMIT_PER_MIN`, returning HTTP `429 rate_limit_exceeded`) | `hub-rs/src/security.rs`, `hub-rs/src/main.rs` | Unit test `rate_limiter_enforces_per_ip_and_per_token_sliding_window` | Done |
| 14 | Enforce strict CORS allowlist (`LTS_CORS_ORIGINS`, loopback/`tauri://`/`lts://` only; ignore/never reflect wildcards `*`) | `hub-rs/src/security.rs`, `hub-rs/src/main.rs` | Unit test `cors_allowlist_permits_local_tauri_lts_and_configured_origins_only` | Done |
| 15 | Support zero-downtime coordinator secret rotation via `IROH_COORDINATOR_SECRET_PREV` backed by `TokenRing` | `hub-rs/src/security.rs`, `hub-rs/src/main.rs` | Unit test `token_ring_supports_zero_downtime_secret_rotation` | Done |
| 16 | Expose versioned `/v1/...` HTTP route aliases across all endpoints and publish matching OpenAPI 3.1 contract | `hub-rs/src/main.rs`, `docs/api/hub-v1.openapi.yaml` | HTTP dispatch tests + YAML schema lint | Done |
| 17 | Expose Prometheus text metrics (`GET /metrics`, `/v1/metrics`) and cross-platform hub telemetry without Unix-only failures | `hub-rs/src/metrics.rs`, `hub-rs/src/telemetry.rs`, `hub-rs/src/main.rs` | Unit test `prometheus_metrics_exposition_includes_hub_counters_and_gauges`, cross-OS CI | Done |
| 18 | Verify SHA-256 ledger hash chain at startup, maintain atomic `public_ledger_checkpoint.json`, and guarantee idempotent `/public/settle` (`409` on conflict) | `hub-rs/src/main.rs`, `crates/lafto-protocol/src/storage.rs` | Unit tests `startup_integrity_check_detects_tampered_ledger_and_exposes_in_health`, `settlement_writes_checkpoint_and_health_exposes_stale_peers` | Done |
| 19 | Support optional payout-address binding signatures (`sha256-binding` and detached Ed25519/ECDSA hex) on `POST /public/register` | `hub-rs/src/security.rs`, `hub-rs/src/main.rs` | Unit test `register_supports_optional_payout_signature_verification` | Done |
| 20 | Expose `stale_peers`/`stale_peers_pruned` in `/health` and verify crash/truncation/concurrency resilience under load | `hub-rs/src/main.rs`, `hub-rs/README.md` | Crash & concurrency tests (`leftover_tmp_files_*`, `truncated_trailing_jsonl_lines_*`, `corrupted_or_truncated_lease_files_*`, `concurrent_settlement_health_and_metrics_*`) | Done |

---

## 3. Public Iroh Gateway, Transport Isolation & Fleet Control (#21–#30)

| # | Recommendation | Concrete Files on `main` | Verification Method | Status |
| ---: | --- | --- | --- | --- |
| 21 | Enforce strict ALPN separation (`lafto/public/v1` + legacy public ALPNs allowed; `lafto/control/v1` and any `control`/`admin`/`private` ALPN rejected inbound, outbound, and in manifests) | `public-iroh-rs/src/lib.rs`, `crates/lafto-protocol/src/lib.rs`, `docs/TRANSPORTS.md` | Unit & integration tests (`cargo test --locked --manifest-path public-iroh-rs/Cargo.toml`) | Done |
| 22 | Emit and verify Ed25519-signed versioned `GatewayManifest` (`manifest.json`, `schema_version = 1`, `ticket_sha256`, `fee_bps = 1000`, `@faddat`, SemVer minimum) | `public-iroh-rs/src/manifest.rs`, `public-iroh-rs/src/lib.rs` | Unit tests covering signature verification, tamper rejection, ALPN/fee checks, SemVer gating | Done |
| 23 | Add capped exponential backoff (`BackoffPolicy`) with single fallback to `/lafto/hub/1` on outbound public dialers | `public-iroh-rs/src/lib.rs`, `public-iroh-rs/src/main.rs` | Unit tests + `cargo clippy --locked --all-targets --manifest-path public-iroh-rs/Cargo.toml -- -D warnings` | Done |
| 24 | Add `public-iroh doctor` offline configuration, key permission, port binding, env-conflict, and ticket IP-leakage diagnostics | `public-iroh-rs/src/doctor.rs`, `public-iroh-rs/src/main.rs` | Unit tests in `public-iroh-rs/src/doctor.rs` ensuring zero secret/ticket disclosure | Done |
| 25 | Strip direct IPv4/IPv6/`fe80::` candidates from minted public invites and add end-to-end loopback QUIC proxy integration tests | `public-iroh-rs/src/lib.rs`, `public-iroh-rs/tests/loopback_proxy.rs`, `docs/TRANSPORTS.md` | Integration test suite `public-iroh-rs/tests/loopback_proxy.rs` + doc tests | Done |
| 26 | Harden `control-rs` with replay protection (`MAX_CLOCK_SKEW_SECS = 30`, 4096-entry `ReplayGuard`), `TokenRing` rotation (`LTS_CONTROL_PREV_TOKEN`), zeroizing buffers, and process-group kill | `control-rs/Cargo.toml`, `control-rs/src/main.rs` | 9 unit tests in `control-rs/src/main.rs`, `cargo clippy -p lts-worker-control --all-targets -- -D warnings` | Done |
| 27 | Harden `control-client-rs` with zeroizing token buffers, CSPRNG hex nonces, anti-token-echo verification, and control-character response sanitization | `control-client-rs/Cargo.toml`, `control-client-rs/src/main.rs` | 6 unit tests in `control-client-rs/src/main.rs`, `cargo clippy -p lts-control-client --all-targets -- -D warnings` | Done |
| 28 | Implement unified `lts-fleet status [--hub URL] [--json]` CLI with stale-peer flagging (`>300s`), primary cursor summary, and log sanitization | `fleet-rs/Cargo.toml`, `fleet-rs/src/status.rs`, `fleet-rs/src/main.rs`, `fleet-rs/README.md` | 9 unit tests across `fleet-rs/src/{status,main}.rs` | Done |
| 29 | Upgrade embedded `iroh-mesh` with jittered `ReconnectBackoff`, live `TransportDiagnostics` (`direct_udp`/`relay`, RTT, reconnects), `X-Request-Id` propagation, and ticket redaction | `tauri/crates/iroh-mesh/src/{http,lib,node,ticket,tunnel}.rs`, `tauri/crates/iroh-mesh/src/bin/lafto-iroh.rs` | `cargo test --workspace --locked --manifest-path tauri/Cargo.toml` | Done |
| 30 | Document transport planes, IPv4/IPv6/mDNS/`fe80::` routing, safe ticket rotation, and experimental custom transport boundaries (`ble`, `nym`, `tor`) | `docs/TRANSPORTS.md`, `public-iroh-rs/README.md`, `iroh_mesh/README.md` | Cross-check against `public-iroh-rs` constants and systemd `RestrictAddressFamilies` | Done |

---

## 4. GPU Acceleration, CPU Workers, Thermal Safety & Benchmarks (#31–#40)

| # | Recommendation | Concrete Files on `main` | Verification Method | Status |
| ---: | --- | --- | --- | --- |
| 31 | Replace 64-step bit-loop `mulmod` in `gpu-rs` with 64-bit Montgomery/`mulhi` (`mont_mul`/`mont_pow`) + O(1) Knuth 128/64 remainder (~9.0× Apple M2 Max Metal speedup: `23,031` → `206,739 int/s`) | `gpu-rs/src/arithmetic.shader`, `gpu-rs/src/backend.rs` | Live Apple M2 Max Metal benchmark (`206,739 int/s`) + bit-exact `0`-mismatch `self-test` | Done |
| 32 | Implement `AdaptiveBatch` Metal/OpenCL dispatch chunking (`<= 4096`, 80 ms frame budget, halve on overrun/error) eliminating macOS GPU watchdog timeouts | `gpu-rs/src/backend.rs`, `gpu-rs/src/main.rs` | Live `LTS_GPU_BATCH=16384 lts-gpu self-test` run + unit tests in `gpu-rs/src/main.rs` | Done |
| 33 | Add `lts-gpu self-test` and `lts-gpu bench` JSON subcommands cross-checking GPU screening bit-for-bit against exact `lafto-protocol` CPU math | `gpu-rs/Cargo.toml`, `gpu-rs/src/main.rs`, `gpu-rs/README.md` | 7 unit tests in `gpu-rs/src/main.rs` + live `lts-gpu self-test 60000000000 100000` (`mismatches: 0`) | Done |
| 34 | Add 128-bit Montgomery A000215 screening (`mont_mul128`) in `gpu-rs` and 64-bit Montgomery (`mul_wide64`, `mont_mul64`) in Tauri WGSL GPU hunter | `gpu-rs/src/arithmetic.shader`, `tauri/src-tauri/src/hunter.wgsl`, `tauri/src-tauri/src/gpu.rs` | Differential CPU vs. shader unit tests in `gpu-rs` and `tauri/src-tauri/src/gpu.rs` | Done |
| 35 | Add 25-prime mod-210 wheel prefilter and `lts-worker bench --json` (`--threads`, `--start`, `--count`, `--k-max`) apples-to-apples CPU benchmark | `worker-rs/src/bench.rs`, `worker-rs/src/main.rs`, `worker-rs/README.md` | Unit tests + live M2 Max 1T (`78,040 int/s`) / 12T (`575,721 int/s`) benchmark runs | Done |
| 36 | Implement cross-OS thermal sensors (`thermal_sensors.rs`: Linux sysfs/hwmon, macOS Darwin thermal pressure, Windows fallback), `LTS_HARD_TEMP_C` hard-cap hysteresis, and structured thermal alerts | `worker-rs/src/thermal_sensors.rs`, `worker-rs/src/thermal_shared.rs`, `worker-rs/src/macos.rs` | Unit tests covering hysteresis, pressure mapping, thread budgets, and synthetic sysfs trees | Done |
| 37 | Harden `worker-rs` CPU utilization governor (`CPU_TARGET = 0.999`) and Intel UHD DRM engine GPU sampler | `worker-rs/src/governor.rs`, `worker-rs/src/intel_gpu.rs`, `worker-rs/Cargo.toml` | `cargo test -p lts-worker` | Done |
| 38 | Build cross-machine Bash 3.2+ JSON benchmark runner (`benchmarks/run_bench.sh`) with `--dry-run`, `--no-gpu`, graceful GPU-unavailable fallback, and candidate-count parity verification | `benchmarks/run_bench.sh`, `benchmarks/RUST_THROUGHPUT.md` | `bash -n benchmarks/run_bench.sh`, `./benchmarks/run_bench.sh --dry-run` JSON validation | Done |
| 39 | Harden all 5 `sweep-rs` search engines (`nvme-prime-engine`, `erdos64-sat-search`, `erdos647-gpu-sieve`, `pari-z3-hunter`, `zero-token-lean-sweeper`) with mmap bounds checks, process-group cleanup, safe ID validation, and randomized invariant tests | `sweep-rs/Cargo.toml`, `sweep-rs/src/lib.rs`, `sweep-rs/src/bin/*.rs` | 38 unit & randomized property tests (`cargo test -p lts-sweep`) | Done |
| 40 | Add stratified 60-problem benchmark fixture and publish apples-to-apples CPU vs. Metal GPU throughput report | `benchmarks/stratified_v1.jsonl`, `benchmarks/RUST_THROUGHPUT.md` | Fixture line/JSON verification + recorded live M2 Max measurements | Done |

---

## 5. Proof Harness, Static Linting, Intake & Receipts Integrity (#41–#50)

| # | Recommendation | Concrete Files on `main` | Verification Method | Status |
| ---: | --- | --- | --- | --- |
| 41 | Implement pure-Rust Lean 4 static linter (`lts-prover lint FILE [--json]`) rejecting forbidden tokens (`sorry`, `admit`, `axiom`, `native_decide`, `#eval`, `unsafe`, `implemented_by`), misplaced imports, missing theorems, and unbalanced delimiters | `prover-rs/src/lint.rs`, `prover-rs/src/runner.rs`, `prover-rs/src/main.rs` | Unit tests in `prover-rs/src/lint.rs` + pre-compile hook in `runner.rs` | Done |
| 42 | Implement `lts-prover check-toolchain` validating target Lean/Mathlib/`formal-conjectures` revisions against `configs/lean-toolchain.pins` | `prover-rs/src/toolchain.rs`, `prover-rs/src/main.rs`, `configs/lean-toolchain.pins` | Unit tests in `prover-rs/src/toolchain.rs` | Done |
| 43 | Add durable synced JSONL telemetry (`events.jsonl`) and Unix `setrlimit` (`RLIMIT_AS` via `LTS_LEAN_MAX_MEM_MIB`, `RLIMIT_CPU` via `LTS_LEAN_MAX_CPU_SEC`) bounds on Lean subprocesses | `prover-rs/src/events.rs`, `prover-rs/src/runner.rs`, `prover-rs/README.md` | Unit tests in `prover-rs/src/{events,runner}.rs` | Done |
| 44 | Accelerate corpus scoring (`407.84 ms` → `1.05 ms` on 3,000 rows) with cached regex/feature scoring and enforce exact `est_usd: null` accounting for unpriced trials | `prover-rs/src/scorer.rs`, `prover-rs/src/report.rs`, `prover-rs/src/bin/{build_aa_catalog,reuse_pipeline}.rs`, `prover-rs/src/lib.rs` | `cargo test -p lts-prover` + `scorer_cache_tests` benchmark comparison | Done |
| 45 | Add `intake-rs` dead-letter quarantine (`FailureDisposition`) classifying transient retryable vs. permanent submission/relay failures | `intake-rs/src/dead_letter.rs`, `intake-rs/src/lib.rs`, `intake-rs/src/bin/{credit_audit,public_node_client,public_relay_verifier}.rs` | Unit tests in `intake-rs/src/{dead_letter,lib}.rs` | Done |
| 46 | Implement offline model catalog schema validator and `configs/aa/` parity/drift checker (`validate_model_catalog`, `check_aa_catalog_parity`, `check_repo_aa_parity`) | `intake-rs/src/catalog.rs`, `intake-rs/Cargo.toml`, `scripts/validate_catalog.sh` | 8 offline catalog/parity unit tests in `intake-rs/src/catalog.rs` + `scripts/validate_catalog.sh` | Done |
| 47 | Add `receipts-rs` jittered exponential backoff retry (`RetryPolicy`), HTTP/transport error classification, quarantine ledger (`QuarantineRecord`), and `fs2` exclusive ledger locking (`.archive.lock`) | `receipts-rs/Cargo.toml`, `receipts-rs/src/lib.rs`, `receipts-rs/README.md` | Unit & concurrency tests (`cargo test -p lts-receipts`) | Done |
| 48 | Enforce `MAX_SUBMIT_BATCH = 200`, `ToolchainPins` verification, repo-path traversal rejection, idempotent duplicate-status recognition, and integrity auditing in `receipts-rs` | `receipts-rs/src/lib.rs`, `receipts-rs/src/bin/receipt_integrity_audit.rs` | Unit tests in `receipts-rs/src/lib.rs` and `receipt_integrity_audit.rs` | Done |
| 49 | Add versioned `lts-artifact/v1` audit schema, SHA-256 content verification (`sha256_file`, `verify_file_sha256`), and golden round-trip fixture tests in `artifact-rs` | `artifact-rs/Cargo.toml`, `artifact-rs/src/schema.rs`, `artifact-rs/src/lib.rs`, `artifact-rs/src/bin/*.rs`, `artifact-rs/src/tests/` | Golden fixture & schema round-trip tests (`cargo test -p lts-artifact`) | Done |
| 50 | Provide deterministic offline test fixtures (`sample_ledger.jsonl`, `sample_proof.lean`, `sample_queue.jsonl`) for zero-network CI verification | `tests/fixtures/sample_ledger.jsonl`, `tests/fixtures/sample_proof.lean`, `tests/fixtures/sample_queue.jsonl` | Consumed by workspace tests and offline lint/ledger checks | Done |

---

## 6. Tauri Desktop/Mobile App, Core Runtime & TUI (#51–#60)

| # | Recommendation | Concrete Files on `main` | Verification Method | Status |
| ---: | --- | --- | --- | --- |
| 51 | Lock down Tauri security CSP (`script-src 'none'`, `base-uri 'none'`, `object-src 'none'`) and narrow capability scopes to HTTPS OS browser open + `lefttosolve.com`/loopback HTTP | `tauri/src-tauri/tauri.conf.json`, `tauri/src-tauri/capabilities/default.json` | JSON validation + Tauri UI/app unit tests (`cargo test --workspace --locked --manifest-path tauri/Cargo.toml`) | Done |
| 52 | Implement authenticated encrypted fallback secret storage (`LAFTO-SEC-V1:` HMAC-SHA256 + CTR keystream, constant-time MAC verify, private file permissions) | `tauri/src-tauri/src/secrets.rs`, `tauri/src-tauri/src/accounts.rs` | RFC 4231 HMAC-SHA256 test vector + seal/open/tamper unit tests | Done |
| 53 | Harden OAuth PKCE loopback callback listener (`LoopbackCallbackServer`, `PkceCallbackGuard`, 300 s timeout, exact `/oauth/callback` & state verification) | `tauri/src-tauri/src/pkce.rs`, `tauri/src-tauri/src/ui.rs` | Unit tests in `tauri/src-tauri/src/{pkce,ui}.rs` | Done |
| 54 | Implement mobile/desktop `ComputeGuard` (`MobileResourcePolicy`, `ThermalLevel`, `ComputePauseReason`, override & Tauri IPC commands) gating prover/swarm work | `tauri/src-tauri/src/swarm.rs`, `tauri/src-tauri/src/state.rs`, `tauri/src-tauri/src/commands.rs`, `tauri/src-tauri/src/prover.rs` | MockRuntime command & guard state-machine unit tests | Done |
| 55 | Upgrade Tauri `hunter.rs` & `hunter.wgsl` with exact Montgomery arithmetic (`mul_wide64`, `mont_mul64`), leased work ranges, and differential GPU/CPU self-tests | `tauri/src-tauri/src/hunter.rs`, `tauri/src-tauri/src/hunter.wgsl`, `tauri/src-tauri/src/gpu.rs` | Unit & differential tests (`cargo test --workspace --locked --manifest-path tauri/Cargo.toml`, plus `--no-default-features` CPU-only build) | Done |
| 56 | Harden Tauri LLM prover routing (`has_sorry_before_main`, Lean block extraction, free-only OpenRouter eligibility guard, shared fallible `reqwest::Client`) | `tauri/src-tauri/src/llm.rs`, `tauri/src-tauri/src/catalog.rs`, `tauri/src-tauri/src/prover.rs` | Unit tests in `tauri/src-tauri/src/{llm,catalog,prover}.rs` | Done |
| 57 | Surface live Iroh `TransportDiagnostics` (`direct_udp`/`relay`, RTT, reconnect counts) from `mesh.rs` through `last-math-core` and app state | `tauri/src-tauri/src/mesh.rs`, `tauri/crates/last-math-core/src/network.rs`, `tauri/src-tauri/src/lib.rs` | Unit tests across `leftafewthingsout-app` and `last-math-core` | Done |
| 58 | Harden `last-math-core` shared actions, OAuth/account auth flows, hub refreshers, and compute lifecycle across desktop/mobile/TUI | `tauri/crates/last-math-core/src/{actions,auth,compute,network}.rs` | `cargo test --locked -p last-math-core --manifest-path tauri/Cargo.toml` | Done |
| 59 | Upgrade `last-math-tui` CLI/REPL parsing (`--free-only` vs. `--allow-spend` mutual exclusion, transport diagnostics display, redacted logs & secret-free snapshots) | `tauri/crates/last-math-tui/src/main.rs` | 7 unit tests in `tauri/crates/last-math-tui/src/main.rs` | Done |
| 60 | Enforce canonical `DEFAULT_FEE_BPS = 1000` (10% to `@faddat`) and `MAX_FEE_BPS = 2500` invariants and UI disclosure in Tauri | `tauri/src-tauri/src/fees.rs`, `tauri/src-tauri/src/ui.rs` | Unit tests in `tauri/src-tauri/src/{fees,ui}.rs` | Done |

---

## 7. Swarm Visualizer & Operator Observability (#61–#70)

| # | Recommendation | Concrete Files on `main` | Verification Method | Status |
| ---: | --- | --- | --- | --- |
| 61 | Add live Server-Sent Events (`GET /api/events`, `text/event-stream`) streaming updates without full-page reloads (preserving `<noscript>` fallback) | `visualizer/src/main.rs`, `visualizer/src/ui.rs` | Unit tests in `visualizer/src/{main,ui}.rs` | Done |
| 62 | Add compact `GET /api/status` summary JSON endpoint exposing badge counts, `dead_man_threshold_seconds` (`300`), and `dead_man_alert` | `visualizer/src/main.rs`, `visualizer/src/ui.rs` | Unit tests in `visualizer/src/main.rs` | Done |
| 63 | Render four distinct header status badges (Active Workers, Stale/Offline Peers, Unverified Screening Candidates, Verified Left to Solve Receipts) | `visualizer/src/ui.rs`, `visualizer/README.md` | HTML rendering & badge-count unit tests in `visualizer/src/ui.rs` | Done |
| 64 | Add assertive Dead-Man Peer Alert banner (`#deadManBanner`, `role="alert"`) triggered whenever any peer heartbeat age strictly exceeds `300s` | `visualizer/src/main.rs`, `visualizer/src/ui.rs` | Unit tests verifying threshold boundary (`<= 300s` clear, `> 300s` active) | Done |
| 65 | Implement mobile-responsive dark/light UI (`prefers-color-scheme: dark` and `light`) with pause/refresh controls (`?live=0`, `?period=week`) | `visualizer/src/ui.rs`, `visualizer/README.md` | Unit tests verifying CSS media queries & query-parameter handling | Done |
| 66 | Separate whole-host CPU busy vs. Load/cores ratio and whole-device GPU vs. Linux DRM process share with null-for-unavailable semantics | `visualizer/src/main.rs`, `visualizer/src/ui.rs` | Unit tests in `visualizer/src/main.rs` | Done |
| 67 | Support `SWARM_EXPECTED_MACHINES` physical fleet reconciliation without fabricating identity or utilization for offline hosts | `visualizer/src/main.rs`, `visualizer/README.md` | Unit tests in `visualizer/src/main.rs` | Done |
| 68 | Enforce 75-second stale sampling-gap protection and 120-second local checkpoint freshness windows while retaining stale public feed timestamps | `visualizer/src/main.rs` | Unit tests in `visualizer/src/main.rs` | Done |
| 69 | Support embedded HTML template fallback alongside `SWARM_VIS_DIR` override and `LTS_HUB_PORT` private-tunnel port selection | `visualizer/src/main.rs`, `visualizer/src/ui.rs` | `cargo test -p swarm-visualizer` | Done |
| 70 | Add comprehensive unit test coverage for visualizer routes, SSE framing, escaping, badges, and dead-man alerts | `visualizer/Cargo.toml`, `visualizer/src/main.rs`, `visualizer/src/ui.rs` | 13 unit tests across `visualizer/src/{main,ui}.rs` | Done |

---

## 8. Deployment, Packaging, Containers & Host Hardening (#71–#80)

| # | Recommendation | Concrete Files on `main` | Verification Method | Status |
| ---: | --- | --- | --- | --- |
| 71 | Parameterize Linux hub systemd user units via optional `hub.env` (`hub.env.example`) while keeping secrets isolated in mode-`0600` files | `deploy/hub/hub.env.example`, `deploy/hub/lafto-hub.service`, `deploy/hub/lafto-private.service`, `deploy/hub/README.md` | Unit file syntax inspection + `deploy/deploy_host.sh --dry-run` | Done |
| 72 | Add 6-hourly atomic hub state backup timer & script (`backup-hub-state.sh`) with SHA-256 manifest, retention pruning, and optional `age`/`gpg` encryption | `deploy/hub/backup-hub-state.sh`, `deploy/hub/lafto-backup.service`, `deploy/hub/lafto-backup.timer` | `bash -n deploy/hub/backup-hub-state.sh` + systemd timer/unit validation | Done |
| 73 | Add `journald` log-retention and rate-limit configuration template for hub and worker hosts | `deploy/hub/journald-lafto.conf.example`, `deploy/hub/README.md` | Config syntax review | Done |
| 74 | Harden all 7 Jacob systemd user units (`MemoryMax=`, `RestartSec=5`, `StartLimitIntervalSec=300`, `StartLimitBurst=10`, `ProtectSystem=strict`, `ProtectHome=read-only`, `AF_NETLINK`) | `deploy/jacob/lts-jacob-{control,hub,iroh,odd,opencl,sampler,worker}.service` | Unit directive review + `systemd-analyze --user verify` check in `deploy_host.sh` | Done |
| 75 | Parameterize all Jacob systemd units via optional `jacob.env` (`jacob.env.example`) without embedding tickets or tokens | `deploy/jacob/jacob.env.example`, `deploy/jacob/README.md` | Template & unit cross-check | Done |
| 76 | Create checksum-verified host deployment script (`deploy/deploy_host.sh`) enforcing clean `main`, `--dry-run`, remote SHA-256 verification, `systemd-analyze --user verify`, and rolling `/health` checks | `deploy/deploy_host.sh` | `bash -n deploy/deploy_host.sh`, `./deploy/deploy_host.sh --host user@example --role hub --dry-run` | Done |
| 77 | Add self-contained local Docker Compose sandbox (`hub-rs` + `worker-rs` + `visualizer`) with multi-stage Rust build and zero external secrets | `deploy/docker/Dockerfile`, `deploy/docker/compose.yml`, `deploy/docker/README.md` | YAML lint (`compose.yml`) + Dockerfile syntax review | Done |
| 78 | Add macOS `launchd` LaunchAgent templates for private hub tunnel, adaptive thermal worker (`LTS_HARD_TEMP_C=85`), and swarm visualizer | `deploy/macos/com.faddat.lafto.{hub-tunnel,worker,visualizer}.plist`, `deploy/macos/README.md` | `plutil -lint deploy/macos/*.plist` | Done |
| 79 | Suppress raw stdout/stderr on private `dumbpipe` systemd and `launchd` templates so private Iroh tickets cannot leak to logs | `deploy/hub/lafto-private.service`, `deploy/jacob/lts-jacob-iroh.service`, `deploy/macos/com.faddat.lafto.hub-tunnel.plist` | Service & plist inspection (`StandardOutput=null`, `StandardError=null`) | Done |
| 80 | Refresh cross-platform operator documentation (`mobile/README.md`, `windows/README.md`, `deploy/*/README.md`) to reflect native Rust & Tauri tooling | `mobile/README.md`, `windows/README.md`, `deploy/hub/README.md`, `deploy/jacob/README.md`, `deploy/docker/README.md`, `deploy/macos/README.md` | Cross-link and command verification | Done |

---

## 9. CI/CD, Multi-Platform Releases & Supply-Chain Security (#81–#90)

| # | Recommendation | Concrete Files on `main` | Verification Method | Status |
| ---: | --- | --- | --- | --- |
| 81 | Add `Core Crates CI` workflow running `rustfmt`, `clippy -D warnings`, and `cargo test --workspace --locked` across `ubuntu-24.04` and `macos-15` | `.github/workflows/core-crates-ci.yml` | YAML lint + local `just fmt && just lint && just test` | Done |
| 82 | Add automated `secret-scan` CI job blocking leaked GitHub tokens (`gho_`/`ghp_`), OpenRouter keys (`sk-or-v1-*`), and PEM private keys | `.github/workflows/core-crates-ci.yml` | Workflow YAML lint + `git grep` secret-pattern check | Done |
| 83 | Configure weekly grouped Dependabot updates for root `Cargo.toml`, `/tauri`, `/public-iroh-rs`, and `github-actions` | `.github/dependabot.yml` | YAML syntax & Dependabot v2 schema check | Done |
| 84 | Upgrade `Public Iroh` CI with `clippy -D warnings`, integration/doc tests across Linux/macOS/Windows, and `aarch64-apple-ios` / `aarch64-linux-android` cross-compilation | `.github/workflows/public-iroh.yml` | YAML lint + `cargo clippy/test --locked --manifest-path public-iroh-rs/Cargo.toml` | Done |
| 85 | Decouple Tauri CI OS test jobs (`tests-linux`, `tests-macos`, `tests-windows`) so platform packaging only waits on its matching host test suite | `.github/workflows/tauri-ci-release.yml` | YAML lint + job dependency graph verification | Done |
| 86 | Pin and cache `tauri-cli =2.13.1` across all 5 Tauri build jobs while running `--locked` and `--no-default-features` CPU-only checks | `.github/workflows/tauri-ci-release.yml` | YAML lint + `cargo test --locked -p last-math-core -p leftafewthingsout-app --no-default-features --lib --manifest-path tauri/Cargo.toml` | Done |
| 87 | Fix Tauri Android SDK (`sdkmanager` numeric platform fallback, Java 21, `build-tools;36.0.0`, NDK) and iOS simulator linking (`SystemConfiguration.framework`, `libresolv.tbd`, `protected` keyring feature) | `.github/workflows/tauri-ci-release.yml` | Green GitHub Actions runs on `main` (commits `c4a38e8`, `1450941`) + YAML lint | Done |
| 88 | Fix Linux Flatpak bundle CI (icon dimensions, GNOME SDK 51, Rust extension 26.08) and enforce strict SemVer tag gating with `SHA256SUMS.txt` release attestations | `.github/workflows/tauri-ci-release.yml` | Green Flatpak CI run + SemVer regex & checksum step audit | Done |
| 89 | Add `justfile` encapsulating formatting, clippy, all-workspace tests, A085053 benchmark, GPU self-test, fleet status, and `cargo audit` | `justfile` | `just --list` & command parity with CI workflows | Done |
| 90 | Add Bash 3.2+ offline validation script (`scripts/validate_catalog.sh`) checking `configs/lean-toolchain.pins`, `intake-rs` catalog parity, and `last-math-core` catalog tests | `scripts/validate_catalog.sh` | `bash -n scripts/validate_catalog.sh` + `./scripts/validate_catalog.sh --help` | Done |

---

## 10. Documentation, Schemas, Economics & Auditability (#91–#100)

| # | Recommendation | Concrete Files on `main` | Verification Method | Status |
| ---: | --- | --- | --- | --- |
| 91 | Add system architecture diagram and complete 16-crate workspace/standalone index to the root `README.md` | `README.md` | Path & crate cross-check against `Cargo.toml`, `tauri/`, `public-iroh-rs/` | Done |
| 92 | Document complete 10% (`1000 bps` to `@faddat`) protocol fee schedule, precision rules, worked numeric examples, payout lifecycle, and SHA-256 hash-chain verification | `PUBLIC_NODES.md` | Cross-check against `crates/lafto-protocol/src/fees.rs` and `hub-rs/src/main.rs` | Done |
| 93 | Publish formal OpenAPI 3.1 specification covering `hub-rs` `v1` endpoints, authentication headers, rate limits, and JSON schemas | `docs/api/hub-v1.openapi.yaml` | YAML lint + route parity check against `hub-rs/src/main.rs` | Done |
| 94 | Publish Canonical Model Catalog Schema & Synchronization Guide covering `aaCatalog.json`, `hf_repos.json`, and 348 `configs/aa/` routes | `docs/CATALOG_SCHEMA.md` | Cross-check against `intake-rs/src/catalog.rs` and `tauri/src-tauri/src/catalog.rs` | Done |
| 95 | Create chronological and thematic quick-jump navigation index for the 48 KB `LAB_NOTES.md` campaign log while keeping `LAB_NOTES.md` intact | `docs/LAB_NOTES_INDEX.md` | Anchor/line-range check against `LAB_NOTES.md` | Done |
| 96 | Publish Transport Architecture & Security Boundaries guide covering ALPN isolation, NAT/IPv6/mDNS/`fe80::`, `GatewayManifest`, and safe ticket rotation | `docs/TRANSPORTS.md` | Cross-check against `public-iroh-rs/src/{lib,manifest,doctor}.rs` | Done |
| 97 | Publish CI/CD & Developer Tooling Guide documenting all 3 workflows, Dependabot, `SHA256SUMS.txt` attestations, and optional signing/notarization secrets | `docs/CI_GUIDE.md` | Cross-check against `.github/workflows/*.yml`, `.github/dependabot.yml`, `justfile` | Done |
| 98 | Publish pre-tag Releasing Checklist covering lockfiles, zero advisories, `DEFAULT_FEE_BPS = 1000`, Lean pins, SemVer tags, and public ticket publishing | `docs/RELEASING.md` | Cross-check against CI release job & `configs/lean-toolchain.pins` | Done |
| 99 | Update all core crate READMEs with current subcommands, environment variables, security controls, and offline verification instructions | `hub-rs/README.md`, `worker-rs/README.md`, `gpu-rs/README.md`, `fleet-rs/README.md`, `prover-rs/README.md`, `receipts-rs/README.md`, `visualizer/README.md`, `public-iroh-rs/README.md` | CLI flag & env-var cross-check against source modules | Done |
| 100 | Publish this 100-Recommendation Completion Matrix and link all core guides (`RECOMMENDATIONS_100_AUDIT.md`, `CATALOG_SCHEMA.md`, `LAB_NOTES_INDEX.md`, `TRANSPORTS.md`, `CI_GUIDE.md`) from the documentation index | `docs/RECOMMENDATIONS_100_AUDIT.md`, `docs/README.md` | Relative link & file-existence audit | Done |
