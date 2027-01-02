# Private Iroh connections and fleet status

Build with `cargo build --release --manifest-path fleet-rs/Cargo.toml`. Put
`fleet-rs/target/release/lts-fleet` and `dumbpipe` on PATH. Keep the foreground
process running for the lifetime of the connection. No ticket is stored in Git.

## Unified fleet status

Inspect hub health and connected peers in one terminal table (or machine-readable
JSON) without SSH:

```sh
lts-fleet status [--hub http://127.0.0.1:7420] [--json]
```

- `--hub URL` defaults to `http://127.0.0.1:7420` (loopback HTTP only; credentials
  and non-loopback URLs are rejected).
- Queries `/health` and prints hub status (`OK` / `DEGRADED`), version, transport,
  active vs. stale/offline peer counts, hub-pruned stale peer count, and a
  per-peer table.
- **Stale-peer flagging**: Peers are flagged stale/offline when their heartbeat
  age exceeds `300s`, when the hub marks `stale: true` or `status: "stale"` /
  `"offline"`, or when included in `stale_peers_pruned`.
- `--json` emits the sanitized `/health` payload with an attached `fleet_status`
  summary (`stale_or_offline_peers`, `stale_peers_pruned`,
  `stale_threshold_seconds: 300`, `stale_peer_names`). Any accidentally leaked
  Iroh tickets or API tokens are redacted before printing.

## Worker

The hub can provide numerical ranges without any SSH access. Use a private copy
of the hub ticket and start the local tunnel unless the machine is the hub itself.

```sh
lts-fleet hub ~/.config/leftafewthingsout/hub_ticket.txt 7420
```

In a second terminal, start the [CPU worker](../worker-rs/README.md) or
[GPU worker](../gpu-rs/README.md). Each device should have a distinct peer
name, and each process its own state directory. Keep the checkpoint directory
across restarts. Reusing a worker's configuration resumes a partial lease.

## Optional SSH transport

An initial login on the worker is required. The SSH server must already accept
connections on 127.0.0.1 port 22 and have a trusted account set up. Run this
command from a private directory on the worker with a new output filename.

```sh
lts-fleet offer-ssh ./worker-ssh.ticket
```

This exposes the existing SSH service over Iroh. SSH host verification and
account authentication still apply. The ticket identifies this particular
listener. A newly generated endpoint after restart requires its new ticket.

Transfer just the ticket file privately to the coordinator. On the coordinator,
choose a free loopback port for each machine.

```sh
lts-fleet ssh ./worker-ssh.ticket 7422
```

From another terminal, connect using the host's existing trusted name.

```sh
ssh -o HostKeyAlias=worker.example -o StrictHostKeyChecking=yes -p 7422 account@127.0.0.1
```

Replace the alias and account with the worker's real known-hosts entry and
account. If the endpoint cannot bind, the client cannot create the tunnel.
The hub's heartbeat channel does not provide remote command execution.

## Startup checks and ticket handling

From the repository root, build with
`cargo build --offline --release --manifest-path lts_harness/fleet-rs/Cargo.toml`.
The earlier shorter build path assumes the current directory is `lts_harness`.
The Rust launcher does not bundle `dumbpipe`; install a compatible version that
supports `listen-tcp --host` and `connect-tcp --addr` before using it.

Ticket files must be regular files, at most 8 KiB including whitespace, containing
one alphanumeric `endpoint…` ticket of 50–4096 characters. On Unix, input files
must not grant any group or other permissions; use mode 0600. New SSH ticket files
are created with mode 0600 and never overwrite an existing path. Their parent
directory must already exist. Keep that directory private as well.

`Opening … tunnel` announces a launch attempt, not a successful connection.
After opening a hub tunnel, verify `http://127.0.0.1:7420/health` from the worker
before starting compute. If a process already occupies the selected local port,
choose another port and configure the worker's `LTS_HUB` URL to match. On the hub
machine itself, connect directly to the already-running hub rather than starting
a competing tunnel on its port. SSH readiness is established by the normal SSH
connection with host-key verification, not by the launch message.

Raw `dumbpipe` output is intentionally suppressed because it can contain private
keys. Only validated endpoint tickets from its stderr are saved in `offer-ssh`
mode. A changed output format may prevent ticket discovery; no successful ticket
save is claimed in that case. Do not paste raw debug logs into shared channels.
The underlying `connect-tcp` interface requires its ticket as a process argument,
so it can be visible to sufficiently privileged local process inspection. Use a
trusted local account/machine; this launcher does not hide argv from the OS.

A stopped listener invalidates the usefulness of its saved ticket until that same
endpoint is available again. `offer-ssh` starts a fresh endpoint and requires a new
output file each time; do not silently reuse a previous listener's ticket.

## Persistent SSH listener for supervision

On Linux or macOS, `serve-ssh` reuses a privately stored endpoint identity across
restarts and atomically refreshes its ticket:

```sh
lts-fleet serve-ssh "$HOME/.config/leftafewthingsout/worker-ssh"
```

The directory is created privately if absent. An existing directory must be owned
by the invoking user, have no group/other access (0700), and not be a symlink.
The launcher generates 32 random bytes from the OS random source on first use and
stores their hexadecimal form in `iroh_secret.key`, mode 0600. It validates and
reuses that file thereafter; malformed identities cause failure rather than silent
rotation. The secret is passed to `dumbpipe` only through its `IROH_SECRET`
environment, never through arguments or logs. Treat the service directory as
private identity material and back it up securely. Do not copy its secret to the
coordinator; transfer only `ssh_ticket.txt` privately.

`ssh_ticket.txt` is refreshed using a new 0600 temporary file, file sync, atomic
rename and directory sync whenever a valid endpoint ticket is emitted. The
endpoint identity stays stable, but ticket routing information may change: prefer
the most recently refreshed ticket. A retained ticket file does not certify that
the listener is currently running. An advisory lock prevents two launchers from
using the same directory concurrently.

Run the command in the foreground under your existing supervisor. For systemd,
use an absolute executable path and directory in `ExecStart`, set the intended
unprivileged `User`, `Restart=on-failure`, `RestartSec=3`, and keep
`KillMode=control-group` so both launcher and dumbpipe stop together. SSH must
already listen on `127.0.0.1:22`. Supervision supplies restart policy; the launcher
does not daemonize or alter SSH configuration. Avoid running the same stored
identity on multiple machines simultaneously.

The original `offer-ssh NEW-ticket-file` remains the one-off mode. `serve-ssh`
provides persistent identity management; it does not alter the hub/ssh client
modes or grant any SSH account permissions. As with other modes, privileged local
process inspection may read a process environment, so use a trusted local account.

## Persistent control transport without SSH

`serve-control DIRECTORY` uses the same identity storage, permissions, exclusive
lock and atomic ticket refresh as `serve-ssh`, but forwards only to
`127.0.0.1:7461`. It does not expose port 22 or launch an SSH server. Start the
intended local control service on port 7461 first, then launch:

```sh
lts-fleet serve-control "$HOME/.config/leftafewthingsout/worker-control"
```

Files are `DIRECTORY/iroh_secret.key` (private stable identity),
`DIRECTORY/control_ticket.txt` (share only this ticket privately), and
`DIRECTORY/service.lock`. Use a dedicated directory per listener. The launcher
only transports the existing service; its authentication and permitted operations
remain the responsibility of that service.

On the coordinator, after privately receiving the ticket file:

```sh
lts-fleet control ./worker-control.ticket 7462
```

The optional client port defaults to 7462 and binds only to `127.0.0.1`. Connect
the control client to `127.0.0.1:7462`; no SSH login is involved. `control` accepts
a ticket **file path**, not inline ticket contents. A successful TCP preflight
confirms only that something listens on the target port; it does not authenticate
or verify the control protocol. Supervise this listener with the same restart and
whole-process-group shutdown settings described above.
