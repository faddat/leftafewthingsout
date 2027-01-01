# Private Iroh connections

Build with `cargo build --release --manifest-path fleet-rs/Cargo.toml`. Put
`fleet-rs/target/release/lts-fleet` and `dumbpipe` on PATH. Keep the foreground
process running for the lifetime of the connection. No ticket is stored in Git.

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
