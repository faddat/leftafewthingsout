# lts_harness — agent guide

LeftAFewThingsOut: Points-Per-Token Lean 4 theorem-proving swarm for lefttosolve.com.

Several agents work in this checkout at the same time (Codex migration sessions and the
ZCode Tauri session). Read this before deleting, moving or "archiving" anything.

## Layout

- `hub-rs/` — the hub (`iroh-cluster-hub`): public-node HTTP protocol, leases, settlement,
  SHA-256 hash-chained ledger, reached over the Iroh/dumbpipe tunnel. Replaced `iroh_cluster_hub.py`.
- `worker-rs/`, `gpu-rs/`, `sweep-rs/`, `fleet-rs/`, `intake-rs/`, `receipts-rs/`, `prover-rs/`,
  `visualizer/` — Rust workers and tooling.
- `tauri/` — the Tauri app (Android, iOS, macOS, Windows, Linux/Flatpak). See `tauri/AGENTS.md`.
- `configs/` — harness configs; `configs/aa/` is generated from the Artificial Analysis
  LLM leaderboard (one config per routable model).

## Protocol fee

**10% of every verified proof's liquid points (1000 bps) is credited to the coordinator
account `faddat` (`@faddat`); the contributor keeps 90%.** The default lives in
`hub-rs/src/main.rs` (`DEFAULT_FEE_BPS`) and is mirrored in `tauri/src-tauri/src/fees.rs`.
Do not reset it to 0% or 5%; `--fee-bps 0` is an explicit waiver only.

## Rules for every agent

- **Do not delete, move or archive files under `tauri/`.** They are the user-requested Tauri
  build, not legacy code. A Tauri webview needs HTML/JavaScript (`tauri/ui/`, plain ES modules,
  no npm) — those `.js` files are required source, not "TypeScript to migrate".
- Another agent may be editing the same file as you. Make small, targeted edits, re-read a
  file right before editing it, and never regenerate a whole file another agent touched.
- Keys stay on-device. Never log, print or commit Iroh tickets, node tokens, LLM keys or
  coordinator secrets.
