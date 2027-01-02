# `lts-intake` (`intake-rs`)

Standalone Rust intake, catalog/quarantine, public-node, relay-verification, and legacy `watch/` binaries. No Python runtime paths remain.

## Build

From `lts_harness/`:

```sh
cargo build --release --offline -p lts-intake
```

## Binaries & CLI Flags

### Harvesters & Watchers (read-only / local queue output)

- `live_watcher`: `--oma-dir PATH`, `--receipts PATH`, `--out-dir PATH`, `--max-fetch N` (default `300`), `--commits N`
- `harvest_latest_commits`: `--oma-dir PATH`, `--out-dir PATH`, `--receipts PATH`, `--commits N` (default `15`), `--max-fetch N`
- `harvest_fresh_mo_mse`: `--oma-dir PATH`, `--out-dir PATH`, `--receipts PATH`, `--commits N`, `--max-fetch N`

Harvesters use a bounded 24-thread Rayon pool, receipt/twin deduplication, statement caching, prefix screening, and require an explicit HTTP `404` before treating a proof as open.

### Public Node & Relay

- `public_node_client`: `--endpoint URL` (default `http://127.0.0.1:7420`), `--handle NAME`, `--payout ADDR`, `--provider gemini|anthropic|openai`, `--model NAME`, `--rounds N`, `--info`, `--leaderboard`, `--dry`, `--execute`
- `public_relay_verifier`: `--endpoint URL` (default `http://127.0.0.1:7420`), `--queue PATH`, `--once`, `--interval SECS` (default `20`), `--state-dir PATH` (default `runs/public_relay`), `--receipts-dir PATH`, `--dry`, `--execute`

### Legacy Watch Tools

- `credit_audit`: `--watch-dir PATH`, `--repo PATH`, `--site URL`, `--dry`
- `site_live`: `--watch-dir PATH`, `--repo PATH`, `--site URL`, `--handle NAME`, `--agent NAME`, `--model NAME`, `--key PATH`, `--once`, `--poll SECS`, `--dry`, `--execute`
- `rivals ID...`: `--watch-dir PATH`, `--repo PATH`, `--site URL`, `--handle NAME`, `--dry`

## Core Features

### Model Catalog Schema & Parity Validation (`src/catalog.rs`)

- `validate_model_catalog`: validates `aaCatalog.json` structure, deduplicates model slugs, checks route providers/`apiModelId`/`idSource` invariants, and collects structured issues.
- `validate_aa_config_entry`: validates individual generated harness configs (`configs/aa/*.json`) for required fields (`name`, `aa_slug`, `provider`, `model`, `api_key_env`), valid slug syntax, and positive integer limits.
- `check_aa_catalog_parity` & `check_repo_aa_parity`: cross-checks `configs/aa/*.json` against `tauri/src/data/aaCatalog.json` to detect schema drift, duplicate config names, orphan config slugs (missing from `aaCatalog.json`), and missing configs for routable catalog models.
- Problem catalog loading also merges compressed `extra3`, curated `utility.json`, `twins.json`, formalization, and settled-elsewhere metadata.

### Dead-Letter Quarantine (`src/dead_letter.rs`)

Harvesters classify failures via `IntakeFailure` and `FailureDisposition` into two buckets managed by `QuarantineStore`:

- **`Transient`** (retryable, never permanently quarantined): HTTP `408`, `425`, `429`, `5xx`, `401`/`403`, rate-limit messages, transport/timeout I/O errors, and malformed/truncated upstream payloads.
- **`Permanent`** (deduplicated and persisted to `<out-dir>/queues/dead_letter.jsonl`): HTTP `400`, `404`, `410`, `422`, `451`, excluded or invalid problem IDs, already-closed problems, and invalid Lean statements (empty, > 12,000 chars, missing `theorem main`, or containing forbidden `sorry`/`admit`/`axiom` before `theorem main`).

### Submission Opt-In, Journals & Credit Policy

- `site_live`, `public_node_client`, and `public_relay_verifier` default to **preview-only** mode. Pass `--execute` explicitly for registration, paid LLM calls, leases, signing, submission, or queue synchronization. `--dry` conflicts with `--execute`. `--info` and `--leaderboard` remain read-only.
- `site_live` and `public_relay_verifier` hold exclusive local file locks (`fs2`) and persist durable journals (`site_live_pending.json`, per-submission `<state-dir>/<submission_id>.json`) before external side effects. Uncertain sends, timed-out checkers (620-second deadline), or missing receipt sequences halt execution for manual reconciliation instead of retrying blindly.
- **Credit policy**: `public_relay_verifier` does **not** call `/public/settle`. Matching live receipts (verified against a new local `receipts.tsv` row with live mode, receipt status, numeric sequence, exact proof path, and SHA-256) are archived locally with phase `awaiting_credit_evidence` and assign no liquid points. Queue revisits validate and skip already-archived records; legacy `result_ready` journals migrate into `awaiting_credit_evidence`.

## Environment Variables

| Variable | Used by | Description |
| --- | --- | --- |
| `GITHUB_TOKEN` | Harvesters | GitHub API token (falls back to local `gh auth token`). |
| `GEMINI_API_KEY`, `ANTHROPIC_API_KEY`, `OPENAI_API_KEY` | `public_node_client` | Provider API key sent only to the configured provider. |
| `OPENAI_BASE_URL` | `public_node_client` | Base URL override for OpenAI-compatible endpoints (default `https://api.openai.com/v1`). |
| `IROH_COORDINATOR_SECRET` | `public_relay_verifier` | Coordinator shared secret (falls back to `coordinator_secret.txt`). |
| `LTS_REMOTE_CHECK` | `public_relay_verifier` | Override path to verification/submission executable (default `lts_harness/receipts-rs/target/release/remote_check_and_submit`). |
| `LTS_RECEIPTS_DIR`, `LTS_ROOT` | `public_relay_verifier` | Receipts directory resolution (overridden by `--receipts-dir`; forwarded to the checker via `LTS_RECEIPTS_DIR`). |
| `OMA_SSH_KEY` | `site_live` | SSH signing key override (overridden by `--key`; default `$HOME/.ssh/id_ed25519`). |
| `HOME` | `public_node_client`, `public_relay_verifier`, `site_live` | Locates `~/.config/leftafewthingsout/public_node.json` (mode `0600`), fallback secret, and default SSH key. |

## Safety Guarantees

- `#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]` enforced on `public_node_client`, `public_relay_verifier`, `site_live`, `credit_audit`, and `rivals`.
- Hub registration credentials in `~/.config/leftafewthingsout/public_node.json` are created with mode `0600`.
- `site_live` enforces bounded polling/backoff and a 58 sends/hour rolling cap; `public_relay_verifier` ignores checker stdout/stderr and requires exact local `receipts.tsv` path + SHA-256 verification.
- Harvesters and watchers never sign or submit proofs.

## Testing

Run the offline test suite (18 unit tests passing on `main`, no network required) from `lts_harness/`:

```sh
cargo test --offline -p lts-intake
```

Covers problem ID/exclusion validation, JSONL resilience, queue filtering/scoring, exclusive locking and durable JSON writes, model catalog schema & `configs/aa/` vs `aaCatalog.json` parity checks, offline problem catalog scoring, and `queues/dead_letter.jsonl` `Transient` vs `Permanent` quarantine behavior.
