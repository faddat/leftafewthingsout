# Public contributor gateway

This Rust service gives public contributors a dedicated Iroh identity. It
accepts Iroh quickstart pings (`iroh/ping/0`), primary `lafto/public/v1`
connections, and legacy `/lafto/hub/1` and `DUMBPIPEV0` connections, then
reconstructs permitted HTTP requests to the hub on loopback. No TCP listener
is exposed.

See [docs/TRANSPORTS.md](../docs/TRANSPORTS.md) for the full transport
architecture, ALPN separation policy, IPv4/IPv6/mDNS/`fe80::` behavior,
signed `GatewayManifest` specification, and ticket rotation workflow.

## Start on the hub or a host with a trusted loopback hub tunnel

From the repository root, with the hub accessible on 127.0.0.1:7420, run

```sh
umask 077
cargo run --release --locked --manifest-path public-iroh-rs/Cargo.toml -- receiver "$HOME/.local/share/lafto-public" 7420
```

Use a dedicated mode 0700 directory. Keep the gateway running. On platforms
where Iroh cannot open its routing monitor, the standard build may fail at
startup. In internet mode a relay connection is required to mint a new invitation. Check the
current run before sharing files left over from an earlier launch.

On startup, the gateway atomically writes `public.ticket`, `join.txt`, and a
signed `manifest.json` into the state directory. Share **only** `join.txt`,
`public.ticket`, and `manifest.json`. The invite advertises the public endpoint
ID and relay URLs, omitting local IPv4/IPv6 addresses. Peers may still negotiate
a direct UDP path. Never share the state directory, `public-gateway.key`,
private fleet tickets, or account tokens. If the relay changes, distribute the
fresh invite and matching `manifest.json`. The gateway identity persists across
restarts.

## Signed discovery manifest (`manifest.json`)

Each launch signs a versioned `GatewayManifest` (`schema_version = 1`) with the
gateway's Ed25519 key (`public-gateway.key`) and writes it to `manifest.json`:

- `protocol_version`: `"leftafewthingsout-public-node-v1"`
- `min_client_version`: minimum compatible client SemVer (defaults to crate version)
- `alpn`: `"lafto/public/v1"`
- `fee_bps` / `fee_recipient`: `1000` (10% protocol fee) credited to `"@faddat"`
- `endpoint_id`: gateway Ed25519 public key (must match the ticket)
- `ticket_sha256`: SHA-256 digest of the trimmed `public.ticket` (commits to the exact ticket without duplicating raw ticket text)
- `issued_at_unix` and `signature_hex`: Unix timestamp and Ed25519 signature over the domain-separated payload (`lafto-gateway-manifest-v1`)

Clients and tooling can verify a manifest against a ticket and client SemVer
using `public_iroh::GatewayManifest::verify`. See
[docs/TRANSPORTS.md](../docs/TRANSPORTS.md#3-signed-gatewaymanifest-manifestjson--safe-ticket-rotation)
for the canonical signing format and safe rotation workflow.

## ALPN isolation

The public gateway enforces strict ALPN separation between public contributor
traffic and private fleet control:

- **Allowed public ALPNs**: `lafto/public/v1` (primary), `/lafto/hub/1` (legacy
  native), `DUMBPIPEV0` (legacy dumbpipe), and `iroh/ping/0` (liveness probe).
- **Forbidden private control ALPNs**: `lafto/control/v1`, `/lafto/control/1`,
  `/lafto/admin/1`, `lafto/private/v1`, and any ALPN containing `control`,
  `admin`, or `private` (case-insensitive).

`serve_public_connection` immediately closes forbidden ALPNs (`forbidden alpn`),
outbound client helpers (`validate_outbound_public_alpn` /
`connect_public_with_backoff`) refuse to dial private control ALPNs before
opening a socket, and `GatewayManifest::verify` rejects non-public ALPNs.

## Join

Paste the invite into the app's Iroh page, connect, and check public info
and fees on the Hub page. Register a public handle once. Bring your own
provider account and start proof work explicitly. In the terminal client
on macOS or Linux, save the ticket to a mode 0600 file and run
`connect /path/to/public.ticket lafto`, then `refresh` and `register HANDLE`.
Use `dumbpipe` in place of `lafto` for the legacy transport.

Public GET routes are `/public/info`, `/public/leaderboard`, and
`/public/node/pub_<12 hex digits>`. The `/health` probe returns public scope
only. Registration is limited to 30 requests per minute across the gateway.
Proof leases and submissions require the hub-issued bearer credential.
Worker telemetry, numerical work leases, coordinator operations, raw
submission queues, SSH and machine control are outside this interface.

At most 64 sessions and 16 requests to the hub can be in progress.
One request uses one bidirectional stream. Requests time out after 20 seconds.
The service disables HTTP redirects, environment proxies, and header forwarding
except for the bearer credential on the two authenticated routes and the
`X-Request-Id` correlation header.

### `X-Request-Id` propagation

Every proxied HTTP request carries an `X-Request-Id` correlation header end to
end:

- If the caller supplies a valid ASCII-safe `X-Request-Id` (1–128 characters
  matching `[A-Za-z0-9._:-]`), the gateway preserves it; otherwise it generates
  a unique `req-<unix_nanos_hex>-<seq_hex>-<rand_hex>` identifier.
- The gateway forwards `X-Request-Id` to the loopback hub and echoes it back in
  the HTTP response headers (including error responses) as well as the JSON
  output of `public-iroh sender` and `public-iroh status`.

## Diagnostics: `public-iroh doctor` and `public-iroh status`

### `public-iroh doctor`

Run local configuration and secret-hygiene checks without opening or printing
`public-gateway.key` or raw ticket contents:

```sh
cargo run --locked --manifest-path public-iroh-rs/Cargo.toml -- doctor "$HOME/.local/share/lafto-public"
# Or inspect a specific ticket/key/port:
cargo run --locked --manifest-path public-iroh-rs/Cargo.toml -- doctor /path/to/public.ticket --key /path/to/public-gateway.key --port 7420
```

`doctor` prints a structured JSON report (`{"ok": true|false, "checks": [...]}`)
and exits non-zero if any check fails:

- `state_dir_permissions`: verifies the state directory restricts group/other (`0700` on Unix).
- `key_permissions`: verifies `public-gateway.key` is a regular file with mode `0600` (without reading its bytes).
- `local_port`: checks whether `127.0.0.1:<port>` (default `7420` or `LAFTO_HUB_PORT`) is free or already bound.
- `mdns_config`: reports active network mode (`internet`, `internet_and_lan`, or `local_discovery`) and warns if both `LAFTO_LAN_ONLY=1` and `LAFTO_MDNS=1` are set.
- `ticket_syntax`: parses the `EndpointTicket`, warns if any direct IP addresses are embedded, and prints only `ticket_sha256` and transport counts (`relay_count`, `ip_addr_count`, `custom_addr_count`).

### `public-iroh status`

Probe live gateway reachability and transport path diagnostics against a ticket:

```sh
cargo run --locked --manifest-path public-iroh-rs/Cargo.toml -- status public.ticket
```

`status` performs an `iroh/ping/0` check, connects over `lafto/public/v1` (with
a single legacy fallback to `/lafto/hub/1`), queries `GET /public/info` with
`X-Request-Id`, and prints pretty JSON containing:

- `ok` and echoed `request_id`
- `hub`: `protocol`, `public_queue_depth`, and `current_fee_bps`
- `transport`: `path_kind` (`direct_udp`, `relay`, or `custom`), `direct_udp`, `relay`, `rtt_ms`, `ipv4`, `ipv6`, `mdns_enabled`, `selected_alpn`, and `open_paths`

For a compact one-line probe, `public-iroh sender public.ticket` runs the same
ping and `/public/info` check.

## Network options and platform checks

The [public quickstart](../README.md#join-as-a-public-node) uses the same
receiver for the official Iroh ping and the proof service. The public ticket
omits LAN addresses (including link-local `fe80::` IPv6 addresses). Both
endpoints can still negotiate direct UDP over IPv4 or IPv6, or fall back to an
Iroh relay. See [docs/TRANSPORTS.md](../docs/TRANSPORTS.md#2-ipv4ipv6-nat-traversal-relay-fallback-mdns-and-link-local-ipv6-fe80)
for NAT traversal, mDNS, and dual-stack `fe80::` details.

| Network | How to use it |
|---|---|
| Internet | Default Iroh endpoint with UDP and relay support. |
| Wi-Fi or Ethernet | Set `LAFTO_MDNS=1` on both peers for local discovery alongside internet connections. The supplied Linux service enables it. |
| Local discovery only | Set `LAFTO_LAN_ONLY=1` on the sender to remove relay and public lookup routes. The receiver must advertise on the LAN. Use a previously downloaded ticket to select the correct endpoint. |
| [Bluetooth LE](transports/ble/README.md) | Experimental, separate adapter. Needs two supported radios, permissions and discovery. No Windows backend in this adapter. |
| [Tor](transports/tor/README.md) | Experimental, separate adapter. Both endpoints need a configured Tor daemon. |
| [Nym](transports/nym/README.md) | Experimental, separate adapter. Both endpoints need mixnet access. Refresh the recipient ticket after restarting. |

For example, run this on the same multicast-capable network as the hub,
from the directory containing the downloaded ticket and this Cargo manifest.

```sh
LAFTO_LAN_ONLY=1 cargo run --locked -- sender public.ticket
```

The [platform workflow](../.github/workflows/public-iroh.yml) builds the
default Rust library for Android and iOS ARM64 and tests the desktop
package on Linux, macOS and Windows. Embedders can call
`public_iroh::IpNetwork::Internet.probe(ticket).await` from a Tokio runtime.
The optional adapters are separate Rust crates. The public internet gateway
does not advertise a BLE, Tor or Nym endpoint. The desktop and mobile apps
do not select these adapters yet.

The optional Tor and Nym dependency trees pull upstream versions flagged by
[Dependabot](https://github.com/faddat/leftafewthingsout/security/dependabot),
and BLE uses `unstable-custom-transports` under AGPL-3.0-or-later. Their
`Cargo.lock` files are intentionally excluded from `main` (see
[docs/TRANSPORTS.md](../docs/TRANSPORTS.md#4-experimental-custom-transports-ble-nym-tor))
and kept isolated from the default public gateway. Keep these experimental
builds out of production until upstream dependencies can be upgraded.

### Run a pair of experimental endpoints

Read the adapter prerequisites above. Build the **same** adapter on each
machine. From this directory choose one build command (Cargo generates a local
gitignored `Cargo.lock` inside the adapter directory):

```sh
cargo build --manifest-path transports/ble/Cargo.toml --features gateway
cargo build --manifest-path transports/tor/Cargo.toml
cargo build --manifest-path transports/nym/Cargo.toml
```

For instance, start the Tor receiver on the machine running the hub. Keep
the daemon's control socket private. Use separate state for every network.

```sh
umask 077
transports/tor/target/debug/lafto-tor receiver "$HOME/.local/share/lafto-tor" 7420
```

Transfer only that receiver's `public.ticket` to its peer, then run

```sh
transports/tor/target/debug/lafto-tor sender public.ticket
```

For BLE or Nym substitute the corresponding directory and binary name.
These modes disable ordinary Iroh IP transports and relays. Their network
policy applies to the Iroh connection only. Provider and hub traffic have
their own routing. Check the ping and the returned queue before using a
new deployment. Compilation alone does not validate a private route.
