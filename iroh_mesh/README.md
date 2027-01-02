> **DEPRECATED / ARCHIVED — Historical Python Control Wrapper**
>
> This Python `dumbpipe` orchestration wrapper is retired and has been superseded by native Rust Iroh crates.
> - **Canonical public contributor Iroh gateway & transport adapters:** [`public-iroh-rs/`](../public-iroh-rs/README.md)
> - **Canonical native Rust `iroh` 1.7 mesh library & `lafto-iroh` CLI (embedded in the app):** [`tauri/crates/iroh-mesh/`](../tauri/crates/iroh-mesh/README.md)
> - **Canonical desktop, mobile & terminal client:** [`tauri/`](../tauri/README.md)
> - **Workspace quickstart:** [`README.md`](../README.md)
>
> Do not add new features here; direct all Iroh transport, ticket, and gateway work to `public-iroh-rs/` and `tauri/crates/iroh-mesh/`.

# Python Iroh mesh control [Deprecated]

This package replaces the new Rust `iroh-mesh` control layer with Python orchestration over
the already pinned `dumbpipe` v0.40.4 executable. Dumbpipe is the QUIC implementation; this
package validates tickets, manages a persistent identity file, starts loopback-only Iroh
tunnels, and sends HTTP requests through those tunnels.

The current MacBook connection is hub-routed: MacBook and workers connect to the Iroh hub,
and the hub reports their heartbeats and hardware status. A worker heartbeat is not a remote
shell. Direct shell access requires that worker to run its own Iroh listener and share its
endpoint ticket.

```bash
python3 -m iroh_mesh health
python3 -m iroh_mesh connect --ticket endpoint... --local-addr 127.0.0.1:17420
```

The package never logs endpoint tickets or coordinator secrets. Tunnel listeners and local
ports are restricted to loopback addresses.
