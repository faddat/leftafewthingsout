# Offline Test Fixtures (`tests/fixtures/`)

This directory holds small, deterministic, zero-network fixtures consumed by workspace crates during offline `cargo test` runs. They let CI and local contributors verify queue ingestion, Lean proof pre-submission checks, and SHA-256 ledger hash-chain verification without live network access, Lean/Mathlib toolchains, or credentials.

## Fixture Inventory & Consumers

| Fixture | Format & Contents | Consuming Crate | Test Function | What Is Verified |
|---|---|---|---|---|
| `sample_queue.jsonl` | 2 JSONL problem rows: `fixture-prob-1` (`fixture_add_comm`, `46.0` pts) and `fixture-prob-2` (`fixture_mul_one`, `20.0` pts), both with `"source": "fixture"` and no forbidden tokens | `lts-intake` (`intake-rs/src/lib.rs`) | `offline_sample_queue_fixture_loads_and_validates` | JSONL loading (`read_jsonl`), ID validation and exclusion filters, theorem declaration and `sorry`/`admit`/`axiom` rejection, positive point totals, unique IDs, and lossless `write_jsonl` / `read_jsonl` round-trip |
| `sample_proof.lean` | Minimal Mathlib proof of `fixture_add_comm` (`Nat.add_comm a b`) with 0 `sorry`s and standard axioms only | `lts-receipts` (`receipts-rs/src/lib.rs`) | `offline_fixture_sample_proof_passes_pre_submission_checks` | Loading via `one()`, `pre_submission_check`, `validate_batch_size`, `build_submission_manifest` SHA-256 digest inclusion, `filter_open_items`, and fail-closed rejection of `sorry`, custom `axiom`, invalid path prefix, and short proofs |
| `sample_ledger.jsonl` | 1 genesis-linked JSONL settlement row (`seq: 1`, `problem_id: "fixture-prob-1"`, `node_id: "pub_fixture"`, `prev_hash: "genesis"`, `gross_points: 46.0`, `fee_bps: 1000`, `fee_points: 4.6`, `net_contributor_credit: 41.4`, and canonical 64-hex SHA-256 `entry_hash`) | `lafto-protocol` (`crates/lafto-protocol/src/storage.rs`) | `verify_real_repo_sample_ledger_fixture` | `verify_ledger_chain` row count (`1`) and `head_hash`, `fee_bps == 1000` (10% default to `@faddat`), `prev_hash == "genesis"`, and detection of tampered `prev_hash` or truncated JSONL lines |

> **Note:** `lts-artifact` (`artifact-rs`) also maintains its own crate-local golden fixtures under `artifact-rs/src/tests/fixtures/` for duplicate-detection and metadata export tests.

## Running Offline Fixture Tests

From the repository root (`lts_harness/`):

```bash
# Run the full root workspace offline test suite
cargo test --workspace --locked --offline

# Or run only the fixture-backed tests across the three consuming crates
cargo test --locked --offline -p lts-intake offline_sample_queue_fixture_loads_and_validates
cargo test --locked --offline -p lts-receipts offline_fixture_sample_proof_passes_pre_submission_checks
cargo test --locked --offline -p lafto-protocol verify_real_repo_sample_ledger_fixture
```

## Guidelines for Updating Fixtures

- **Keep fixtures deterministic and offline:** Never reference live URLs, timestamps that affect hashes, or external toolchains.
- **No secrets or credentials:** Never include API keys, bearer tokens, private keys, or Iroh tickets.
- **Preserve protocol invariants:** Ledger fixtures must retain valid `prev_hash` -> `entry_hash` SHA-256 chains and canonical `fee_bps: 1000` (10% fee split) accounting; Lean proof fixtures must stay free of `sorry`, `admit`, and custom `axiom` declarations.
- **Update consuming tests in lockstep:** Changing row counts, point values, or hashes in these files requires updating the corresponding assertions in `intake-rs`, `receipts-rs`, or `crates/lafto-protocol`.
