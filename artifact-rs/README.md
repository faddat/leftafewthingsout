# `lts-artifact` (`artifact-rs`)

Offline Rust audit tools for computing content identifiers, verifying byte/SHA-256 identity, and emitting schema-versioned (`lts-artifact/v1`) TSV, CSV, Markdown, and JSON reports from local artifact snapshots.

Contains no HTTP client, GitHub credentials, git commands, publishing, pinning, or background tasks.

## Build

From `lts_harness/`:

```sh
cargo build --release --offline -p lts-artifact
```

## Binaries & CLI Flags

All four binaries require an explicit `--input` path to avoid accidental processing of private data:

```sh
run_ipfs_cid_audit --input metadata.json --exports /local/pr_exports --out /local/report [--author faddat]
audit_cross_pr_cids --input metadata.json --exports /local/pr_exports --out /local/report [--author faddat]
repo_wide_exact_cid_audit --input all_prs.jsonl --exports /local/pr_exports --out /local/report [--author faddat]
make_exact_md --input /local/report/cross_pr_matching_cids.tsv --out /local/report
```

| Flag | Default | Description |
| --- | --- | --- |
| `--input PATH` | *(required)* | Metadata JSON/JSONL file (or `cross_pr_matching_cids.tsv` for `make_exact_md`). |
| `--exports DIR` | `pr_exports` | Root directory for `<number>/<path>` exported artifact bytes. |
| `--out DIR` | `artifact-report` | Destination directory for generated reports. |
| `--author LOGIN` | `faddat` | Reference author login. Historical TSV columns and output filenames retain `faddat` for compatibility. |
| `-h`, `--help` | — | Print usage summary and exit. |

### Metadata Input Format

Input is a JSON array or newline-delimited JSONL. Each record needs:

- `number`, `author` (string or `{"login": "..."}`), `createdAt` (canonical UTC ISO timestamp), `state` (or legacy abbreviated keys `n`, `t`, `a`, `c`, `s`);
- `path`, `paths`, or a standard `proof: id` / `reduction: id` / `statement: id` title;
- optional `local_file` (relative to the metadata file or absolute) overriding `--exports/<number>/<path>`;
- optional `source` for per-author CID tables.

Repeated `(number, path)` records are deduplicated. Missing files or missing authors fail explicitly rather than silently weakening coverage.

## Features

- **Schema v1 (`lts-artifact/v1`) auditing & round-trip validation**: `AuditTable` and `src/schema.rs` emit and validate schema-versioned reports across TSV, CSV, Markdown, and JSON (`read_*_audit`, `write_*_audit`, `validate_*_round_trip`, `read_tsv_audit_compat`, `validate_schema_version`, `validate_audit_table`) for built-in report kinds:
  - `author_cids` (`faddat_cids.tsv`, `others_cids.tsv`)
  - `matching_cids` (`matching_cids.tsv`, `matching_cids_report.md`, `matching_cids.json`)
  - `cross_pr_matching_cids` (`cross_pr_matching_cids.tsv`, `.md`, `.json`)
  - `repo_wide_exact_matches` & `repo_wide_summary` (`all_exact_matching_cids.tsv`, `.json`, `all_exact_matching_cids_by_second_submitter.md`)
  - `exact_matching_markdown` (`exact_matching_cids.md`, `.json`)
- **SHA-256 checksums, CIDv1, and Git blob OIDs**:
  - In-memory and file SHA-256 computation, comparison, and hex digest verification (`sha256_hex`, `sha256_file`, `compare_sha256_bytes`, `compare_sha256_files`, `verify_file_sha256`).
  - Offline CIDv1 raw-leaf SHA-256 identifiers (`compute_cidv1`) computed directly in Rust for files up to 262,144 bytes; larger files delegate to offline `ipfs --offline add --only-hash --cid-version=1 --raw-leaves -Q`.
  - Standard Git blob SHA-1 OIDs (`git_blob_oid`) for interoperability.
- **Lean source normalization**: Strips nested `/- ... -/` block comments and `--` line comments while preserving quoted string literals (including trailing-backslash edge cases), then collapses whitespace. Heuristic only; not a Lean parser and does not establish semantic equivalence.

## Environment Variables

| Variable | Default | Description |
| --- | --- | --- |
| `LTS_IPFS_BIN` | `ipfs` | Path/name of the offline `ipfs` binary used only for artifacts larger than 262,144 bytes. |
| `IPFS_PATH` | *(system default)* | Existing initialized local IPFS repository path required by offline `ipfs` when hashing files > 262,144 bytes. |

## Safety & Scope Guarantees

- `#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]` enforced across `src/lib.rs` and all four binaries.
- Strictly offline: no network I/O, no IPFS daemon/publishing/pinning, no GitHub refreshes, and no author inference.
- Exact report matches require full byte equality in addition to matching identifiers.
- Reports describe only the supplied local snapshot; matching bytes and timestamps do not establish authorship, derivation, or misconduct.

## Testing

Run the 9 golden offline tests from `lts_harness/`:

```sh
cargo test --offline -p lts-artifact
```

The test suite covers known SHA-256/CIDv1/Git-blob vectors, SHA-256 file comparison and verification, Lean normalization edge cases, problem ID/path inference, `lts-artifact/v1` TSV/CSV/Markdown/JSON round-trip and schema rejection checks, abbreviated JSONL keys, error handling on missing files, and end-to-end golden fixtures under `src/tests/fixtures/`.
