**Historical documentation.** These launchers are retired. See the [Rust setup guide](../README.md).

# Python Iroh mesh control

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
