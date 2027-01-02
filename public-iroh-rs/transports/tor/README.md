# lafto-tor

Independent Tor-only adapter for the public Iroh gateway, using Iroh 1.7 and
`iroh-tor-transport` 0.1. The library exports `bind(key, alpns)`; the binary uses
the parent gateway's public-only request handler.

**Dependency warning.** The pinned transport relies on torut 0.2.1, which
requires older rand and ed25519-dalek versions. The latter also pulls in
curve25519-dalek 3.x. Compatible Cargo updates do not resolve the alerts.
Keep this adapter out of production pending an upstream upgrade.

## Prerequisites

- A Tokio runtime and a locally managed Tor daemon with SOCKS on
  `127.0.0.1:9050` and control on `127.0.0.1:9051`.
- The daemon must permit authenticated control access and onion-service creation.
  The transport negotiates authentication using `torut`; cookie authentication
  requires its cookie file to be readable by the application account. Do not
  expose either listener to untrusted networks. Password-only control access is
  not configurable through this adapter.
- Both peers need this custom Tor transport. An ordinary Iroh relay/IP-only peer
  cannot connect. Endpoint IDs determine onion addresses; use a distinct identity
  if linking a public Iroh identity with a Tor identity is undesirable.

## Failure behavior and limits

The transport preset removes ordinary address lookup and adds only deterministic
onion lookup. The adapter explicitly disables all IP and relay transports,
port mapping, and optional network/captive-portal probes. Initialization has a
30-second deadline and returns errors without
creating a fallback endpoint. Tor later becoming unavailable must fail Tor
connections rather than switch to direct Iroh. Binding is not proof that an onion
service is reachable: initial Tor bootstrap and publication can take longer.

This is an experimental upstream custom transport, not a whole-process anonymity
guarantee. Other application HTTP requests, telemetry, DNS, and child processes
need their own policy. For a strict deployment, restrict the gateway process's
egress to the local Tor interfaces and explicitly required local backend; give
the separate Tor daemon its required network access. Do not enable direct
fallback or ordinary discovery. Test daemon loss and inspect network traffic
before making production privacy claims.

`cargo check --manifest-path Cargo.toml --lib -j2` checks compilation without
starting Tor. No Tor daemon is started or contacted by compilation. Runtime
testing requires a configured daemon on each peer.

References: [Iroh 1.7 builder](https://docs.rs/iroh/1.7.0/iroh/endpoint/struct.Builder.html),
[published Tor transport](https://docs.rs/crate/iroh-tor-transport/0.1.0).
