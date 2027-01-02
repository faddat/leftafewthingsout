# macOS `launchd` LaunchAgent templates

These plist templates supervise the three local LeftAFewThingsOut services on macOS
using per-user `launchd` LaunchAgents:

| Label | Purpose | Loopback Port |
| --- | --- | --- |
| `com.faddat.lafto.hub-tunnel` | Supervises the `lts-fleet` / `dumbpipe` Iroh tunnel to the work hub | `127.0.0.1:7420` |
| `com.faddat.lafto.worker` | Adaptive macOS lease worker (`LTS_MAC_ADAPTIVE=1`, `LTS_HARD_TEMP_C=85`) | connects to `:7420` |
| `com.faddat.lafto.visualizer` | Local swarm dashboard (`swarm-visualizer --port 7431`) | `127.0.0.1:7431` |

No secrets, Iroh tickets, or API keys are embedded in these plists. `lts-fleet`
enforces `0600` permissions on `~/.config/leftafewthingsout/hub_ticket.txt` and
suppresses raw `dumbpipe` stderr so private keys or tickets are never written to logs.

## 1. Prerequisites

Build and install the release binaries into `~/.local/bin`:

```sh
cargo build --release --locked -p swarm-visualizer -p lts-worker -p lts-fleet
mkdir -p "$HOME/.local/bin"
install -m 0755 target/release/swarm-visualizer "$HOME/.local/bin/swarm-visualizer"
install -m 0755 target/release/lts-worker "$HOME/.local/bin/lts-worker"
install -m 0755 target/release/lts-fleet "$HOME/.local/bin/lts-fleet"
```

Also ensure `dumbpipe` is installed in `~/.local/bin/dumbpipe` (or Homebrew `PATH`),
and provision your private hub ticket (mode `0600`) outside the repository:

```sh
mkdir -p -m 0700 \
  "$HOME/.config/leftafewthingsout" \
  "$HOME/Library/Application Support/leftafewthingsout/worker-state" \
  "$HOME/Library/Application Support/leftafewthingsout/visualizer" \
  "$HOME/Library/Logs/leftafewthingsout"
chmod 0600 "$HOME/.config/leftafewthingsout/hub_ticket.txt"
```

## 2. Install templates into `~/Library/LaunchAgents`

`launchd` does not expand `~` or `$HOME` inside plist strings, so substitute `__HOME__`
when installing (and optionally set `LTS_PEER` in `com.faddat.lafto.worker.plist` to
a stable machine label such as `$(scutil --get LocalHostName)`):

```sh
mkdir -p "$HOME/Library/LaunchAgents"
for plist in com.faddat.lafto.hub-tunnel.plist com.faddat.lafto.worker.plist com.faddat.lafto.visualizer.plist; do
  sed "s|__HOME__|$HOME|g" "deploy/macos/$plist" > "$HOME/Library/LaunchAgents/$plist"
  chmod 0600 "$HOME/Library/LaunchAgents/$plist"
  plutil -lint "$HOME/Library/LaunchAgents/$plist"
done
```

## 3. Load and unload with `launchctl`

### Load (start now and at login)

Classic `launchctl load` syntax:

```sh
launchctl load -w "$HOME/Library/LaunchAgents/com.faddat.lafto.hub-tunnel.plist"
launchctl load -w "$HOME/Library/LaunchAgents/com.faddat.lafto.worker.plist"
launchctl load -w "$HOME/Library/LaunchAgents/com.faddat.lafto.visualizer.plist"
```

Or modern macOS `bootstrap` syntax:

```sh
UID_NUM="$(id -u)"
launchctl bootstrap "gui/$UID_NUM" "$HOME/Library/LaunchAgents/com.faddat.lafto.hub-tunnel.plist"
launchctl bootstrap "gui/$UID_NUM" "$HOME/Library/LaunchAgents/com.faddat.lafto.worker.plist"
launchctl bootstrap "gui/$UID_NUM" "$HOME/Library/LaunchAgents/com.faddat.lafto.visualizer.plist"
```

### Unload (stop and disable)

Classic `launchctl unload` syntax:

```sh
launchctl unload -w "$HOME/Library/LaunchAgents/com.faddat.lafto.worker.plist"
launchctl unload -w "$HOME/Library/LaunchAgents/com.faddat.lafto.visualizer.plist"
launchctl unload -w "$HOME/Library/LaunchAgents/com.faddat.lafto.hub-tunnel.plist"
```

Or modern `bootout` syntax:

```sh
UID_NUM="$(id -u)"
launchctl bootout "gui/$UID_NUM/com.faddat.lafto.worker"
launchctl bootout "gui/$UID_NUM/com.faddat.lafto.visualizer"
launchctl bootout "gui/$UID_NUM/com.faddat.lafto.hub-tunnel"
```

### Check status and verify endpoints

```sh
launchctl list | grep com.faddat.lafto
launchctl print "gui/$(id -u)/com.faddat.lafto.visualizer"
curl -fsS http://127.0.0.1:7420/health
open http://127.0.0.1:7431
```

## 4. Log inspection and rotation

All agents write stdout and stderr to `~/Library/Logs/leftafewthingsout/` with umask `0077`:

```sh
tail -f "$HOME/Library/Logs/leftafewthingsout/"*.log
```

To enable automatic size-based log rotation via macOS `newsyslog`, create
`/etc/newsyslog.d/leftafewthingsout.conf` (replacing `<user>` with your macOS username):

```text
# logfilename                                                      [owner:group]  mode count size  when flags
/Users/<user>/Library/Logs/leftafewthingsout/visualizer.out.log    <user>:staff   600  5     5120  *    GN
/Users/<user>/Library/Logs/leftafewthingsout/visualizer.err.log    <user>:staff   600  5     5120  *    GN
/Users/<user>/Library/Logs/leftafewthingsout/worker.out.log        <user>:staff   600  5     10240 *    GN
/Users/<user>/Library/Logs/leftafewthingsout/worker.err.log        <user>:staff   600  5     5120  *    GN
/Users/<user>/Library/Logs/leftafewthingsout/hub-tunnel.out.log    <user>:staff   600  5     2048  *    GN
/Users/<user>/Library/Logs/leftafewthingsout/hub-tunnel.err.log    <user>:staff   600  5     2048  *    GN
```

Test the rotation rule without modifying files:

```sh
sudo newsyslog -n -v -f /etc/newsyslog.d/leftafewthingsout.conf
```
