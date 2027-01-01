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
