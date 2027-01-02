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
| Metal GPU (`lts-gpu self-test`, batch=4096) | `LTS_GPU_BATCH=4096 lts-gpu self-test 60000000000 100000` | 4.342 s | 23,031 int/s | `mismatches: 0` vs exact CPU |
| Metal GPU (`lts-gpu self-test`, batch=16384) | `LTS_GPU_BATCH=16384 lts-gpu self-test 60000000000 100000` | — | failed | `Metal command failed` (macOS GPU watchdog timeout) |

Takeaways:
- `lts-gpu` on Metal is **bit-exact** (`0` mismatches at `batch=4096`), but currently **3.6× slower than 1 CPU core** and **25× slower than 12 CPU threads** on Apple Silicon because `arithmetic.shader` uses a 64-step bit-loop `mulmod` instead of 64×64→128-bit `mulhi` hardware multiply.
- Do not set `LTS_GPU_BATCH=16384` on macOS Metal (hits GPU command timeout); keep `LTS_GPU_BATCH <= 4096`.
- A000215 (Fermat numbers) remains deliberately absent from `gpu-rs` because `u64` screening does not apply to arbitrary-precision Fermat moduli.
