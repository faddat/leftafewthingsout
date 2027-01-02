# `lts-worker-control` (`control-rs`)

Restricted loopback-only authenticated Linux control daemon for a single fixed systemd user service (`lts-jacob-worker.service`). Uses only `std` and `lafto-protocol`. No shell is ever invoked.

## Build

From `lts_harness/`:

```sh
cargo build --release --offline -p lts-worker-control
```

## Invocation & Environment Variables

```sh
lts-worker-control /absolute/path/to/0600-token
```

| Variable | Required | Description |
| --- | --- | --- |
| `HOME` | Yes (must be absolute) | Locates read-only worker progress file at `$HOME/.local/share/lts-jacob/state/lease.json`. |
| `LTS_CONTROL_PREV_TOKEN` | No | Optional absolute path to a second private `0600` token file accepted alongside the primary token for zero-downtime key rotation. |

Binds only `127.0.0.1:7461`. Expose this loopback port separately over the intended Iroh/dumbpipe tunnel.

## Wire Protocol

One request per TCP connection, newline-terminated, up to `256` bytes (`MAX_REQUEST`):

```text
<64-hex-token> <action> ts=<unix_secs> nonce=<16..64-hex>\n
<64-hex-token> <action>\n
```

- **Allowed actions**: `status`, `start`, `stop`, `restart`.
- **Replay protection (recommended)**: When `ts=` and `nonce=` are provided, the server enforces:
  - `|now - ts| <= 30` seconds (`MAX_CLOCK_SKEW_SECS = 30`);
  - `nonce` is 16–64 ASCII hex characters (case-insensitively normalized);
  - uniqueness across a bounded `4096`-entry FIFO ring (`ReplayGuard`).
- **Backwards compatibility**: Legacy `<64-hex-token> <action>\n` requests without `ts=`/`nonce=` remain accepted. Partial or malformed replay fields are rejected with `ERR invalid-replay`.
- **Responses**:
  - Success: `OK state=<ActiveState> progress=<fields|unavailable>\n` (for `status`) or `OK action=<action>\n` (for `start`/`stop`/`restart`).
  - Errors: `ERR unauthorized`, `ERR request-limit`, `ERR invalid-action`, `ERR invalid-replay`, `ERR stale-timestamp`, `ERR replay-nonce`, `ERR clock-unavailable`, `ERR busy`, `ERR systemctl-failed`, `ERR timeout operation-may-still-be-pending`, `ERR systemctl-unavailable`.

## Safety & Security Guarantees

- **Zero non-test `unwrap`/`expect`**: `#![deny(clippy::unwrap_used, clippy::expect_used)]` across all production code.
- **Constant-time authentication & zero-downtime rotation**: Token verification uses `lafto_protocol::security::ct_eq` and evaluates both the current token and optional `LTS_CONTROL_PREV_TOKEN` without short-circuiting (`cur_ok | prev_ok`).
- **Strict token file validation**: Both primary and previous token paths must be absolute, contain no `..` components, contain no symlinks in any path component, open with `O_NOFOLLOW`, be regular files with mode `0600`, be owned by the effective UID (`geteuid()`), have `nlink == 1`, and contain exactly 64 ASCII hex characters with an optional trailing LF.
- **Memory zeroization**: Token arrays (`ControlTokens`) and incoming request buffers (`ZeroizingBytes`) overwrite their bytes with zeroes on `Drop`.
- **Fixed execution & resource bounds**: Executes only `/usr/bin/systemctl --user` on `lts-jacob-worker.service` with no user-controlled arguments; serializes operations via a mutex (`ERR busy` on contention); caps concurrent connections at `16`; enforces 2-second socket read/write deadlines, a 3-second request read deadline, and a 15-second `systemctl` timeout with process-group cleanup (`pgid > 1`). A timeout does not cancel a job already accepted by systemd—inspect `status` before retrying.
- **Minimal status disclosure**: Returns only an allowlisted `ActiveState` and allowlisted non-negative integer fields (`start`, `end`, `next`, `cursor`, `f`, `start_f`, `end_f`, `range_start`, `range_end`, `checked`, `completed`, `processed`, `lease_start`, `lease_end`) from `lease.json` (opened `O_NOFOLLOW`, capped at 64 KiB). Arbitrary JSON, strings, command output, and token material are never logged or returned.
- **Platform**: Refuses to run outside Linux; macOS compilation checks the source and runs the unit tests.

## Testing

Run all 9 unit tests offline from `lts_harness/`:

```sh
cargo test --offline -p lts-worker-control
```

Covers token format validation, private file/mode/symlink/hardlink/traversal rejection, `LTS_CONTROL_PREV_TOKEN` rotation loading, constant-time token comparison, legacy and replay-protected request parsing, `ReplayGuard` ±30s skew and FIFO ring eviction, allowlisted progress extraction, and end-to-end `handle_stream` auth/replay/rotation/backwards-compatibility behavior.
