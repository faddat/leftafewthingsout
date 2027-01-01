# Rust receipt and verification tools

Build with `cargo build --release --manifest-path lts_harness/receipts-rs/Cargo.toml`.
The seven binaries in `target/release` replace the same-named Python entry points:

- `submit_files proofs/example.lean=/absolute/local/example.lean ...`
- `submit_all_local_to_lts`
- `submit_open_prs_to_lts`
- `fetch_stmt example example.R1.H1`
- `check_and_submit proofs/example.lean /absolute/local/example.lean`
- `remote_check_and_submit proofs/example.lean /absolute/local/example.lean`
- `flush_submit_queue proofs/example.lean /absolute/local/example.lean`

These are live commands. Submission binaries sign with `ssh-keygen`, POST only to
`https://lefttosolve.com/api/submit`, and archive responses and the original
8-column receipt TSV format. Nothing creates GitHub pull requests or invokes git.
Private keys remain external; set `OMA_SSH_KEY` or use `~/.ssh/id_ed25519`.
An accepted checker verdict is required before the check commands enqueue a file.
Direct submission commands, as in the originals, assume the caller has verified files.

Configuration:

| Variable | Default |
|---|---|
| `LTS_ROOT` | Workspace containing this crate at build time |
| `OMA_REPO` | `$LTS_ROOT/oma_live` |
| `LTS_RECEIPTS_DIR` | `$LTS_ROOT/lts_receipts` |
| `LTS_CACHE_REPO` | `$LTS_ROOT/work_agy` |
| `LTS_MAIN_DIR` | `$LTS_ROOT/ipfs_cid_audit/upstream_main` |
| `LTS_SOURCE_DIRS` | Original six proof/reduction source directories (colon separated override) |
| `LTS_PR_EXPORT_DIR` | `$LTS_RECEIPTS_DIR/pr_exports` |
| `LTS_REMOTE_HOST` | `onnig@192.168.18.214` |
| `LTS_KNOWN_HOSTS` | `$OMA_REPO/.onnig_known_hosts` |

Intentional migration differences:

- `fetch_stmt` reads the local working tree, then atomically copies from the local
  cache. No GitHub fetch fallback or git object verification runs. Populate these
  directories from a trusted source before checking.
- `submit_open_prs_to_lts` reads `open_prs_snapshot.json` and requires files exported
  at `$LTS_PR_EXPORT_DIR/<PR number>/<repository path>`. It neither refreshes the
  snapshot nor fetches GitHub references. Missing exports fail explicitly.
- Local verification preserves preexisting staged files, serializes matching paths,
  and retains the original two-slot / single-fallback locking. Remote verification
  uses six slots and requires an already trusted SSH host. It leaves uploaded remote
  files available for inspection. No automatic low-disk remote offload or artifact
  deletion is performed.
- Queue entries retain immutable proof copies, are deduplicated by path and content
  against receipts, and remain queued on transport failure. Responses are archived
  before receipt updates. Every request is paced under the original shared 65-second
  queue lock. A rejected path returns failure instead of claiming acceptance.
- Runtime dependencies are `ssh-keygen`, `ssh` for remote checking, and an existing
  `tools/check.sh` + Lean checkout. Remote checking also requires `timeout`.

Original scripts were copied to `/private/tmp/receipts-ref` for migration reference.
No live submissions or verifier runs are part of building this crate.

Storage and verifier hardening: successful receipt batches replace the TSV atomically
under the archive lock, with file and directory fsync. Each response first creates an
immutable `transactions/<timestamp>_<nonce>.json` containing response, signed manifest,
and per-file digest metadata for manual recovery if updating derived JSONL/TSV fails.
The separate files are not one filesystem transaction. Unknown/duplicate receipt paths
and tab/newline-bearing fields fail closed. Signing has a 60-second timeout; remote
verdict framing uses a fresh random marker and requires both delimiters. Local staging
rejects symlink targets and directories outside the checkout. Queue disappearance is
not success unless a matching content receipt exists.
