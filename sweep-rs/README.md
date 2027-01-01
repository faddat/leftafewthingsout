# Rust numerical and Lean sweep tools

Standalone crate porting `pari_z3_hunter.py`, `zero_token_lean_sweeper.py`,
`nvme_prime_engine.cpp`, `erdos64_sat_search.py`, and `erdos647_gpu_sieve.py`.
Build with `cargo build --release --manifest-path
lts_harness/sweep-rs/Cargo.toml`. No Python, C++, PARI/GP, or Z3 runtime is required.

## Binaries

* `pari-z3-hunter [LOG] [--once]` implements the original three searches directly
  in Rust: factorial square checks for Brocard-Ramanujan (`num-bigint` arithmetic
  and integer square root), a prime sieve and exact modular arithmetic for
  Wieferich/Mirimanoff, and the original bounded Fermat candidate enumeration.
  The Fermat candidate primality filter uses the established deterministic
  64-bit Miller-Rabin witness set instead of GP's probable-prime filter.
  Defaults preserve the original bounds: factorials through 50,000, primes
  through 200,000,000, and Fermat m=14..30, k=1..500,000. Smaller bounds can be
  selected with `--brocard-max`, `--prime-max`, `--fermat-max-m`, and
  `--fermat-max-k`; these options cannot expand the original search domain.
  The sieve needs about 12 MiB at its default cap; this binary uses one thread.
  The legacy script contained no Z3 or Wall-Sun-Sun implementation despite its
  names; neither is invented here. Default behavior repeats the searches with a
  five-second pause between rounds. The binary name and `GP_*` log tags remain
  for compatibility; no external GP process or script is used.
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
* `erdos64-sat-search` streams the original degree-exactly-three/no-4-cycle
  DIMACS encoding and invokes external `kissat` with the original 300-second
  timeout. Defaults remain n=50,52,54,56,58,60. `--vertices` selects even n in
  4..60, `--generate-only` skips the solver, and `--output-dir`, `--solver`, and
  `--timeout` configure execution. It parses standard multiline DIMACS models,
  independently validates degree and absence of 4-cycles, and saves JSON graphs.
  The Python higher-cycle checker was an unconditional false-returning stub:
  this port explicitly reports lengths 8/16/32 unchecked and never labels the
  resulting graph a counterexample. CNF generation can require substantial disk.
* `erdos647-gpu-sieve` ports the CPU divisor sieve, contiguous candidate checks,
  both original wheel progressions, and running-maximum/gap analysis. The source
  defined a CUDA kernel but never invoked it; this executable likewise uses CPU.
  Defaults are contiguous search through 10,000,000, wheel generation through
  100,000,000, and at most 1,000 wheel candidates. `--max-n`, `--wheel-limit`, and
  `--wheel-count` can reduce these bounds; `--primorial` selects the first wheel
  progression's modulus (default 720720). The original wheel phase indexed past
  its divisor table: this port sizes the table through the largest checked
  candidate minus one. Defaults can require approximately 382 MiB; the program
  reports the actual table size before allocating it. It computes the divisor
  table once and scans prefix maxima without duplicate arrays. Outputs remain
  numerical observations, not formal proofs or submissions.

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
