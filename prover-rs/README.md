# LTS prover (Rust)

Native replacement for `run_harness.py`, `scorer.py`, `report.py`, and
`audit_agy_arms.py`. Configuration JSON, queue JSONL, trial JSONL, and receipts TSV
retain their existing schemas.

```sh
cargo build --manifest-path lts_harness/prover-rs/Cargo.toml
lts_harness/prover-rs/target/debug/lts-prover run --config CONFIG --benchmark QUEUE
lts_harness/prover-rs/target/debug/lts-prover scorer --oma-dir OMA --out-dir OUTPUT
lts_harness/prover-rs/target/debug/lts-prover report --json
lts_harness/prover-rs/target/debug/lts-prover pricing lts_harness/configs/aa
lts_harness/prover-rs/target/debug/lts-prover lint PROOF.lean [--json]
lts_harness/prover-rs/target/debug/lts-prover check-toolchain [--oma-dir OMA] [--pins PATH]
lts_harness/prover-rs/target/debug/lts-prover audit --manifest MANIFEST
lts_harness/prover-rs/target/debug/lts-prover catalog --oma-dir OMA
```

The `run` command retains `--limit`, `--offset`, `--run-id`, `--runs-dir`,
`--oma-dir` and opt-in `--live-submit`. API credentials come from environment
variables named by config, or ANTHROPIC_API_KEY, OPENAI_API_KEY and GEMINI_API_KEY.
Gemini authentication uses a header to avoid credentials in error URLs.

## Native static lint, toolchain check, structured events, and resource limits

- **Native Rust Lean 4 linter (`lts-prover lint FILE [--json]`)**: Pure-Rust
  static linter with zero Python/bash dependencies. Also runs automatically
  before invoking Lean compilation in `run`, rejecting forbidden constructs
  (`sorry`, `admit`, `axiom`, `native_decide`, `#eval`, `unsafe`,
  `implemented_by`) and structural/delimiter errors before spending compiler
  time. Pass `--json` for machine-readable diagnostics.
- **Toolchain verification (`lts-prover check-toolchain`)**: Validates the
  target Lean/Mathlib checkout (`--oma-dir`) against `configs/lean-toolchain.pins`
  (override with `--pins`) and prints a JSON report of observed
  `lean_toolchain`, `mathlib_rev`, and `formal_conjectures_rev`.
- **Structured JSONL telemetry (`events.jsonl`)**: Each run durably appends
  single-line `ProverEvent` JSON records to `events.jsonl` in the run directory
  (`timestamp`, `problem_id`, `model_slug`, `prompt_tokens`,
  `completion_tokens`, `cost_usd`, `lean_exit_code`, `axioms`, `latency_ms`) via
  synced append.
- **Unix `setrlimit` bounds on Lean subprocesses**: Verification child processes
  run in their own process group with `RLIMIT_AS` and `RLIMIT_CPU` enforced via
  `setrlimit`:
  - `LTS_LEAN_MAX_MEM_MIB` — virtual memory cap in MiB (default `16384`; set `0`
    to disable).
  - `LTS_LEAN_MAX_CPU_SEC` — CPU time cap in seconds (defaults to the configured
    verification timeout; set `0` to disable).

## Cost estimates

`pricing PATH` reads one config or a directory of JSON files offline. It lists
effective USD rates per million tokens for each main and triage model. It does
not check live provider prices. Prefer exact model keys for multi-model runs.

```json
{
  "model": "primary",
  "triage_model": "small",
  "pricing": {
    "primary": {"input": 2, "output": 6, "cache_read": 0.5},
    "small": {"input": 0.25, "output": 1}
  }
}
```

These example rates are illustrative. A flat `pricing` block applies only to
the configured model on its route. Explicit `triage_overrides.pricing` takes
precedence for triage. Omitted cache rates use the input rate. Built-in
estimates cover a limited set of exact model IDs on standard provider routes.
Generated AA configs with absent or all-zero input and output pricing are
treated as unpriced. A catalog estimate may differ from a provider's invoice.

If a billed stage has unknown pricing or incomplete token usage, its trial
has `est_usd: null`. Reports count `unpriced_trials` and leave total USD and
points per dollar undefined for incomplete runs. A zero total also leaves
points per dollar undefined. Historical trial estimates remain as recorded,
including any legacy zeros.

Statement fetching and live submissions use the migrated Rust `fetch_stmt` and
`check_and_submit` binaries. The runner searches the OMA directory, the sibling
`lts_harness/receipts-rs/target/{debug,release}` directories, then PATH. Override
with LTS_FETCH_STMT_BIN and LTS_CHECK_AND_SUBMIT_BIN. OMA_REPO is passed to helpers.
Dry checks still invoke the existing `tools/check.sh`. An existing proof at the
staging path is restored after checking rather than deleted.

`scorer` and `catalog` read the local OMA catalog and git tracked-file inventory;
they do not fetch remote data. Audit recognizes both legacy Python and native
Rust submission command spellings. Point rounding follows Python ties-to-even.

## Artificial Analysis catalog utility

`target/debug/build_aa_catalog` replaces the former Python catalog builder. It
emits `generated/aaCatalog.json` and `generated/AA_CATALOG.md` inside this crate,
and never rewrites or deletes existing `configs/aa` files. Provider definitions
are preserved in `data/aa_api_providers.json`.

Flags: `--refresh`, `--providers`, `--offline`, `--cache-dir PATH`,
`--provider-definitions PATH`, `--output PATH`, and `--report PATH`. The default
cache is `.cache/aa` inside this crate; point `--cache-dir` at an existing cache
to reuse it. Offline mode requires every requested cache entry and never makes
network requests. Provider-page requests run sequentially. The JSON catalog
retains the original model/provider/route schema, RSC extraction and table
fallback, exact/loose OpenRouter matching, and enterprise endpoint indicators.

## Reuse pipeline

`target/debug/reuse_pipeline` reads scout JSONL feeds and plans candidate reuse.
It defaults to an offline, read-only dry run: no claims, checker launches,
submissions or file writes. `--dry` explicitly selects the same behavior.

Live execution requires `--apply`. The live path claims one wiki reuse item at a
time, renews its lease, fetches its proof, stages it under the state directory,
and invokes the Rust `receipts-rs` `check_and_submit` helper with OMA_SUBMIT=site.
Only confirmed receipts or an already-receipted result are marked submitted.
Leases are released on every completed or failed operation. There is no desk
shell, GitHub, or pull-request fallback.

Options include `--clone DIR`, repeated `--feed FILE`, `--state-dir DIR`,
`--submit-bin FILE`, `--agent NAME`, `--timeout SECONDS`, and `--watch`.
`--max N` limits attempted candidates (default 2; zero means unlimited), including
failures, so a bounded run cannot silently become unbounded. Without `--watch`,
the process exits when the current feeds are exhausted. Existing `dry_checked`
ledger records do not prevent later real submission. Live mode retains the
pipeline TSV ledger, triage JSONL, status JSON, log and exclusive file lock.

Verification/credit distinction: current trials use `locally_verified` for dry
compiler success and `receipted` for a successful live helper call with an exact
path-and-SHA256 match in the durable receipt TSV. Neither proves leaderboard
credit: `liquid_points_earned` stays zero and `credit_verified` stays false;
`estimated_points_if_credited` carries the catalog estimate separately. Receipt
sequence numbers come from the matching TSV row, not unrelated batch output.
Reuse submissions also require an exact durable receipt match. Dry checks share
the receipt helper's compiler-slot and per-path locks; timeouts kill their
process group. Relative proof/helper paths are resolved before changing cwd.
