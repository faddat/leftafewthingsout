# Transport Architecture & Security Boundaries

LeftAFewThingsOut uses [Iroh 1.7](https://iroh.computer/) QUIC endpoints (with `tls-ring-ml-kem` and `portmapper`) to connect public contributors and private fleet workers to the loopback hub without exposing public TCP listeners.

This document defines the transport planes, ALPN isolation rules, NAT/IPv6/mDNS behavior, the signed `GatewayManifest` discovery schema, ticket rotation procedures, and the status of experimental custom transports.

---

## 1. Explicit ALPN Separation

The public contributor gateway (`public-iroh-rs`) and the private coordinator/fleet control plane (`crates/lafto-protocol`, `fleet-rs`, `deploy/jacob/`) are separated by **both distinct Ed25519 endpoint identities and strict ALPN allowlists/denylists**.

### Public Contributor Plane (`public-iroh-rs`)

The public gateway binds **only** the four ALPNs returned by `public_gateway_alpns()`:

| ALPN | Rust Constant | Wire Framing | Purpose |
|---|---|---|---|
| `lafto/public/v1` | `PUBLIC_ALPN` / `ALPN_PUBLIC` | HTTP/1.1 over QUIC bidi stream (1 request per stream) | **Primary** public contributor protocol |
| `/lafto/hub/1` | `LEGACY_NATIVE_ALPN` | HTTP/1.1 over QUIC bidi stream | Legacy native public ALPN retained for older clients |
| `DUMBPIPEV0` | `DUMBPIPE_ALPN` | 5-byte `hello` prefix + HTTP/1.1 (1 request per connection) | Legacy public dumbpipe compatibility |
| `iroh/ping/0` | `iroh_ping::ALPN` | 4-byte `PING` / `PONG` | Liveness and RTT probe (never touches loopback HTTP hub) |

Outbound public clients (`public-iroh sender` and `public-iroh status`) dial `lafto/public/v1` with capped exponential backoff (`BackoffPolicy`: 250 ms initial, 2× factor, 8 s cap, 4 attempts) and fall back once to `/lafto/hub/1` if connecting to an older gateway.

### Private Control & Fleet Plane

Private administrative and fleet-control protocols must **never** be served on or dialed through a public contributor gateway:

| ALPN / Pattern | Constant / Source | Plane |
|---|---|---|
| `lafto/control/v1` | `PRIVATE_CONTROL_ALPN` / `ALPN_CONTROL` | Canonical private worker/coordinator control plane |
| `/lafto/control/1`, `/lafto/admin/1`, `lafto/private/v1` | `PRIVATE_CONTROL_ALPNS` | Reserved private control/admin ALPNs |
| Any ALPN containing `control`, `admin`, or `private` (case-insensitive) | `is_private_control_alpn()` | Defense-in-depth denylist |
| Private `DUMBPIPEV0` tunnels | `fleet-rs`, `deploy/jacob/lts-jacob-iroh.service` | Separate private endpoint identity & ticket; never shared with `public-iroh` |

### Defense-in-Depth Enforcement

ALPN isolation is enforced at three independent layers in `public-iroh-rs`:

1. **Inbound gateway (`serve_public_connection`)**: The endpoint only advertises `public_gateway_alpns()`. Even if a connection arrives, `serve_public_connection()` verifies `is_public_alpn(alpn) && !is_private_control_alpn(alpn)` and immediately closes non-public or control connections with QUIC application error code `1` (`forbidden alpn`).
2. **Outbound public client (`validate_outbound_public_alpn` / `connect_public_with_backoff`)**: Refuses to dial `lafto/control/v1` or any non-public ALPN before touching the network.
3. **Discovery manifest (`GatewayManifest::verify`)**: Rejects any manifest whose `alpn` field is not strictly `lafto/public/v1` or matches `is_private_control_alpn()`.

In addition, `PublicGateway` reconstructs HTTP/1.1 requests on loopback (`127.0.0.1:<port>`) against a strict route allowlist (`GET /health`, `GET /public/info`, `GET /public/leaderboard`, `GET /public/node/pub_<12 hex>`, `POST /public/register`, `POST /public/lease`, `POST /public/submit`), disables redirects and environment proxies, enforces body/concurrency/rate limits, and propagates `X-Request-Id` end-to-end.

---

## 2. IPv4/IPv6 NAT Traversal, Relay Fallback, mDNS, and Link-Local IPv6 (`fe80::`)

### Network Profiles (`IpNetwork`)

| Profile | Environment Variable | Relay + Public Lookup | Portmapper (UPnP/NAT-PMP/PCP) | LAN mDNS (`iroh-mdns-address-lookup`) |
|---|---|---|---|---|
| `IpNetwork::Internet` | *(default)* | Enabled (`presets::N0`) | Enabled | Disabled |
| `IpNetwork::InternetAndLan` | `LAFTO_MDNS=1` | Enabled (`presets::N0`) | Enabled | Enabled |
| `IpNetwork::LocalDiscovery` | `LAFTO_LAN_ONLY=1` | Disabled | Disabled (`NetReportConfig::minimal()`) | Enabled |

If both `LAFTO_LAN_ONLY=1` and `LAFTO_MDNS=1` are set, `LAFTO_LAN_ONLY=1` takes precedence (`public-iroh doctor` emits a `warn` check when both are set). The supplied systemd unit ([`public-iroh-rs/lafto-public.service`](../public-iroh-rs/lafto-public.service)) enables `LAFTO_MDNS=1` so co-located hosts can discover direct LAN paths without sacrificing internet reachability.

### NAT Traversal & Relay Fallback

- **Ticket privacy**: When minting `public.ticket` and `join.txt`, `advertised(addr, false)` strips all `TransportAddr::Ip` candidates and publishes **only** the gateway's Ed25519 endpoint ID and relay URL(s) (`TransportAddr::Relay`). Local RFC1918 and host IPv6 addresses are never written into public invites.
- **Bootstrap & path upgrade**: Peers behind home routers, carrier-grade NAT (CGNAT), or strict egress firewalls establish connectivity immediately over an Iroh relay, then opportunistically hole-punch and upgrade to a direct UDP path over IPv4 or IPv6 when bidirectional UDP succeeds.
- **Live path visibility**: Running `public-iroh status <ticket>` queries the active connection (`collect_transport_diagnostics`) and reports `path_kind` (`direct_udp`, `relay`, or `custom`), `direct_udp`, `relay`, `rtt_ms`, `ipv4`, `ipv6`, `mdns_enabled`, `selected_alpn`, and `open_paths`.

### LAN mDNS (`iroh-mdns-address-lookup`)

Enabling `LAFTO_MDNS=1` attaches `iroh_mdns_address_lookup::MdnsAddressLookup` to the endpoint. Peers on the same multicast-capable broadcast domain advertise and resolve each other's endpoint IDs locally, enabling sub-millisecond direct LAN QUIC paths while keeping `public.ticket` free of local IPs.

Use `LAFTO_LAN_ONLY=1` only for isolated LAN testing: it strips relays and public address lookup and relies entirely on mDNS to locate the endpoint ID from an existing ticket.

### Link-Local IPv6 (`fe80::`) and Multi-Interface Host Behavior

Link-local IPv6 addresses (`fe80::/10`) are scoped to a single Layer-2 interface (`%eth0`, `%enp...`, etc. via `sin6_scope_id`) and are never routable across subnets, VLANs, or the public internet.

On dual-stack Linux worker hosts such as Jacob (`jacob-asrock-z690mitx`), network interfaces routinely carry `fe80::` link-local addresses alongside RFC1918 IPv4 addresses—and may also expose multiple physical/virtual interfaces without a globally routable IPv6 prefix:

- **No invite leakage**: Because `public-iroh` strips all `TransportAddr::Ip` entries before writing `public.ticket` and `join.txt`, `fe80::` addresses are never advertised to remote contributors.
- **Same-L2 vs. remote routing**: When `LAFTO_MDNS=1` is active on a shared LAN segment, peers may observe `fe80::` candidates in addition to IPv4 LAN addresses. If an interface scope does not match or a peer is on a different subnet/VLAN, QUIC path validation rejects the unreachable `fe80::` candidate and falls back cleanly to a routable IPv4/IPv6 UDP address or the Iroh relay.
- **Systemd socket family requirements**: On hardened Linux systemd units (such as [`deploy/jacob/lts-jacob-iroh.service`](../deploy/jacob/lts-jacob-iroh.service)), keep `RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6 AF_NETLINK`. Blocking `AF_NETLINK` prevents Iroh's routing/interface monitor from enumerating local interfaces and IPv6 scope IDs cleanly; blocking `AF_INET6` disables dual-stack fallback.
- **Diagnostics**: Check `public-iroh status <ticket>` to verify whether a host resolved `direct_udp` over `ipv4`/`ipv6` or fell back to `relay`, and confirm no direct IPs were accidentally embedded in a ticket with `public-iroh doctor <ticket>`.

---

## 3. Signed `GatewayManifest` (`manifest.json`) & Safe Ticket Rotation

On every startup, the public gateway atomically writes three files into its mode `0700` state directory via `invite.tmp` → `rename`:

- `public.ticket` — raw Iroh `EndpointTicket` (endpoint ID + relay URLs only)
- `join.txt` — deep-link URI (`leftafewthingsout://connect?ticket=...&label=Public%20Contributors`)
- `manifest.json` — Ed25519-signed `GatewayManifest`

### `GatewayManifest` Schema (`schema_version = 1`)

```json
{
  "schema_version": 1,
  "protocol_version": "leftafewthingsout-public-node-v1",
  "min_client_version": "0.1.0",
  "alpn": "lafto/public/v1",
  "fee_bps": 1000,
  "fee_recipient": "@faddat",
  "endpoint_id": "<gateway Ed25519 public key>",
  "ticket_sha256": "<64-char lowercase hex SHA-256 of trimmed public.ticket>",
  "issued_at_unix": 1750000000,
  "signature_hex": "<128-char lowercase hex Ed25519 signature>"
}
```

| Field | Constant / Constraint | Notes |
|---|---|---|
| `schema_version` | `1` (`MANIFEST_SCHEMA_VERSION`) | Rejects unsupported versions |
| `protocol_version` | `"leftafewthingsout-public-node-v1"` (`PROTOCOL_VERSION`) | Must match `/public/info` protocol |
| `min_client_version` | SemVer (`MAJOR.MINOR.PATCH`), defaults to crate version (`0.1.0`) | Clients older than this fail `verify()` |
| `alpn` | `"lafto/public/v1"` (`PUBLIC_ALPN_STR`) | Must never be a private control ALPN |
| `fee_bps` | `1000` (`DEFAULT_FEE_BPS`) | 10% protocol fee (contributors keep 90%); verified `<= 10000` |
| `fee_recipient` | `"@faddat"` (`FEE_RECIPIENT`) | Coordinator fee account |
| `endpoint_id` | Gateway `iroh::PublicKey` | Must match both the signing `SecretKey` and `public.ticket` |
| `ticket_sha256` | Lowercase hex FIPS 180-4 SHA-256 of trimmed ticket | Binds manifest to exact ticket without duplicating the raw ticket |
| `issued_at_unix` | Unix epoch seconds (`u64`) | Monotonic issuance timestamp for rotation auditing |
| `signature_hex` | 64-byte Ed25519 signature (hex) | Signed over deterministic domain-separated payload |

### Canonical Signing Payload

The Ed25519 signature is computed over the exact UTF-8 byte sequence (`GatewayManifest::canonical_signing_bytes()`):

```text
lafto-gateway-manifest-v1
schema_version=<schema_version>
protocol_version=<protocol_version>
min_client_version=<min_client_version>
alpn=<alpn>
fee_bps=<fee_bps>
fee_recipient=<fee_recipient>
endpoint_id=<endpoint_id>
ticket_sha256=<ticket_sha256>
issued_at_unix=<issued_at_unix>
```

`GatewayManifest::verify(expected_ticket, client_version)` checks schema version, protocol version, ALPN separation, fee policy (`fee_bps` and `fee_recipient`), SemVer compatibility, constant-time `ticket_sha256` equality, and the Ed25519 signature against `endpoint_id`.

### Safe Ticket & Identity Rotation Workflow

Never print, log, or commit `public-gateway.key`, private fleet tickets, or node bearer tokens.

#### Case A: Routine Relay / Ticket Refresh (Preserve Gateway Identity)

Use this when the gateway's relay URL changes or when refreshing `issued_at_unix` without changing `endpoint_id`:

1. Keep the existing mode `0700` state directory and mode `0600` `public-gateway.key` intact.
2. Restart the gateway (`systemctl --user restart lafto-public.service` or re-run `public-iroh receiver <state-dir> 7420`). Wait for `Public contributor gateway ready.` (confirming `endpoint.online()` succeeded and a relay URL is present).
3. Run local hygiene checks without exposing secrets:
   ```sh
   public-iroh doctor "$HOME/.local/share/lafto-public"
   ```
   Confirm `ok: true`, `state_dir_permissions: ok` (`0700`), `key_permissions: ok` (`0600`), and `ticket_syntax: ok` (`ip_addr_count: 0`, `relay_count >= 1`).
4. Verify live end-to-end reachability from a peer or separate terminal:
   ```sh
   public-iroh status "$HOME/.local/share/lafto-public/public.ticket"
   ```
5. Publish the refreshed `public.ticket`, `join.txt`, and `manifest.json` together as a single atomic release update so `ticket_sha256` matches the distributed ticket.

#### Case B: Planned or Emergency Key Rotation (New Ed25519 Identity)

Use this if `public-gateway.key` is suspected compromised or during a scheduled key-epoch rollover:

1. Create a fresh staging directory with `umask 077` (`chmod 0700`) rather than overwriting the active key in place.
2. Start the new gateway pointing at the same loopback hub port (`127.0.0.1:7420`). It generates a new `public-gateway.key` (`0600`), `public.ticket`, `join.txt`, and signed `manifest.json` with a new `endpoint_id`.
3. Validate the new gateway with `public-iroh doctor <new-state-dir>` and `public-iroh status <new-state-dir>/public.ticket`, and verify `manifest.json` against `public.ticket` (`GatewayManifest::verify`).
4. Publish the new `public.ticket`, `join.txt`, and `manifest.json` bundle.
5. During a planned rollover, allow in-flight contributor leases on the old gateway to finish (or drain immediately during an incident), then stop the old gateway and securely delete the retired `public-gateway.key` and old state directory.

---

## 4. Experimental Custom Transports (`ble`, `nym`, `tor`)

Three standalone experimental adapters live under `public-iroh-rs/transports/`. Each disables ordinary Iroh IP and relay transports (`clear_relay_transports`, no IP fallback) and delegates public HTTP policy to `public-iroh`:

| Adapter | Path | Upstream Crate | Maturity & Operational Constraints |
|---|---|---|---|
| **Bluetooth LE** | [`public-iroh-rs/transports/ble`](../public-iroh-rs/transports/ble/README.md) | `iroh-ble-transport` 0.6.0 | Experimental (`unstable-custom-transports`); GATT → L2CAP upgrade, no IP fallback; **no Windows backend**; requires two physical BLE devices; **AGPL-3.0-or-later** license implications |
| **Tor** | [`public-iroh-rs/transports/tor`](../public-iroh-rs/transports/tor/README.md) | `iroh-tor-transport` 0.1.0 | Experimental; requires local Tor daemon (`127.0.0.1:9050` SOCKS, `127.0.0.1:9051` cookie-auth control); 30 s init deadline; no IP fallback; pulls `torut 0.2.1` (older `rand`, `ed25519-dalek`, `curve25519-dalek 3.x`) |
| **Nym** | [`public-iroh-rs/transports/nym`](../public-iroh-rs/transports/nym/README.md) | `iroh-nym-transport` 0.1.0 (`nym-sdk` 1.20/1.21) | Experimental; ephemeral mixnet address changes on every restart (ticket must be re-shared); high latency (~1–3 s RTT, ~15–20 KiB/s testnet); incompatible with `nym-sdk` 4.x; pulls older `rustls`/`rustls-webpki` and `rsa 0.9` |

None of these adapters are enabled in the production public internet gateway, the hub, or the Tauri desktop/mobile apps.

### Why Experimental Transport Lockfiles Are Excluded from `main`

The repository `.gitignore` intentionally excludes `public-iroh-rs/transports/*/Cargo.lock` (and `public-iroh-rs/transports/*/target/`) from git tracking on `main`:

1. **Dependabot & release-gate hygiene**: `lafto-tor` (`torut 0.2.1` → legacy `ed25519-dalek`/`curve25519-dalek`) and `lafto-nym` (`nym-sdk` 1.x → older `rustls-webpki` and `rsa 0.9`) resolve vulnerable transitive dependencies that cannot be resolved by compatible Cargo updates until upstream upgrades. Committing their lockfiles to `main` triggers high-severity Dependabot security alerts against the default branch and conflicts with the zero-high/critical-alert release gate in [`docs/RELEASING.md`](RELEASING.md), despite these crates never being built into production artifacts.
2. **Isolation from production lockfiles**: The production gateway (`public-iroh-rs/Cargo.lock`), root workspace (`Cargo.lock`), and Tauri app (`tauri/Cargo.lock`) remain strictly locked, audited, and verified in CI (`.github/workflows/public-iroh.yml`) without pulling in `unstable-custom-transports`, AGPL-3.0 BLE code, or vulnerable transitive crates.
3. **Unstable upstream custom-transport API**: Iroh's `unstable-custom-transports` feature sits outside semver guarantees; developers testing an experimental adapter generate a local lockfile on demand when building inside `public-iroh-rs/transports/{ble,nym,tor}`.
