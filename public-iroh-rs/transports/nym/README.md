# Nym-only public Iroh adapter

Independent Rust 2024 crate. `bind(key, alpns)` connects an ephemeral Nym client
and returns an Iroh endpoint accepting the supplied ALPNs. The binary delegates
to the shared public gateway runner. No service starts during `cargo check`.

**Dependency warning.** This transport requires Nym SDK 1.x. The locked
dependency tree includes older rustls and rustls-webpki via tokio-tungstenite,
plus rsa 0.9 via SQLx. The lockfile includes a high-severity WebPKI alert.
Keep this adapter out of production pending an upstream upgrade.

Prerequisites:
- A Rust toolchain compatible with Iroh 1.7 and the Nym dependency tree.
- Network access to Nym bootstrap/API services and an entry gateway when run.
- A Nym-enabled peer and an invite containing its custom Nym transport address;
  a normal UDP/relay invite cannot work on this endpoint.
- Any bandwidth credentials required by the selected Nym network. This adapter
  does not purchase credentials or provision a subscription.

The transport is experimental. `iroh-nym-transport` 0.1 depends on `nym-sdk`
1.20; do not substitute SDK 4.x, whose client types are incompatible. Iroh's
custom transport API is outside its semver stability guarantees.

IP transports, ordinary Iroh relays, default address lookup and port mapping
are disabled, and network reporting uses the minimal probe configuration. Failure never falls back to a direct or relay route. Nym itself
still needs ordinary network connectivity to its gateways; this is not offline
operation. Preserve the existing public HTTP authorization and route allowlist.

The ephemeral Nym address changes on restart even with a stable Iroh key, so
redistribute the endpoint's custom-address ticket. Never log secret keys or
node tokens. Nym's published prototype figures (~1–3 s RTT and ~15–20 KiB/s on
testnet) are not a service guarantee; this path suits small requests rather
than bulk artifacts. Review application deadlines and lease expiry separately.

Sources: https://docs.iroh.computer/transports/nym and
https://github.com/n0-computer/iroh-nym-transport

## Validation

Checked on macOS with Rust 1.98.1, at most two build jobs, a fresh writable
temporary Cargo home and an isolated temporary target. `cargo check --lib -j2`
passed; the cached `cargo check --offline --bins -j2` and `rustfmt --check`
also passed. Cargo.lock resolves Iroh 1.7.0, iroh-nym-transport 0.1.0 and
Nym SDK 1.21.6. No mixnet service or connection was started during validation.
These checks establish build compatibility, not live reachability or privacy.
