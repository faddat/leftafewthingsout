# Rust numerical and Lean sweep tools

Standalone crate porting `pari_z3_hunter.py`, `zero_token_lean_sweeper.py`, and
`nvme_prime_engine.cpp`. Build with `cargo build --release --manifest-path
lts_harness/sweep-rs/Cargo.toml`. No Python or C++ runtime is required.

## Binaries

* `pari-z3-hunter [LOG] [--once] [--gp PATH] [--stack 2G]` runs the original three
  PARI/GP programs in sequence. It needs `gp` installed. The legacy script contained
  no Z3 or Wall-Sun-Sun implementation despite its names; neither is invented here.
  Default behavior repeats the programs with a five-second pause between rounds.
* `zero-token-lean-sweeper --fc-dir DIR --stmts-dir DIR --queue FILE` accepts the
  original directory, worker, batch, line-limit and index options. It requires
  `lake` and the existing Lean project with its dependency cache. Batches have a
  180-second timeout; standalone candidates have 90 seconds. Unix timeout kills
  the process group so Lean children are stopped too. Default is two workers.
  Candidate files compile independently, but still require the repository's
  `tools/check.sh` axiom/statement checks. Logs therefore say
  `ZERO_TOKEN_CANDIDATE` and `total_candidates`, not accepted solves. This tool
  never submits proofs or claims leaderboard credit.
* `nvme-prime-engine [FILE] [THREADS] [--bytes N] [--sieve-only]` builds an odd-only
  file-backed segmented sieve, then performs the two searches actually implemented
  by the C++ source: A155904 and A077028. Defaults are a 16 GiB file and four
  workers. `--a155904-start` and `--a077028-start` override the original start
  positions. `--bytes` supports smaller explicitly bounded runs, up to 16 GiB.

The NVMe engine locks its file with a `.lock` sidecar; a crash leaves a stale lock
that must only be removed after confirming the old process has stopped. Readiness
requires a matching file length and versioned `.ready` contents, written after a
synchronous data flush. Legacy empty markers trigger rebuilding. Do not mutate,
truncate, or run an old non-locking writer against an active mapped file. Mapping
does not guarantee a memory limit: page cache, storage pressure, and computation
cost still need operational budgeting. Numeric `HIT_CONFIRMED` lines retain the
legacy format and are computational witnesses, not accepted Lean proofs or points.

No binary auto-launches other workers, contacts the hub, leases disjoint work,
uses LLM credentials, or submits results. Resource configuration and process
launching remain explicit operator actions.

Validation for this port is compilation only; no sweeps or tests have been run.
