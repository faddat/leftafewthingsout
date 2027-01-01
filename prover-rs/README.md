# LTS prover (Rust)

Native replacement for `run_harness.py`, `scorer.py`, `report.py`, and
`audit_agy_arms.py`. Configuration JSON, queue JSONL, trial JSONL, and receipts TSV
retain their existing schemas.

```sh
cargo build --manifest-path lts_harness/prover-rs/Cargo.toml
lts_harness/prover-rs/target/debug/lts-prover run --config CONFIG --benchmark QUEUE
lts_harness/prover-rs/target/debug/lts-prover scorer --oma-dir OMA --out-dir OUTPUT
lts_harness/prover-rs/target/debug/lts-prover report --json
lts_harness/prover-rs/target/debug/lts-prover audit --manifest MANIFEST
lts_harness/prover-rs/target/debug/lts-prover catalog --oma-dir OMA
```

The `run` command retains `--limit`, `--offset`, `--run-id`, `--runs-dir`,
`--oma-dir` and opt-in `--live-submit`. API credentials come from environment
variables named by config, or ANTHROPIC_API_KEY, OPENAI_API_KEY and GEMINI_API_KEY.
Gemini authentication uses a header to avoid credentials in error URLs.

Statement fetching and live submissions use the migrated Rust `fetch_stmt` and
`check_and_submit` binaries. The runner searches the OMA directory, the sibling
`lts_harness/receipts-rs/target/{debug,release}` directories, then PATH. Override
with LTS_FETCH_STMT_BIN and LTS_CHECK_AND_SUBMIT_BIN. OMA_REPO is passed to helpers.
Dry checks still invoke the existing `tools/check.sh`. An existing proof at the
staging path is restored after checking rather than deleted.

`scorer` and `catalog` read the local OMA catalog and git tracked-file inventory;
they do not fetch remote data. Audit recognizes both legacy Python and native
Rust submission command spellings. Point rounding follows Python ties-to-even.
