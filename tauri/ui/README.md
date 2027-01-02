# Embedded fallback page

The application opens `lts://localhost/status` (`http://lts.localhost/status` on Windows and
Android), rendered by Rust in `src-tauri/src/ui.rs` behind the dispatcher in
`src-tauri/src/dashboard.rs`. `index.html` here is only the embedded fallback link that
`frontendDist` points at, so the app builds with no npm, no bundler and no JavaScript.

The pages cover: status and start/stop of the contribution (CPU hunter, GPU lane, LLM prover
lanes), connected accounts with 1-tap OAuth PKCE and API keys for every Artificial Analysis
leaderboard model, the leaderboard browser, the Iroh mesh (connect by ticket or invite, host a
gateway), the hub (register as a public node, economics, leaderboard, coordinator fee total),
the activity log and the fee table. Workload startup is explicit: opening the app or any page
never starts a search; Start and Remove are form submissions. See `../README.md`.

Build from the workspace with `cargo build -p leftafewthingsout-app`.
Compilation alone does not validate WebView rendering or hardware execution.
