# LeftAFewThingsOut

Rust workers share numerical searches through an Iroh hub. The local dashboard separates site credit, receipts and computational progress.

## Join as a public node

**[Download the public Iroh invite](https://github.com/faddat/leftafewthingsout/releases/download/public-iroh-v2/join.txt)** · [Raw endpoint ticket](https://github.com/faddat/leftafewthingsout/releases/download/public-iroh-v2/public.ticket)

Anyone can connect over the internet. The invite contains the gateway’s
public identity and relay address. You need no operator approval, VPN,
SSH account, inbound port or hub IP address.

### In the app

1. On **Status** or **Iroh**, select **Join public network**. The app
   checks the downloaded invite and confirms the gateway serves public traffic.
2. If your app lacks the button, download the invite above, open it as text
   and paste the complete line on **Iroh**. Choose **Connect**.
3. Open **Hub** and check the queue and current fee. Register your public
   handle once. Keep the same client profile so you retain your credential.
4. To contribute proofs, configure your model account on your device and
   explicitly start LLM work. Provider charges can begin at that point.
   Connecting and checking the queue are free.

### Run the Iroh quickstart against our live receiver

Install [Rust](https://rustup.rs/), Git and curl. Run this in a fresh
directory. The receiver is already running on our Linux hub.

```sh
git clone --depth 1 https://github.com/faddat/leftafewthingsout.git
cd leftafewthingsout/public-iroh-rs
curl -fLsS https://github.com/faddat/leftafewthingsout/releases/download/public-iroh-v2/public.ticket -o public.ticket
cargo run --locked -- sender public.ticket
```

The sender uses [Iroh’s quickstart ping](https://docs.iroh.computer/quickstart),
then opens a second connection to the proof service. Look for a round-trip
time followed by JSON with `protocol`, `public_queue_depth` and
`current_fee_bps`. Zero queued problems still means you connected.
This test opens no local HTTP listener, registers no account and spends no tokens.

To try the upstream example unchanged, run these commands from the same directory.

```sh
git clone --depth 1 https://github.com/n0-computer/iroh-ping.git
cargo run --manifest-path iroh-ping/Cargo.toml --example quickstart -- sender "$(cat public.ticket)"
```

A ping confirms transport only. If it succeeds but the queue check fails,
the proof service may be unavailable. Retry with a fresh ticket from the
[public release](https://github.com/faddat/leftafewthingsout/releases/tag/public-iroh-v2).
The [backup Mac gateway](https://github.com/faddat/leftafewthingsout/releases/download/public-iroh-v1/join.txt)
accepts the app protocol while the Mac is online. It predates ping support.

### Join with the terminal client on Linux or macOS

With Git and Rust installed, run these commands from a new directory.

```sh
git clone --depth 1 https://github.com/faddat/leftafewthingsout.git client
cargo run --locked --manifest-path client/tauri/Cargo.toml -p lts-tui --no-default-features
```

At the `lts>` prompt, enter these commands one at a time.

```text
join-public
status
refresh
```

Look for `mesh connected=true` and `Hub data refreshed.` If another copy
of the app is open, close it before connecting. For a new contributor,
enter `register your_handle` with your own handle. Keep the terminal open
while connected. Enter `quit` to disconnect. Configure provider credentials
in the app, never at the terminal prompt.

For free-route LLM work, first add an **OpenRouter API key** in the app's
**Accounts** page, leave the base URL override empty, and select `openrouter/free`
or an available `vendor/model:free` ID. Then close the app and enter
`start llm --free-only` (or `start all --free-only`) in the terminal.
`--free-only` and `--allow-spend` cannot be combined. Free routes have provider
quotas and availability limits; prompts/code still go to OpenRouter and its
serving provider. Review their privacy settings before sending private work.
See [free-route setup and expense safeguards](tauri/README.md#start-with-openrouter-free-routes).

Public access covers proof work only. The [gateway](public-iroh-rs/README.md)
keeps numerical worker leases, machine control and private telemetry separate.
The dashboard and private worker instructions below are for fleet operators.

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

## Architecture

```mermaid
flowchart LR
  subgraph Contributors["Public Contributors"]
    Tauri["Tauri App (Desktop/Mobile)"]
    TUI["last-math-tui"]
    PubIroh["public-iroh sender"]
  end
  subgraph Fleet["Private Fleet"]
    Mac["Mac (Metal + Lease Worker + Visualizer :7431)"]
    Jacob["Jacob Worker (CPU + OpenCL + Control :7462)"]
  end
  subgraph HubHost["Linux Hub"]
    PubGW["public-iroh gateway (ALPN public)"]
    Hub["hub-rs (:7420, 10% fee, SHA-256 ledger)"]
    PrivIroh["Private Iroh / dumbpipe"]
  end
  subgraph Verify["Coordinator Verification"]
    Lean["Lean 4.33.1 + Mathlib Kernel"]
    Receipts["receipts-rs (SSH-signed API)"]
    LTS["lefttosolve.com/api/submit"]
  end

  Tauri & TUI & PubIroh --> PubGW --> Hub
  Mac & Jacob --> PrivIroh --> Hub
  Hub --> Lean --> Receipts --> LTS
```

## Crate Index

| Crate | Binary / Lib | Workspace | Role | Status |
| --- | --- | --- | --- | --- |
| `crates/lafto-protocol` | `lafto-protocol` | root | Shared 10% fee math, A085053/A000215 kernels, auth, synced storage | active |
| `hub-rs` | `iroh-cluster-hub` | root | Central lease hub, public settlement, SHA-256 ledger, `/metrics` | active |
| `worker-rs` | `lts-worker` | root | Multi-thread CPU lease/sextic worker, thermal governor, A085053 bench | active |
| `gpu-rs` | `lts-gpu` | root | Metal (macOS) / OpenCL (Linux) GPU worker + self-test & bench | active |
| `sweep-rs` | `lafto-sweep` | root | Bounded integer, NVMe, and Lean sweep helpers | active |
| `fleet-rs` | `lts-fleet` | root | Private Iroh tunnels, SSH helpers, unified fleet `status` CLI | active |
| `intake-rs` | `lts-intake` | root | Open problem discovery, catalog sync, queue builder | active |
| `prover-rs` | `lts-prover` | root | Batch LLM proof runner, scorer, structured JSONL reports | active |
| `receipts-rs` | `lts-receipts` | root | Coordinator SSH-signed submission, ledger & audit (`<=200` batch cap) | active |
| `artifact-rs` | `lts-artifact` | root | Offline proof/artifact export auditing (TSV/Markdown) | active |
| `control-rs` | `lts-worker-control` | root | Authenticated remote worker control plane (replay-protected) | active |
| `control-client-rs` | `lts-control-client` | root | CLI client for `control-rs` over private Iroh | active |
| `visualizer` | `swarm-visualizer` | root | Local loopback web dashboard (`:7431`) with live SSE status | active |
| `tauri/src-tauri` | `leftafewthingsout-app` | `tauri/` | Native Android/iOS/macOS/Windows/Linux+Flatpak app | active |
| `tauri/crates/last-math-core` | `last-math-core` | `tauri/` | Shared client compute/network/auth core | active |
| `tauri/crates/last-math-tui` | `lts-tui` | `tauri/` | Terminal client for Linux/macOS | active |
| `tauri/crates/iroh-mesh` | `lafto-iroh` | `tauri/` | Embedded QUIC/Iroh mesh & HTTP proxy for clients | active |
| `public-iroh-rs` | `public-iroh` | standalone | Public dual-protocol Iroh gateway + quickstart ping + `doctor` | active |
| `public-iroh-rs/transports/{ble,nym,tor}` | `lafto-{ble,nym,tor}` | standalone | Experimental custom Iroh transports (not for production) | experimental |

See [docs/README.md](docs/README.md) for the OpenAPI spec, releasing checklist, security policy, and benchmark docs.

## Protocol fee

Every verified proof's liquid points are split at settlement: **10% (1000 bps) goes to the coordinator account `faddat` (`@faddat`)**, the contributor keeps 90%. The default lives in `hub-rs/src/main.rs` (`DEFAULT_FEE_BPS`) and is mirrored in `tauri/src-tauri/src/fees.rs`; see [PUBLIC_NODES.md](PUBLIC_NODES.md).

## Verification dependencies

The Rust prover and receipt helper call the upstream Lean checkout's `tools/check.sh`. That checker still requires Python 3 for `tools/lint.py` and `tools/proof_checkout.py`. Keep those files together in the upstream checkout on each verification host.

Before using the public relay, build its default checker from the harness root with `cargo build --release --manifest-path receipts-rs/Cargo.toml --bin remote_check_and_submit`. Set `LTS_REMOTE_CHECK` to an absolute executable path if the checker is installed elsewhere. The relay previews by default. Only the coordinator should enable live actions.
