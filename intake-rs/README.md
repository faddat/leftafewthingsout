# Rust intake and public nodes

Standalone Rust replacements for the five intake/public-node Python commands.

Build: `cargo build --release --manifest-path lts_harness/intake-rs/Cargo.toml`.

Binaries retain the original argument names:

- `live_watcher`: `--oma-dir`, `--receipts`, `--out-dir`, `--max-fetch`.
- `harvest_latest_commits`: `--oma-dir`, `--out-dir`, `--commits`.
- `harvest_fresh_mo_mse`: `--oma-dir`, `--out-dir`.
- `public_node_client`: `--endpoint`, `--handle`, `--payout`, `--provider`, `--model`, `--rounds`, `--info`, `--leaderboard`.
- `public_relay_verifier`: `--endpoint`, `--queue`, `--once`, `--interval`.

Queue filenames and JSON records remain compatible. Harvesting uses a bounded
24-thread pool, receipt/twin deduplication, statement caching, prefix screening,
and the original scoring formulas. Catalog loading includes compressed extra3,
curated utility, formalization and settled-elsewhere metadata. All harvesters
require an explicit HTTP 404 before treating a proof as open; network errors
are skipped. GitHub authentication uses GITHUB_TOKEN or the local gh token.

The public client stores only its hub registration in
`~/.config/leftafewthingsout/public_node.json` with mode 0600. Provider API keys
come from GEMINI_API_KEY, ANTHROPIC_API_KEY or OPENAI_API_KEY and are sent only
to the configured provider. OPENAI_BASE_URL supports compatible providers.

The relay reads IROH_COORDINATOR_SECRET or the existing coordinator_secret.txt.
Set LTS_REMOTE_CHECK to override the Rust verification executable; its default
is `lts_harness/receipts-rs/target/release/remote_check_and_submit`.
Verification has a 620-second deadline and settles rejected proofs with bounded
feedback. The relay performs site submission only through that coordinator
executable, preserving the original architecture.

Compilation was performed; network harvesting, LLM calls, relay submission and
tests were not run during this migration.

## Legacy watch tools

Three additional binaries replace the useful local tools formerly under `watch/`:

- `credit_audit --watch-dir PATH --repo PATH [--site URL] [--dry]` resolves
  adapted-proof attribution from the site's citation line, then falls back only
  to a dedicated initial proof commit's non-bot author. It preserves
  `prefiled/*.lean`, `pr_backlog.log`, and `credit_ok.txt` conventions. `--dry`
  prints corrections without editing proofs or writing the credit export.
- `site_live --watch-dir PATH --repo PATH [--site URL] [--key PATH] [--once]`
  polls the submission mode, checks local upstream prerequisites, signs the
  existing manifest format with ssh-keygen, and sends batches to `/api/submit`.
  It preserves `.site_live_heartbeat`, `site_live.log`, `site_live_done.txt`, and
  `site_receipts.tsv`, including shadow versus live receipt distinctions and
  permanent-duplicate handling. `--dry` lists eligible local proofs and exits
  without network requests, signing or filesystem writes. Handle/agent/model
  are configurable; defaults preserve the legacy provenance. Polling and
  retry/backoff behavior are bounded, including 58 sends per rolling hour.
- `rivals ID... --watch-dir PATH --repo PATH [--site URL] [--dry]` reads
  `pr_index.tsv`, incrementally exports `merge_times.json`, and reports
  prerequisite merge time and PROVED/NOT-MERGED/HELD/RIVAL/CLEAR status. It
  cross-checks pending site entries against GitHub PR state/files and warns
  when checks cannot be confirmed. `--dry` suppresses ref fetching and cache
  writes; read-only site/GitHub checks still run.

Watch defaults resolve to the repository's `watch` directory. Credit/site-live
checkout defaults resolve to `open-math-agents`; rivals defaults to the current
worktree. These programs were compiled only, never launched during migration.

### Submission opt-in and recovery

`site_live`, `public_node_client` and `public_relay_verifier` now default to
preview-only operation. Pass `--execute` explicitly for registration, paid LLM
calls, leases, queue synchronization, signing, submission or settlement.
`--dry` conflicts with `--execute`; it never signs or mutates remote state.
The public client's `--info` and `--leaderboard` remain read-only queries.

Site-live and relay hold exclusive local process locks. Before external work,
site-live persists `site_live_pending.json`; an uncertain send, unexpected mode
or unresolved rejection halts execution and leaves this journal. Reconcile
upstream receipts before removing it. Successful receipts and permanent
duplicates are persisted before clearing the journal.

Relay uses `--state-dir` (default `runs/public_relay`) with per-submission
intent/result journals. A failed settlement reuses the recorded result without
rerunning verification/submission. Interrupted, timed-out or failed checkers and
success without a receipt sequence require manual reconciliation. These
failures halt the relay instead of retrying potentially completed submissions.
Watchers and harvesters do not sign or submit. No Python runtime paths remain.

Relay receipt verification ignores checker stdout/stderr. It requires one new
local receipts.tsv row with live mode, receipt status, numeric sequence, and
exact proof path and SHA256. --receipts-dir overrides LTS_RECEIPTS_DIR/LTS_ROOT
and is passed to the positional-only checker through LTS_RECEIPTS_DIR; no
checker --execute argument is used. SKIP_ALREADY_RECEIPTED cannot earn new
public credit. Journals bind endpoint, path, hash and the archived receipt.
Settlement writes an intent before POST; uncertain responses require manual
ledger reconciliation instead of repeating a non-idempotent settlement. This
supersedes the earlier description of automatic settlement retries.

### Current credit policy (supersedes settlement behavior above)

The relay no longer calls `/public/settle`. A matching new live receipt is
archived locally with phase `awaiting_credit_evidence`, exact endpoint,
submission ID, proof path/hash, receipt row and sequence. It assigns no liquid
points. Queue revisits validate and skip matching pending records, so they do
not reverify, resubmit or settle them. Legacy `result_ready` journals migrate
into this state; already-settled journals are skipped, and ambiguous old
settlements still require reconciliation.

Keep the journal and receipt archive. Obtain authoritative upstream awarded
credit evidence tied to the receipt sequence, proof path/hash and credited
owner before any future credit settlement implementation is enabled. Submission
acceptance and queue estimates do not establish earned liquid points. The hub
may continue listing these items as queued; the local journal prevents replay.
