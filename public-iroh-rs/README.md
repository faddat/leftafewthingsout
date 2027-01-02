# Public contributor gateway

This Rust service gives public contributors a dedicated Iroh identity. It
accepts Iroh quickstart pings, native `/lafto/hub/1` and `DUMBPIPEV0` connections and reconstructs
permitted HTTP requests to the hub on loopback. No TCP listener is exposed.

## Start on the hub or a host with a trusted loopback hub tunnel

From the repository root, with the hub accessible on 127.0.0.1:7420, run

```sh
umask 077
cargo run --release --locked --manifest-path public-iroh-rs/Cargo.toml -- "$HOME/.local/share/lafto-public" 7420
```

Use a dedicated mode 0700 directory. Keep the gateway running. On platforms
where Iroh cannot open its routing monitor, the standard build may fail at
startup. In internet mode a relay connection is required to mint a new invitation. Check the
current run before sharing files left over from an earlier launch.

Share **only** the contents of `join.txt` or `public.ticket` from that directory.
The invite advertises the public endpoint and relay, omitting local IP addresses.
Peers may negotiate a direct path. Never share the directory, gateway key,
private fleet tickets or account tokens. If the relay changes, distribute the
fresh invite. The gateway identity persists across restarts.

## Join

Paste the invite into the app's Iroh page, connect, and check public info
and fees on the Hub page. Register a public handle once. Bring your own
provider account and start proof work explicitly. In the terminal client
on macOS or Linux, save the ticket to a mode 0600 file and run
`connect /path/to/public.ticket lafto`, then `refresh` and `register HANDLE`.
Use `dumbpipe` in place of `lafto` for the legacy transport.

Public GET routes are /public/info, /public/leaderboard and
/public/node/pub_<12 hex digits>. The /health probe returns public scope
only. Registration is limited to 30 requests per minute across the gateway.
Proof leases and submissions require the hub-issued bearer credential.
Worker telemetry, numerical work leases, coordinator operations, raw
submission queues, SSH and machine control are outside this interface.

At most 64 sessions and 16 requests to the hub can be in progress.
One request uses one bidirectional stream. Requests time out after 20 seconds.
The service disables HTTP redirects, environment proxies and header forwarding
except for the bearer credential on the two authenticated routes.

## Network options and platform checks

The [public quickstart](../README.md#join-as-a-public-node) uses the same
receiver for the official Iroh ping and the proof service. The public ticket
omits LAN addresses. Both endpoints can still negotiate UDP over IPv4 or IPv6.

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

The optional Tor and Nym lockfiles include dependency versions flagged by
[Dependabot](https://github.com/faddat/leftafewthingsout/security/dependabot).
These are isolated from the default public gateway. Keep these experimental
builds out of production until upstream dependencies can be upgraded.

### Run a pair of experimental endpoints

Read the adapter prerequisites above. Build the **same** adapter on each
machine. From this directory choose one build command.

```sh
cargo build --locked --manifest-path transports/ble/Cargo.toml --features gateway
cargo build --locked --manifest-path transports/tor/Cargo.toml
cargo build --locked --manifest-path transports/nym/Cargo.toml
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
