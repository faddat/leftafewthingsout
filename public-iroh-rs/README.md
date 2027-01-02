# Public contributor gateway

This Rust service gives public contributors a dedicated Iroh identity. It
accepts native `/lafto/hub/1` and `DUMBPIPEV0` connections and reconstructs
permitted HTTP requests to the hub on loopback. No TCP listener is exposed.

## Start on the hub or a host with a trusted loopback hub tunnel

From the repository root, with the hub accessible on 127.0.0.1:7420, run

```sh
umask 077
cargo run --release --locked --manifest-path public-iroh-rs/Cargo.toml -- "$HOME/.local/share/lafto-public" 7420
```

Use a dedicated mode 0700 directory. Keep the gateway running. On platforms
where Iroh cannot open its routing monitor, the standard build may fail at
startup. A relay connection is required to mint a new invitation. Check the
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
