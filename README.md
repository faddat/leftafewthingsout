# LeftAFewThingsOut

Rust workers share numerical searches through an Iroh hub. The local dashboard separates site credit, receipts and computational progress.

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
- [CPU and RAM](worker-rs/README.md) and [GPU](gpu-rs/README.md) workers save progress locally. Each needs its own state directory. A screening candidate still needs verification.
- [Searches](sweep-rs/README.md) cover NVMe, bounded integer searches and Lean.
- [Artifact audits](artifact-rs/README.md) compare exported files and produce local TSV and Markdown reports without contacting external services.
- [Intake](intake-rs/README.md), [provers](prover-rs/README.md) and [receipts](receipts-rs/README.md) handle discovery, proof attempts and coordinator submission. Only the coordinator should have signing keys.
- [Lab notes](LAB_NOTES.md) record historical campaigns. Commands there may reference retired tools.

The previous mobile and Windows launchers are retired. Native app packaging is still in progress. External programs including Lean, SSH, curl and dumbpipe are needed by the corresponding features.

## Verification dependencies

The Rust prover and receipt helper call the upstream Lean checkout's `tools/check.sh`. That checker still requires Python 3 for `tools/lint.py` and `tools/proof_checkout.py`. Keep those files together in the upstream checkout on each verification host.

Before using the public relay, build its default checker from the harness root with `cargo build --release --manifest-path receipts-rs/Cargo.toml --bin remote_check_and_submit`. Set `LTS_REMOTE_CHECK` to an absolute executable path if the checker is installed elsewhere. The relay previews by default. Only the coordinator should enable live actions.
