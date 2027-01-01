# Iroh cluster hub (Rust)

Standalone replacement for `iroh_cluster_hub.py`. It serves the private worker and public contributor HTTP protocols, including telemetry, disjoint work ranges, contributor authentication, problem leases, submission records, settlement, and the SHA-256 credit ledger.

```sh
cargo build --release --manifest-path lts_harness/hub-rs/Cargo.toml
lts_harness/hub-rs/target/release/iroh-cluster-hub --bind 127.0.0.1 --port 7420 --fee-bps 0
```

Configuration retains `IROH_HUB_DATA_DIR` (default `$HOME/oma_work`), `IROH_COORDINATOR_SECRET`, and `IROH_COORDINATOR_SECRET_FILE` (default `$HOME/.config/leftafewthingsout/coordinator_secret.txt`). Existing JSON and JSONL state files are loaded directly. Secrets generated locally use mode 0600. The default bind remains loopback for the dumbpipe/Iroh tunnel.

Endpoints: `GET /health`, `/hits`, `/public/info`, `/public/leaderboard`, `/public/ledger`, `/public/submissions`, `/public/node/{id}`; `POST /heartbeat`, `/work/lease`, `/hit`, `/public/register`, `/public/lease`, `/public/submit`, `/public/settle`, `/public/queue/sync`; and CORS `OPTIONS`.

As in the original service, public problem leases and private heartbeats are in memory; queue, nodes, cursor positions, submissions, and ledger persist. Submission queues contain candidates awaiting the separate coordinator's Lean verification; this hub does not verify or relay proofs itself. Existing settlement behavior is retained, including appending a ledger event for each settlement request.

Request bodies are capped at 2 MB, and malformed or non-object JSON receives a 400 response. Coordinator-only code access and settlement/queue endpoints retain their header authentication. Public authentication accepts a body token or Bearer token.
