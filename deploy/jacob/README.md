# Jacob systemd user service templates

Templates only: nothing is installed, enabled, started, or deployed by creating
these files. All four target the user's `default.target` and restart after ten
seconds on unexpected exits, including successful transport termination.
Explicit `systemctl --user stop` still stops them.

Before installation, provision these under the service user's home:

- `.local/share/lts-jacob/` and `state/`: user-owned, mode 0700.
- `.local/share/lts-jacob/bin/`: executable `lts-fleet`, `lts-worker`, `lts-worker-control`.
- `.local/bin/dumbpipe`: compatible executable, available through the unit PATH.
- `.config/leftafewthingsout/hub_ticket.txt`: existing valid hub ticket, mode 0600.
- `.local/share/lts-jacob/token`: privately provisioned control token, mode 0600.
- `endpoint/`, if precreated, must be user-owned mode 0700 and not a symlink.
  `lts-fleet` can create it and retains its private identity across restarts.

No ticket, token, or private key is embedded in these templates. Preserve the
state, token, and endpoint identity when updating binaries; never clone active
worker checkpoints. The runtime directory must exist before systemd applies
`ReadWritePaths`. `ProtectSystem=strict` and `ProtectHome=read-only` limit writes
to the runtime directory; private credential directories are inaccessible.
The user manager must support the configured filesystem namespace protections;
validate on Jacob with `systemd-analyze --user verify` before enabling.

The worker uses `LTS_THREADS=24` as its maximum and `LTS_AUTOTUNE=1` to adapt the
actual concurrency. Heartbeats identify `jacob-asrock-z690mitx`; requested leases span
50,000,000 values. Existing worker thermal and pressure limits still apply.

Dependency ordering starts the hub tunnel before the worker and local control
before the inbound Iroh endpoint. `Wants`, rather than lifetime coupling, keeps
checkpointed work and recovery independently restartable. Ordering is not a
readiness guarantee: the existing processes fail/retry if a required listener
is not ready, with service restart providing recovery. `lts-fleet serve-control`
forwards only to local port 7461. The hub tunnel binds local port 7420.

The services retain access to the user bus needed by local control; they use
no `User=` directive because these are user units. `default.target` is the user
session target. Persisting them across logout additionally requires an existing
linger policy; these templates do not change account or system policy.

## Control from a trusted coordinator

Keep the endpoint private key on Jacob. Copy only the generated
`endpoint/control_ticket.txt` and the separately provisioned token through
a trusted channel, with private permissions and outside the checkout.
The ticket identifies the Iroh endpoint. The token authorizes worker actions.

On a host with the required network access, keep the first process running
and run the second command in a separate terminal.

```sh
lts-fleet control /private/path/control_ticket.txt 7462
lts-control-client /private/path/token status
```

If the coordinator cannot bind an Iroh endpoint, the first process can
run on a trusted Linux bridge. Forward the bridge's loopback port 7462
to the coordinator over a host-verified SSH connection before using the
second command. Keep the token on the coordinator. Trust the bridge as
part of the control path because it terminates the Iroh connection.

The worker accepts only status, start, stop and restart. Check status after
an uncertain response. A successful start means systemd accepted the
request. Confirm that the lease cursor advances before reporting work.

## Optional Jacob accelerators

The OpenCL service expects a working Intel compute runtime and compiler.
Jacob uses a user-local ICD in `intel-v26/vendors` relative to the worker
directory. For a system installation remove the two runtime path overrides.
Check `clinfo -l` under the same environment before enabling the service.
Use a separate GPU state directory and preserve its peer name.

The sampler runs as the logged-in user outside the worker's restricted
mount namespace. It reads accessible Intel DRM engine counters every five
seconds. No elevated permissions are needed. The worker ignores samples
older than 20 seconds. These are engine estimates, not total device busy.

The odd mixed service is specific to Jacob's CPU layout and 62 GiB host.
It requires 40 GiB available before table construction. It searches pairs
offset by 1023 from Onnig's mixed search. Do not reuse Onnig's checkpoints.
