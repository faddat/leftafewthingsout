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

## Batch limits, toolchain pins, retry policy, and dead-letter quarantine

- **Hard batch ceiling (`MAX_SUBMIT_BATCH = 200`)**: Every submission batch is
  capped at `200` files (`validate_batch_size` rejects larger requests, and
  batch submitters chunk to `<= 200`).
- **Toolchain pinning (`configs/lean-toolchain.pins`)**: Loads and validates
  pinned `LEAN_TOOLCHAIN`, `MATHLIB_REV`, `FORMAL_CONJECTURES_REV`, and optional
  `MAX_SUBMIT_BATCH` (`1..=200`, defaulting to `200`) from
  `configs/lean-toolchain.pins`.
- **Exponential backoff with jitter**: Transient HTTP/transport errors retry via
  `RetryPolicy` using exponential backoff capped at `max_delay` with randomized
  jitter (defaults: 4 attempts, `2s` base / `60s` max for single calls; `60s`
  base / `300s` max for paced batch queues). Permanent client/math rejections do
  not retry.
- **Dead-letter quarantine (`submit_queue_quarantine/`)**: Failed queue items
  are moved out of the active queue into separate buckets under
  `$OMA_REPO/submit_queue_quarantine/` so permanent proof errors never block or
  re-submit alongside transient outages:
  - `math_rejected/` — permanent mathematical/checker/site rejections.
  - `transient_infra/` — items whose transient HTTP/network retries were
    exhausted.

Storage and verifier hardening: successful receipt batches replace the TSV atomically
under the archive lock, with file and directory fsync. Each response first creates an
immutable `transactions/<timestamp>_<nonce>.json` containing response, signed manifest,
and per-file digest metadata for manual recovery if updating derived JSONL/TSV fails.
The separate files are not one filesystem transaction. Unknown/duplicate receipt paths
and tab/newline-bearing fields fail closed. Signing has a 60-second timeout; remote
verdict framing uses a fresh random marker and requires both delimiters. Local staging
rejects symlink targets and directories outside the checkout. Queue disappearance is
not success unless a matching content receipt exists.

## Recovering an interrupted submission

There is currently **no Rust recovery-write, journal replay, receipt lookup, dry-run submit,
queue-list, or queue-cancel command** in this crate. `--help` is informational, but
`submit_files`, both batch submitters, `flush_submit_queue`, and both check helpers
can contact the site. In particular, `flush_submit_queue` is a live sender, not a
repair tool. The read-only `receipt_integrity_audit` described below compares local
evidence; it cannot establish remote outcomes or repair records. Do not use a live
helper to discover whether an earlier request landed.

The local write order after receiving a response is:

1. Persist `transactions/<timestamp>_<nonce>.json` under `.archive.lock`.
2. Replace `raw_responses.jsonl` with its previous contents plus that response.
3. Validate receipt paths and fields, then atomically replace `receipts.tsv` with
   all rows for the response (creating its header first if necessary).
4. The queue caller removes acknowledged tickets, including explicitly rejected
   tickets. Proof snapshots are retained.

A transaction can therefore exist without a TSV row. It can also record an HTTP
error, an unsuccessful response, or a response rejected by local validation; its
existence alone does not prove acceptance. Conversely, a request can reach the site
before the client receives or persists any response. No transaction file does not
prove that no submission occurred. A timestamp in `oma_live_last_post.ts` indicates
an attempt was about to start, not that a receipt was issued.

For a concrete recovery:

1. Pause every producer and queue consumer using the same checkout/receipt directory,
   including independent batch submitters. Wait for in-flight helpers to finish or
   reconcile their outcome. Do not delete lock files: removing a pathname does not
   release an existing process's lock. The queued sender holds the submission lock
   before acquiring the archive lock; any future repair utility must use that order.
   Manual editing is appropriate only after all writers are stopped.
2. Make private copies of `transactions/`, `raw_responses.jsonl`, `receipts.tsv`, and
   `$OMA_REPO/submit_queue/` outside the repository. Keep the originals for evidence;
   these contain submission metadata and signed manifests. Never copy private keys.
3. Inspect the relevant transaction as JSON. Match its nonce to the manifest and its
   `files[].path` and `files[].sha256` to the exact queued artifact. A transaction
   retains digests and PR numbers, not artifact contents. Use the queue proof snapshot
   or preserved original bytes; do not substitute a later edited proof. A signed
   manifest describes the request, not an independently authenticated site response.
4. Recover receipt rows only from a well-formed `code: 200`, `response.ok: true`
   transaction whose response paths are unique, valid repository paths, and present
   in `files`. Preserve `response.mode` exactly. Treat a non-live mode as non-live;
   never convert it to live credit. An absent path, conflicting sequence, malformed
   field, or missing response needs separate reconciliation rather than an invented
   receipt. Reject embedded tabs/newlines in every TSV field.
5. Build missing TSV rows using the table below. Compare complete rows against the
   existing ledger before adding them; do not duplicate a previously written batch.
   Preserve unrelated and rejected rows. Review a new file, then replace the ledger
   atomically on the same filesystem, retaining the backup. The current Rust binaries
   cannot perform this offline repair; an operator must use an appropriate editor or
   separately reviewed repair utility. Do not rerun a sender as a substitute.
6. Reconcile queue tickets by **both repository path and SHA-256**, not filename or
   PR number alone. Move only tickets whose exact content has a confirmed terminal
   outcome to a private reconciliation archive. Preserve proof copies. Keep rejected
   tickets/evidence separate from accepted receipts; an explicit rejection is not a
   successful proof submission. Leave unresolved tickets quarantined outside the
   active queue so another sender cannot accidentally retry them. Existing queued
   tickets are not rechecked against the ledger when a different caller drains them.
7. If the transaction is missing or ambiguous, use an authorized site receipt lookup
   or maintainer reconciliation outside these tools before deciding whether to retry.
   Record that outcome and the exact path/digest/sequence. Resume writers only after
   ledger and queue agree. Local receipt recovery does not establish leaderboard
   credit or trigger downstream public-credit reporting automatically.

| TSV column | Source |
|---|---|
| `timestamp` | transaction `ts` |
| `submission_id` | `response.submission` |
| `mode` | `response.mode`, unchanged |
| `pr_number` | matching `files[].pr` |
| `path` | response entry `path`, matched to `files[].path` |
| `sha256` | matching `files[].sha256` |
| `status` | `receipt` for `response.receipts[]`; exact `reason` for `response.rejected[]` |
| `receipt_seq` | `seq` for a receipt; `receipt` for a rejected entry |

For acceptance tracking, only `receipt`, `already_received`, and
`identical_to_an_earlier_receipt` are recognized by the local helper. A usable public
receipt additionally needs live mode and a numeric sequence; a blank sequence must
not be fabricated. If rebuilding JSONL as well, copy the transaction response,
manifest, signature, timestamp, and HTTP code unchanged, taking `submission` and
`mode` from the response. TSV and JSONL remain derived views of preserved evidence;
repairing one does not make the multi-file update transactional.

## Read-only offline integrity audit

An additional standalone Rust binary inspects local recovery evidence without calling
any signing/submission code:

```
receipt_integrity_audit --receipts-dir /private/recovery/receipts --queue-dir /private/recovery/queue
```

Both directories must already exist and must be explicitly selected. It prints a
JSON report to stdout and creates no files or locks, makes no network requests, and
runs no subprocesses. Use a stable private copy or stop writers first; this is not a
transactional snapshot. The command was compiled, not run against live data.

It checks transaction JSON structure, manifest/path/digest agreement, duplicate or
unknown response paths, numeric acceptance sequences, exact transaction-to-ledger
rows, malformed/duplicate ledger rows, conflicting receipt sequences, and queued
artifact byte digests against local terminal records. Queue items with recorded
outcomes are flagged for manual reconciliation. Ledger rows without transactions
are notices because pre-migration records may legitimately have no journal. A queued
artifact without evidence is explicitly unresolved, not declared safe to retry.

Queue proof paths must be absolute and resolve inside the supplied queue directory.
Artifacts outside it are not read. When auditing a copy whose tickets still reference
the original queue, rewrite **only the copied ticket paths** to the corresponding
copied proof snapshots after checking the mapping; otherwise the audit reports them
as invalid. Preserve the untouched original evidence. Relative paths also report an
ambiguity instead of depending on the audit process's working directory.

Exit codes: `0` means no detected issues in the supplied evidence, `2` means the JSON
report contains issues, and `1` means arguments or required input access failed.
Notices can remain with exit `0`. Missing local evidence does not prove no remote POST
occurred. The audit does not authenticate signatures or responses, query the site,
verify leaderboard credit, inspect `raw_responses.jsonl`, repair anything, remove
queue tickets, or replay transactions. All repair/reconciliation steps above remain
manual; there is still no offline replay or repair command.
