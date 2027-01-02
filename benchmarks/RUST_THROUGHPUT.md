# Local Rust throughput checks, 2027-01-02

Measurements on one Mac during parallel development. Each timed job used
one thread. Other builds and host load can move these numbers. They measure
individual operations and give no estimate of fleet throughput or proof yield.

| Work | Before | After | Evidence |
|---|---:|---:|---|
| Erdős 647 divisor table, 10 million entries | 896 ms | 401 ms | Median of three runs. Reference enumeration through 100,000 and square parity checks. |
| Dense wheel, limit 1 million, stride 1, retain 1,000 | 60.39 ms | 5.73 ms | Seven runs. Matching prefix and total of 999,976. Median peak RSS fell from 29.81 to 1.64 MiB. |
| Erdős 64, three 32-vertex SAT files, buffer reuse alone | 640 ms | 452 ms | One release comparison. Byte comparison passed at 12 and 32 vertices. No SAT solver included. |
| Erdős 64, one 32-vertex encoding with literal caching | 99.59 ms | 34.75 ms | Six alternating runs per implementation writing to /dev/null. Baseline includes buffer reuse. Saved files also matched byte for byte. |
| Sextic table probes | 134.37 ms | 122.84 ms | Six alternating samples. Differential checks compare ordered hits against the earlier loop. |
| Corpus scoring, 3,000 synthetic rows | 407.84 ms | 1.05 ms | Release comparison with matching accumulated scores. Excludes corpus loading and model calls. |
| Five small Lean proofs | 1.955 s | 1.331 s | One warm project, Lake wrapper first. Includes the environment capture. Identical exit codes and diagnostics. No Mathlib. |

Use the following commands from the repository root with dependencies cached.
The SAT benchmark times the current implementation. To compare revisions, run
the same fixture on each revision and compare the generated files. The worker
and scoring benchmarks retain their earlier routines in test code.

```sh
cargo test --offline --release -j 1 --manifest-path sweep-rs/Cargo.toml --bin erdos64-sat-search --bin erdos647-gpu-sieve --bin zero-token-lean-sweeper
cargo test --offline --release -j 1 --manifest-path sweep-rs/Cargo.toml --bin erdos64-sat-search throughput_benchmark -- --ignored --nocapture --test-threads=1
cargo test --offline --release -j 1 --manifest-path worker-rs/Cargo.toml sextic -- --include-ignored --nocapture --test-threads=1
cargo test --offline --release -j 1 --manifest-path prover-rs/Cargo.toml --bin lts-prover scorer_cache_tests -- --include-ignored --nocapture --test-threads=1
```

For Lean, use an already built project with a fixed toolchain. Compare five
separate `lake env lean` invocations with one `lake env env -0` capture and
five direct Lean invocations using that environment. Keep environment values
private. Compare exit codes and both output streams for every file.

## Shared A085053 apples-to-apples benchmark (2027-01-02)

Exact same workload: `n ∈ [60,000,000,000, 60,000,100,000)` (`100,000` integers), `K = 512`, deterministic 7-base Miller–Rabin, Apple M2 Max (12 CPU threads):

| Implementation | Command | Wall time | Throughput | Verification |
| --- | --- | ---: | ---: | --- |
| CPU 1 thread (`lts-worker bench`) | `lts-worker bench 60000000000 100000 512` | 1.281 s | 78,040 int/s | Exact `u128` Miller–Rabin (`0` candidates) |
| CPU 12 threads (`lts-worker bench`) | `lts-worker bench 60000000000 100000 512` | 0.174 s | 575,721 int/s | Matches 1-thread output identically |
| Metal GPU — before (64-step bit-loop, `batch=4096`) | `LTS_GPU_BATCH=4096 lts-gpu self-test 60000000000 100000` | 4.342 s | 23,031 int/s | `mismatches: 0` vs exact CPU |
| Metal GPU — before (64-step bit-loop, `batch=16384`) | `LTS_GPU_BATCH=16384 lts-gpu self-test 60000000000 100000` | — | failed | `Metal command failed` (macOS GPU watchdog timeout) |
| Metal GPU — after (Montgomery/`mulhi`, adaptive `<= 4096` chunking) | `lts-gpu bench 60000000000 100000 512` / `lts-gpu self-test 60000000000 100000` | 0.484 s | **206,739 int/s** | `mismatches: 0` vs exact CPU; `LTS_GPU_BATCH=16384` safely chunked (`<= 4096`) with no watchdog timeout |

Takeaways:
- Replacing the 64-step bit-loop `mulmod` in `gpu-rs/src/arithmetic.shader` with 64-bit Montgomery multiplication (`mont_mul` / `mont_pow`) backed by hardware 64×64→128-bit `mulhi` (Metal) / `mul_hi` (OpenCL) and O(1) Knuth 2-by-1 128-by-64 remainder raised Apple M2 Max Metal throughput from `23,031 int/s` to **`206,739 int/s`** (~**9.0× faster** than the previous GPU kernel, ~2.65× faster than 1 CPU core, and ~36% of 12-thread CPU throughput) while remaining **bit-exact** (`0` mismatches vs exact CPU).
- Adaptive Metal dispatch chunking (`AdaptiveBatch` in `gpu-rs/src/backend.rs`, capping dispatches at `<= 4096` and halving on overrun/error against an 80 ms frame budget) eliminates the previous `LTS_GPU_BATCH=16384` macOS GPU watchdog timeout.
- A000215 (Fermat numbers) remains deliberately absent from `gpu-rs` because `u64` screening does not apply to arbitrary-precision Fermat moduli.

## Cross-machine JSON benchmark runner (`benchmarks/run_bench.sh`)

To compare throughput reproducibly across hosts (macOS Metal, Linux OpenCL, and CPU-only workers), run `benchmarks/run_bench.sh` (Bash 3.2+ compatible). It executes `lts-worker bench --json` (1-thread and all-threads) and `lts-gpu bench` (when a GPU backend is available) on the exact same A085053 workload and aggregates host metadata and results into a single JSON document.

### Usage

```sh
# Default shared workload: start=100000000001, count=65536, k_max=512 (stdout)
./benchmarks/run_bench.sh

# Write report to a file with custom workload parameters
./benchmarks/run_bench.sh --start 100000000001 --count 65536 --k-max 512 --out runs/bench-$(uname -m).json

# Inspect resolved commands and host metadata without running benchmarks
./benchmarks/run_bench.sh --dry-run

# CPU-only run (skip GPU probing)
./benchmarks/run_bench.sh --no-gpu --out runs/bench-cpu.json
```

Supported flags:
- `--start <N>` (default `100000000001`): range start integer.
- `--count <N>` (default `65536`): number of integers to screen.
- `--k-max <N>` (default `512`): maximum odd `k` bound.
- `--out <PATH>`: write JSON report to `PATH` instead of stdout (parent directories are created automatically).
- `--dry-run`: emit the unified JSON document with `"dry_run": true`, host metadata, and planned commands without executing binaries.
- `--no-gpu`: skip `lts-gpu bench` even if a GPU binary/device is available.
- `--worker-bin <PATH>` / `--gpu-bin <PATH>` (or `LTS_WORKER_BIN` / `LTS_GPU_BIN`): override binary paths. Otherwise the script checks `./target/release`, `PATH`, `./target/debug`, and finally falls back to `cargo run --release`.

If `lts-gpu bench` fails because no GPU device/backend is present on the host, the script does not abort; it records `"status": "unavailable"` and the sanitized error reason under `results.gpu`.

### Unified JSON schema (`schema_version: 1`)

```json
{
  "schema_version": 1,
  "benchmark": "a085053",
  "dry_run": false,
  "host": {
    "os": "darwin",
    "arch": "arm64",
    "cpus": 12,
    "git_sha": "1450941de071ca7099b5f6b0a387f06dd7c2bbae",
    "timestamp_utc": "2027-01-02T06:40:10Z"
  },
  "workload": {
    "sequence": "A085053",
    "start": 100000000001,
    "count": 65536,
    "k_max": 512
  },
  "commands": {
    "cpu_single_thread": "./target/release/lts-worker bench --json --threads 1 --start 100000000001 --count 65536 --k-max 512",
    "cpu_all_threads": "./target/release/lts-worker bench --json --threads 12 --start 100000000001 --count 65536 --k-max 512",
    "gpu": "./target/release/lts-gpu bench 100000000001 65536 512"
  },
  "results": {
    "cpu_single_thread": {
      "status": "ok",
      "mode": "a085053_cpu",
      "threads": 1,
      "start": 100000000001,
      "count": 65536,
      "k_max": 512,
      "elapsed_ms": 840.1,
      "ints_per_sec": 78009.8,
      "candidates": []
    },
    "cpu_all_threads": {
      "status": "ok",
      "mode": "a085053_cpu",
      "threads": 12,
      "start": 100000000001,
      "count": 65536,
      "k_max": 512,
      "elapsed_ms": 114.2,
      "ints_per_sec": 573870.4,
      "candidates": []
    },
    "gpu": {
      "status": "ok",
      "event": "gpu_bench",
      "backend": "metal",
      "start": 100000000001,
      "count": 65536,
      "cap": 512,
      "batch_size": 4096,
      "requested_batch_size": 4096,
      "elapsed_ms": 317.0,
      "ints_per_sec": 206739.0,
      "candidates": 0
    }
  },
  "summary": {
    "cpu_1t_ints_per_sec": 78009.8,
    "cpu_all_ints_per_sec": 573870.4,
    "gpu_ints_per_sec": 206739.0,
    "cpu_mt_speedup_vs_1t": 7.3564,
    "gpu_speedup_vs_1t": 2.6502,
    "candidate_counts_match": true
  }
}
```

Field notes:
- `host`: portable environment fingerprint (`os`, `arch`, `cpus`, `git_sha`, `timestamp_utc`) with no hostnames, usernames, or secrets.
- `workload`: exact shared A085053 parameters passed to every runner (`start`, `count`, `k_max`).
- `results.<runner>.status`: one of `"ok"`, `"dry_run"`, `"skipped"`, or `"unavailable"` (with optional `"reason"`). When `"ok"`, the raw fields emitted by `lts-worker bench --json` or `lts-gpu bench` are embedded directly.
- `summary`: derived throughput numbers, speedup ratios against 1-thread CPU, and `candidate_counts_match` verifying 1-thread CPU, all-threads CPU, and GPU (when available) agree on candidate counts (`null` in `--dry-run` or pure-shell fallback mode without `python3`/`jq`).
