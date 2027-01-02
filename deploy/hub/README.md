# Linux coordinator services

Install these user units only on the existing hub host. The hub reads the
existing coordinator credential from `~/.config/leftafewthingsout` and
keeps state in `~/oma_work`. Back up the state directory first. Stop any
previous coordinator before starting another instance.

Install the locked release build of `hub-rs` as `~/.local/bin/lafto-hub`
and `public-iroh-rs` as `~/.local/bin/lafto-public`. Install the two units
here and [the public gateway](../../public-iroh-rs/lafto-public.service)
in `~/.config/systemd/user`. Enable the units in the user's systemd manager.

The optional private transport requires `~/.local/bin/dumbpipe` and an
existing mode 0600 `~/.config/leftafewthingsout/hub-v2.env` containing
the separately provisioned IROH_SECRET. It suppresses output because
dumbpipe can print sensitive data. Never distribute this identity or
its ticket via the public release. The public gateway runs under a
different identity and only exposes its contributor routes.

User units start with the user manager. Verify session persistence separately
if the host must serve contributors before login. Check the public invite
after changing the relay, identity or networking configuration.
