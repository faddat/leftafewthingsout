# `lafto-sweep` (`sweep-rs`)

Standalone Rust numerical search and Lean tactic sweep tools porting `pari_z3_hunter.py`, `zero_token_lean_sweeper.py`, `nvme_prime_engine.cpp`, `erdos64_sat_search.py`, and `erdos647_gpu_sieve.py`. No Python, C++, PARI/GP, or Z3 runtime is required.

## Build

From `lts_harness/`:

```sh
cargo build --release --offline -p lafto-sweep
```

## Binaries & CLI Flags

- **`pari-z3-hunter`** `[LOG] [--once] [--brocard-max N] [--prime-max N] [--fermat-max-m N] [--fermat-max-k N]`
  - Pure-Rust Brocard-Ramanujan factorial square search (`num-bigint` + integer square root), odd-only prime sieve + exact `u128` modular arithmetic for Wieferich/Mirimanoff, and bounded Fermat candidate enumeration with the deterministic 64-bit Miller-Rabin witness set.
  - Defaults preserve original caps: factorials ≤ 50,000, primes ≤ 200,000,000 (~12 MiB sieve, single-threaded), Fermat `m = 14..=30`, `k = 1..=500,000`. Optional flags can tighten (never expand) these bounds. Repeats with a 5-second pause unless `--once` is passed. Binary name and `GP_*` log tags remain for compatibility; no Z3 or GP process is used.

- **`zero-token-lean-sweeper`** `--fc-dir DIR --stmts-dir DIR --queue JSONL [--workers 2] [--batch-size 12] [--max-lines 45] [--start-idx 0] [--end-idx 0] [--shm-dir DIR] [--solved-dir DIR] [--log FILE]`
  - Requires `lake` and an initialized Lean project cache; captures `lake env` once with bounded environment parsing.
  - 180-second timeout per batch and 90-second timeout per standalone candidate, with Unix process-group termination (`kill_process_group`) so Lean child processes do not leak.
  - Logs `ZERO_TOKEN_CANDIDATE` / `total_candidates`; candidate files still require repository `tools/check.sh` axiom/statement verification.

- **`nvme-prime-engine`** `[FILE] [THREADS] [--bytes N] [--threads N] [--sieve-only] [--a155904-start N] [--a077028-start N]`
  - Builds an odd-only file-backed segmented mmap sieve (default `primes_16G.bin`, 16 GiB cap, 4 workers), then sweeps A155904 (default start `17_179_869_185`) and A077028 (default start `100_000_001`).
  - Uses exact integer square root `isqrt_u64` (float initial estimate corrected via checked multiplication/addition) and checked mmap wrappers (`map_sieve_mut`, `map_sieve_readonly`).
  - Acquires an exclusive `<FILE>.lock` sidecar and verifies matching file length plus a versioned `<FILE>.ready` signature (`lafto-sweep-primes-v1 bytes=<N>`) written after `flush()` + `sync_all()`. Legacy empty markers trigger a rebuild.

- **`erdos64-sat-search`** `[--vertices N,...] [--generate-only] [--output-dir DIR] [--solver BIN] [--timeout SECS]`
  - Streams the degree-3 / no-4-cycle DIMACS CNF encoding (default `n = 50,52,54,56,58,60`; even `n` in `4..=60`) and invokes external `kissat` (default 300-second timeout) with Unix process-group cleanup (`kill_process_group`).
  - Parses multiline DIMACS models, validates degree-3 and absence of 4-cycles, and saves JSON graphs. Explicitly reports higher cycle lengths (8/16/32) as unchecked and never labels outputs as counterexamples.

- **`erdos647-gpu-sieve`** `[--max-n N] [--wheel-limit N] [--wheel-count N] [--primorial N]`
  - CPU divisor sieve (`try_reserve_exact` + checked length) and merged dual-wheel progression (defaults: contiguous ≤ 10,000,000, wheel ≤ 100,000,000, retain ≤ 1,000, primorial `720720`; ~382 MiB at defaults, reported before allocation). Preserves the legacy binary name; no GPU kernel is invoked.

## Environment Variables

No custom environment variables are required by the `lafto-sweep` binaries (`zero-token-lean-sweeper` inherits `PATH` to invoke `lake` and captures the Lean environment from `lake env`).

## Safety Guarantees

- **Zero non-test `unwrap`/`expect`**: `#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]` is enforced across `src/lib.rs` and all 5 binaries.
- **Safe Unix `kill_process_group(pid: u32)`**: In `zero-token-lean-sweeper` and `erdos64-sat-search`, children are spawned in their own process group (`process_group(0)`), and teardown validates `libc::pid_t::try_from(pid)` with `pgid > 1` before calling `libc::kill(-pgid, libc::SIGKILL)` so `-pgid < -1` (never `0` or `-1`, preventing accidental self-group or broadcast signals and `pid_t` overflow).
- **Checked mmap bounds & locking**: `nvme-prime-engine` validates non-zero address-space-fitting byte sizes, verifies resized file metadata length equals the expected size before mapping, verifies `map.len() as u64 == expected_bytes` after mapping, and uses disjoint `chunks_mut` slices without raw pointer sharing. A crash leaves a stale `.lock` file that must only be removed after confirming the prior process has exited; never truncate or run a non-locking writer against an active mapped file.
- **Exact `isqrt_u64` & checked arithmetic**: `isqrt_u64` eliminates `f64` precision drift near `u64::MAX`, and sieve/wheel/modular loops use checked arithmetic (`checked_mul`, `checked_add`, `u128`) and fallible allocations (`try_reserve` / `try_reserve_exact`).
- **Strictly local**: No binary contacts the hub, leases work, uses LLM credentials, submits proofs, or claims points; `HIT_CONFIRMED` lines are computational witnesses only.

## Testing

Run the full offline suite across all 6 targets (library + 5 binaries) from `lts_harness/`:

```sh
cargo test --offline -p lafto-sweep
```

Runs **38 passing tests** across all 6 targets (`src/lib.rs`: 3, `erdos64-sat-search`: 10, `erdos647-gpu-sieve`: 8, `nvme-prime-engine`: 6, `pari-z3-hunter`: 4, `zero-token-lean-sweeper`: 7), plus 1 `#[ignore]` manual local throughput benchmark in `erdos64-sat-search` (run explicitly with `-- --ignored`).
