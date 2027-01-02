# LeftAFewThingsOut

Rust workers share numerical searches through an Iroh hub. The local dashboard separates site credit, receipts and computational progress.

## Join as a public node

Ask the [public gateway operator](public-iroh-rs/README.md) for a fresh
`join.txt` invite or `public.ticket`. Public nodes contribute proof attempts
using their own model accounts. You don't need SSH or a private fleet ticket.

**In the app**, paste the invite on the Iroh page and connect. On the Hub
page, check the queue and current fee, then register your handle once.
Configure your model provider locally and start proof work explicitly.
Connecting alone doesn't start paid requests.

**From a terminal**, save the operator's raw `public.ticket` outside the
checkout. With dumbpipe 0.40.4 installed, run this in the ticket directory
and leave the tunnel open.

```sh
dumbpipe connect-tcp --addr 127.0.0.1:17420 "$(cat public.ticket)"
```

Wait for the listener to start. In another terminal, check that health
reports `"scope":"public"` and review `economics` and `public_queue_depth`.

```sh
HUB=http://127.0.0.1:17420
curl -fsS "$HUB/health"
curl -fsS "$HUB/public/info"
```

For a new API client only, replace `your_handle` and register once. This
saves credentials privately and refuses to overwrite an existing file.

```sh
(
  umask 077
  set -C
  mkdir -p "$HOME/.config/leftafewthingsout" &&
  curl -fsS -H 'Content-Type: application/json' -d '{"handle":"your_handle"}' \
    "$HUB/public/register" > "$HOME/.config/leftafewthingsout/public-node.json"
)
```

Keep `node_token` private. Your client sends it with `node_id` in the JSON
body of `POST /public/lease` and `POST /public/submit`. Check progress with
`GET /public/node/<node_id>`. Keep provider keys on your device. The public
gateway excludes numerical worker leases, private telemetry and machine control.

## Sustained private worker utilization

For the CPU lease command below, set `LTS_AUTOTUNE=1` on Linux or
`LTS_MAC_ADAPTIVE=1` on macOS. Both aim for 99.9% host CPU use within
the thread ceiling. Linux rolls back probes that don't improve throughput
enough. Check `governor.json` in the Linux worker's state directory for the
latest action. GPU dispatches yield up to 1 ms per 999 ms of compute, capped
at 10 ms. Pressure checks, checkpointing and available work affect actual
utilization. RAM use follows the working set and leaves recovery headroom.

## Start the dashboard

Run these commands from the repository root. The default dashboard is loopback only.

```sh
cargo run --release --manifest-path visualizer/Cargo.toml -- --port 7431
```

Open [the dashboard](http://127.0.0.1:7431/). The public standings and site statistics refresh independently of local telemetry. A stale feed or a missing sensor can leave gaps.

## Join a private worker

With dumbpipe installed and a private hub ticket in ~/.config/leftafewthingsout/hub_ticket.txt, run each command in a separate terminal. Skip the first command if the hub tunnel already listens on port 7420.

```sh
cargo run --release --manifest-path fleet-rs/Cargo.toml -- hub
LTS_PEER=private-worker-01 LTS_HEARTBEAT=1 LTS_STATE=runs/cpu-worker cargo run --release --manifest-path worker-rs/Cargo.toml -- lease
LTS_STATE=runs/gpu-worker cargo run --release --manifest-path gpu-rs/Cargo.toml -- run
```

Change the peer name for each machine. Enable the heartbeat on just one process per host. See the [private Iroh guide](fleet-rs/README.md).

For an existing SSH service, run `lts-fleet offer-ssh NEW_PRIVATE_PATH` on the worker, then transfer the generated ticket privately. On the client run `lts-fleet ssh PATH 7422` and connect via SSH on 127.0.0.1 port 7422 with the known host key. This requires an initial login or someone at the machine. Keep the ticket and identity files out of Git.

## Components

- [Hub](hub-rs/README.md) manages ranges, public contributions and the ledger.
- [Tauri app](tauri/README.md) is the native Android/iOS/macOS/Windows/Linux app with the embedded Iroh mesh and the multi-account LLM prover.
- [CPU and RAM](worker-rs/README.md) and [GPU](gpu-rs/README.md) workers save progress locally. Each needs its own state directory. A screening candidate still needs verification.
- [Searches](sweep-rs/README.md) cover NVMe, bounded integer searches and Lean.
- [Artifact audits](artifact-rs/README.md) compare exported files and produce local TSV and Markdown reports without contacting external services.
- [Intake](intake-rs/README.md), [provers](prover-rs/README.md) and [receipts](receipts-rs/README.md) handle discovery, proof attempts and coordinator submission. Only the coordinator should have signing keys.
- [Lab notes](LAB_NOTES.md) record historical campaigns. Commands there may reference retired tools.

The previous mobile and Windows launchers are retired; the native app is the Tauri build below. External programs including Lean, SSH, curl and dumbpipe are needed by the corresponding features.

## Tauri app (Android, iOS, macOS, Windows, Linux/Flatpak)

`tauri/` is the native app: a script-free UI rendered in Rust over the private `lts://` protocol, the exact CPU/GPU counterexample hunters, an OS-keychain multi-account LLM prover covering the Artificial Analysis leaderboard (186 of 218 models callable out of the box through 348 API routes), the hub clients and the embedded Iroh QUIC mesh (`tauri/crates/iroh-mesh`). No npm, no JavaScript.

```sh
cargo test --workspace --manifest-path tauri/Cargo.toml   # hunters, mesh, fee split, routes, invite parsing
cd tauri && cargo tauri build --bundles app,dmg           # the Tauri CLI has no --manifest-path flag
```

See [tauri/README.md](tauri/README.md) for the Flatpak build, deep links and the release CI (`.github/workflows/tauri-ci-release.yml`).

## Protocol fee

Every verified proof's liquid points are split at settlement: **10% (1000 bps) goes to the coordinator account `faddat` (`@faddat`)**, the contributor keeps 90%. The default lives in `hub-rs/src/main.rs` (`DEFAULT_FEE_BPS`) and is mirrored in `tauri/src-tauri/src/fees.rs`; see [PUBLIC_NODES.md](PUBLIC_NODES.md).

## Verification dependencies

The Rust prover and receipt helper call the upstream Lean checkout's `tools/check.sh`. That checker still requires Python 3 for `tools/lint.py` and `tools/proof_checkout.py`. Keep those files together in the upstream checkout on each verification host.

Before using the public relay, build its default checker from the harness root with `cargo build --release --manifest-path receipts-rs/Cargo.toml --bin remote_check_and_submit`. Set `LTS_REMOTE_CHECK` to an absolute executable path if the checker is installed elsewhere. The relay previews by default. Only the coordinator should enable live actions.
