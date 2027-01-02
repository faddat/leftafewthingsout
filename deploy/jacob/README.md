# Jacob systemd user service templates

Templates only: nothing is installed, enabled, started, or deployed by creating
these files. All core units target the user's `default.target`, log to
`journal`, enforce `MemoryMax=` limits, and restart after `RestartSec=5` with
`StartLimitIntervalSec=300` and `StartLimitBurst=10` to prevent unbounded
crash loops. Explicit `systemctl --user stop` still stops them.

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

## Parameterization (`jacob.env`)

Every service unit in this directory loads optional overrides from
`~/.config/leftafewthingsout/jacob.env`
(`EnvironmentFile=-%h/.config/leftafewthingsout/jacob.env`) while retaining
sensible built-in defaults (`127.0.0.1:7420`, `LTS_HARD_TEMP_C=85`,
`LTS_WORKER_THREADS=24`, `LTS_AUTOTUNE=1`, `LTS_WORKER_SPAN=50000000`).

Copy the template to customize peer names, hub port, state paths, thread caps,
or thermal thresholds without editing the unit files:

```sh
install -D -m 0600 deploy/jacob/jacob.env.example ~/.config/leftafewthingsout/jacob.env
```

Systemd does not expand `%h` or `$HOME` inside `EnvironmentFile=`; always use
absolute paths when uncommenting path overrides. If you relocate writable state
outside `~/.local/share/lts-jacob`, add a drop-in (`systemctl --user edit ...`)
to extend `ReadWritePaths=`. Never place tickets, tokens, or private keys in
`jacob.env`.

The worker defaults to `LTS_WORKER_THREADS=24` (`LTS_THREADS`) as its maximum,
`LTS_AUTOTUNE=1` to adapt concurrency, and `LTS_HARD_TEMP_C=85` as its hard
thermal cutoff. Heartbeats identify `jacob-asrock-z690mitx` by default;
requested leases span 50,000,000 values.

Dependency ordering starts the hub tunnel before the worker and local control
before the inbound Iroh endpoint. `Wants`, rather than lifetime coupling, keeps
checkpointed work and recovery independently restartable. Ordering is not a
readiness guarantee: the existing processes fail/retry if a required listener
is not ready, with service restart providing recovery. `lts-fleet serve-control`
forwards only to local port 7461. The hub tunnel binds local port 7420
(`LTS_HUB_PORT`).

The services retain access to the user bus needed by local control; they use
no `User=` directive because these are user units. `default.target` is the user
session target. Persisting them across logout additionally requires an existing
linger policy; these templates do not change account or system policy.

## Unattended worker BIOS and OS hardening

Apply these host-level safeguards before leaving Jacob or any dedicated worker
unattended:

- **BIOS / UEFI power recovery**: set `Restore on AC Power Loss` to `Power On`
  (and disable Fast Boot if PCIe/GPU enumeration is flaky on cold boot) so the
  machine boots back into the swarm automatically after a power outage.
- **Disable sleep, suspend, and hibernate**: prevent idle timeouts or desktop
  power managers from halting active leases:
  ```sh
  sudo systemctl mask sleep.target suspend.target hibernate.target hybrid-sleep.target
  ```
- **Enable systemd user linger**: allow user units under `default.target` to
  start at boot and survive SSH logouts:
  ```sh
  sudo loginctl enable-linger "$USER"
  loginctl show-user "$USER" -p Linger
  ```
- **Hardware / systemd watchdog timer**: verify `/dev/watchdog` is available
  and configure `/etc/systemd/system.conf.d/99-watchdog.conf` with
  `RuntimeWatchdogSec=60s` and `RebootWatchdogSec=10min` (then
  `sudo systemctl daemon-reexec`) so kernel lockups trigger a clean reboot.
- **Thermal limit (`LTS_HARD_TEMP_C=85`)**: keep `LTS_HARD_TEMP_C=85` (or
  lower for cramped ITX enclosures) set in the units / `jacob.env`, and verify
  `sensors` reports CPU package temperatures accurately so `lts-worker`
  throttles before hitting silicon TJmax.
- **Journal disk caps**: install
  [journald-lafto.conf.example](../hub/journald-lafto.conf.example) to
  `/etc/systemd/journald.conf.d/99-lafto.conf` and restart `systemd-journald`
  so `StandardOutput=journal` logs cannot fill the NVMe boot drive.
- **Verify units before enabling**:
  ```sh
  systemctl --user daemon-reload
  systemd-analyze --user verify \
    ~/.config/systemd/user/lts-jacob-hub.service \
    ~/.config/systemd/user/lts-jacob-worker.service \
    ~/.config/systemd/user/lts-jacob-control.service \
    ~/.config/systemd/user/lts-jacob-iroh.service \
    ~/.config/systemd/user/lts-jacob-opencl.service \
    ~/.config/systemd/user/lts-jacob-sampler.service \
    ~/.config/systemd/user/lts-jacob-odd.service
  ```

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
directory (`LTS_OPENCL_LIB_DIR` / `LTS_OPENCL_ICD_DIR`). For a system
installation, set `LTS_OPENCL_LIB_DIR=` and
`LTS_OPENCL_ICD_DIR=/etc/OpenCL/vendors` in `jacob.env`. Check `clinfo -l`
under the same environment before enabling the service. Use a separate GPU
state directory (`LTS_GPU_STATE`) and preserve its peer name (`LTS_GPU_PEER`).

The sampler runs as the logged-in user outside the worker's restricted
mount namespace. It reads accessible Intel DRM engine counters every five
seconds. No elevated permissions are needed. The worker ignores samples
older than 20 seconds. These are engine estimates, not total device busy.

The odd mixed service is specific to Jacob's CPU layout and 62 GiB host.
It requires 40 GiB available before table construction and sets
`MemoryMax=36G` with `LTS_HARD_TEMP_C=85`. It searches pairs offset by 1023
from Onnig's mixed search (`LTS_MIXED_OFFSET=1023`). Do not reuse Onnig's
checkpoints.
