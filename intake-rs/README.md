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
