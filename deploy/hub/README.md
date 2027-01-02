# Linux coordinator services

Install these user units only on the existing hub host. The hub reads the
existing coordinator credential from `~/.config/leftafewthingsout` and
keeps state in `~/oma_work` by default. Back up the state directory first.
Stop any previous coordinator before starting another instance.

Install the locked release build of `hub-rs` as `~/.local/bin/lafto-hub`
and `public-iroh-rs` as `~/.local/bin/lafto-public`. Install the units
here (`lafto-hub.service`, `lafto-private.service`, `lafto-backup.service`,
`lafto-backup.timer`) and [the public gateway](../../public-iroh-rs/lafto-public.service)
in `~/.config/systemd/user`, and install `backup-hub-state.sh` to
`~/.local/bin/backup-hub-state.sh` (mode `0700`).

The optional private transport requires `~/.local/bin/dumbpipe` and an
existing mode 0600 `~/.config/leftafewthingsout/hub-v2.env` containing
the separately provisioned `IROH_SECRET`. `lafto-private.service` keeps
`StandardOutput=null` and `StandardError=null` because `dumbpipe` can print
sensitive ticket material on startup. Never distribute this identity or
its ticket via the public release. The public gateway runs under a
different identity and only exposes its contributor routes.

## Parameterization (`hub.env`)

`lafto-hub.service`, `lafto-private.service`, and `lafto-backup.service` load
optional overrides from `~/.config/leftafewthingsout/hub.env`
(`EnvironmentFile=-%h/.config/leftafewthingsout/hub.env`) while preserving
built-in defaults (`127.0.0.1:7420`, `~/oma_work`). Copy the template when
customizing bind address, port, state directory, or backup encryption:

```sh
install -D -m 0600 deploy/hub/hub.env.example ~/.config/leftafewthingsout/hub.env
```

Systemd does not expand `%h` or `$HOME` inside `EnvironmentFile=`; use
absolute paths when uncommenting path overrides. Keep secrets out of
`hub.env` (keep `IROH_SECRET` in mode-0600 `hub-v2.env` and the coordinator
secret in mode-0600 `coordinator_secret.txt`).

## Scheduled atomic state backups

`lafto-backup.timer` runs `lafto-backup.service` every six hours (with a
5-minute randomized delay and `Persistent=true` catch-up). It invokes
`~/.local/bin/backup-hub-state.sh` to stage, SHA-256 checksum, tar+gzip,
and atomically publish snapshots of:

- `public_ledger.jsonl`
- `public_nodes.json`
- `public_submissions.jsonl`
- `iroh_work_leases.json`
- `public_leases.json`

Archives and `.sha256` sidecars are written with mode `0600` under
`~/.local/share/leftafewthingsout/backups` (configurable via
`LAFTO_BACKUP_DIR`), keeping the newest 48 archives by default
(`LAFTO_BACKUP_KEEP_COUNT`). Set `LAFTO_BACKUP_ENCRYPT=age` (with
`LAFTO_BACKUP_AGE_RECIPIENT`) or `LAFTO_BACKUP_ENCRYPT=gpg` (with
`LAFTO_BACKUP_GPG_RECIPIENT`) in `hub.env` to encrypt archives before
publishing or syncing offsite.

```sh
install -D -m 0700 deploy/hub/backup-hub-state.sh ~/.local/bin/backup-hub-state.sh
systemctl --user enable --now lafto-backup.timer
systemctl --user start lafto-backup.service   # verify a manual snapshot
```

## Log hygiene, NVMe caps, and unit verification

All non-secret units log to `journal` with `MemoryMax=` caps, `RestartSec=5`,
and `StartLimitIntervalSec=300` / `StartLimitBurst=10` (5 for backups) so
crash loops and memory leaks cannot destabilize the host. To prevent
long-running logs from filling NVMe disks, install the journald drop-in:

```sh
sudo install -D -m 0644 deploy/hub/journald-lafto.conf.example \
  /etc/systemd/journald.conf.d/99-lafto.conf
sudo systemctl restart systemd-journald
journalctl --disk-usage
```

Validate user units before enabling or reloading:

```sh
systemctl --user daemon-reload
systemd-analyze --user verify \
  ~/.config/systemd/user/lafto-hub.service \
  ~/.config/systemd/user/lafto-private.service \
  ~/.config/systemd/user/lafto-backup.service \
  ~/.config/systemd/user/lafto-backup.timer
```

## Unattended hub BIOS and OS hardening

For unattended 24/7 operation on a dedicated Linux host:

- **BIOS / UEFI power recovery**: enable `Restore on AC Power Loss` (Power On)
  so the coordinator recovers automatically after power outages.
- **Disable sleep / suspend / hibernate**: mask power-saving targets so an
  idle console never pauses the hub:
  ```sh
  sudo systemctl mask sleep.target suspend.target hibernate.target hybrid-sleep.target
  ```
- **Session persistence across reboots without login**: enable systemd user
  linger for the service account:
  ```sh
  sudo loginctl enable-linger "$USER"
  loginctl show-user "$USER" -p Linger
  ```
- **Hardware / systemd watchdog timer**: enable the system hardware watchdog
  in `/etc/systemd/system.conf.d/99-watchdog.conf` (e.g., `RuntimeWatchdogSec=60s`,
  `RebootWatchdogSec=10min`) after verifying `/dev/watchdog` support so kernel
  hangs trigger an automatic reboot.
- **Thermal guard**: if this host also runs local `lts-worker` jobs, keep
  `LTS_HARD_TEMP_C=85` configured so sustained compute stays within safe
  package temperatures.

Check the public invite after changing the relay, identity, or networking
configuration.
