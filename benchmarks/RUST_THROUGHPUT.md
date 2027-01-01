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
