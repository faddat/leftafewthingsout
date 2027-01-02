# Swarm dashboard

Standalone Rust HTTP server with server-rendered HTML and SVG. From this directory:

```sh
cargo build --release
./target/release/swarm-visualizer --port 7430
```

Open `http://127.0.0.1:7430/`. The server binds only to loopback; `--port`
changes the port. Stop it with Ctrl-C. With dependencies already cached, add
`--offline` to the build command.

## Live updates, endpoints, and responsive UI

- **Live SSE updates (`GET /api/events`)**: In live mode, the UI connects via
  `EventSource("/api/events")` (`text/event-stream`) to stream real-time status
  and telemetry updates without full-page reloads (with a `<noscript>` fallback
  and 30-second periodic refresh). Use the pause/refresh controls or append
  `?live=0` to disable automatic SSE/reloads. `?period=week` selects weekly
  standings (default: all-time). Pausing the page does not stop workers or the
  server's public-feed refreshes.
- **JSON endpoints**:
  - `GET /api/status` — compact summary JSON containing the four status badge
    counts (`badges`), `dead_man_threshold_seconds` (`300`), and
    `dead_man_alert` (`active`, `stale_peers`).
  - `GET /api/telemetry` and `GET /api/state` — full dashboard telemetry JSON.
- **Responsive dark/light UI**: Mobile-responsive layout with automatic
  `@media (prefers-color-scheme: dark)` and `@media (prefers-color-scheme: light)`
  themes.
- **Four status badges**: Header badges track distinct counts for:
  1. **Active Workers** advancing cursors
  2. **Stale / Offline Peers**
  3. **Unverified Screening Candidates**
  4. **Verified Left to Solve Receipts**
- **Dead-man peer alert banner (`>300s`)**: Whenever any known peer's heartbeat
  age strictly exceeds `300` seconds, the assertive `DEAD-MAN PEER ALERT` banner
  (`#deadManBanner`, `role="alert"`) surfaces the silent peer(s) and their age.

## Paths and overrides

Use `LTS_HUB_PORT` for the local end of a private Iroh tunnel. It defaults
to 7420. For example, `LTS_HUB_PORT=7421 ./target/release/swarm-visualizer --port 7433`
reads the hub on 7421 and serves the dashboard on 7433. The public proof
gateway does not expose worker telemetry.

`SWARM_VIS_DIR` overrides the dashboard directory. It supplies `index.html`,
while its parent supplies the harness data directory. Keep the existing layout:

```text
last-math/
  lts_receipts/receipts.tsv
  lts_harness/
    LAB_NOTES.md
    runs/
      mac-worker/
      metal-worker/
      agy_v2_live_c2/arms_manifest.json
    visualizer/index.html
```

Without the override, paths use the crate directory recorded at build time.
The HTML template is read on each request, with an embedded fallback if the file
cannot be read. `HOME` selects the local worker transcript root under
`.gemini/antigravity-cli/brain`. `CARGO_HOME` is Cargo's optional build-cache
location; it does not change dashboard data paths.

The Iroh HTTP endpoint uses `http://127.0.0.1:<LTS_HUB_PORT>` (default `7420`).
The dashboard reads its health and public leaderboard and periodically sends a
Mac heartbeat while telemetry is requested. Public site standings/statistics are
fetched independently from `https://lefttosolve.com/` every 180 seconds.

## Reading the numbers

- **CPU busy** is measured across the whole host. **Load / cores** is a separate
  load-average ratio, not CPU utilization, and can exceed 100%.
- **GPU utilization** describes the whole device, including other applications.
  Linux **GPU process share** describes `lts-gpu` DRM engine time divided by wall
  time; multiple engines can sum above 100%. It is not device utilization.
- **Job activity** is inferred from recent, valid checkpoint writes. A fresh
  checkpoint does not establish that its process is still running. Stale progress
  may remain visible as historical progress; it is not a current utilization reading.
- **Unavailable** measurements remain null rather than becoming zero. CPU needs
  two samples; a polling gap over 75 seconds makes the next CPU reading unavailable.
  Remote samples and CPU/GPU process sampling windows also have a 75-second limit.
- **Stale public feeds** retain their last successful value after a fetch failure.
  Their fetch timestamp and stale label are independent of worker activity or hub
  connectivity. Local checkpoint/legacy-log freshness uses a 120-second window.

Telemetry is collected on demand and cached briefly. In-memory history contains
up to 120 requested Mac utilization samples and resets when the server restarts.
The dashboard reports local state and public data; it does not start jobs or submit
proofs. Checkpoint cursors and screening progress are not proof verification.

## Physical fleet inventory

Set `SWARM_EXPECTED_MACHINES=4` to show the count against a four-machine fleet.
The optional target includes the local signer and the hub. The `fleet` object
in /api/state keeps the raw peer ID count separately, combines the local
macOS hostname with the signer's dashboard name, and counts the Linux hub
once. Missing capacity is a count, without an inferred identity or utilization.
The signer uses local samples. Workers need a fresh heartbeat to count as online.
