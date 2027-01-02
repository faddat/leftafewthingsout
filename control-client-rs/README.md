# `lts-control-client` (`control-client-rs`)

Minimal loopback client for sending a single authenticated worker control operation through an existing Iroh TCP tunnel to `lts-worker-control`. Uses only `std` and `lafto-protocol`. Supported on Linux and macOS.

## Build

From `lts_harness/`:

```sh
cargo build --release --offline -p lts-control-client
```

## CLI Usage

```sh
lts-control-client TOKEN_PATH status|start|restart|stop [PORT]
lts-control-client --help
```

| Argument | Default | Description |
| --- | --- | --- |
| `TOKEN_PATH` | *(required)* | Path to a private `0600` file containing the 64-character hex authentication token (optional trailing LF). |
| `OPERATION` | *(required)* | One of `status`, `start`, `restart`, or `stop`. |
| `PORT` | `7462` | Loopback TCP port (`1..=65535`) on `127.0.0.1` exposed by the local Iroh tunnel. |

## Environment Variables

None required. Tokens are never read from CLI arguments or environment variables; they are read exclusively from the validated `TOKEN_PATH` file.

## Features & Wire Format

- Always connects strictly to `127.0.0.1:<PORT>`; never launches a tunnel or connects automatically during build.
- **Fresh replay protection on every request**: Reads 16 random bytes from `/dev/urandom` (encoded as 32 lowercase hex characters) and the current UNIX timestamp in seconds, transmitting:
  ```text
  <64-hex-token> <operation> ts=<unix_secs> nonce=<32-hex>\n
  ```
- Requires a single newline-terminated UTF-8 `OK ` acknowledgement within a **1 MiB** response limit and a **10-second** overall deadline.

## Safety & Security Guarantees

- **Zero non-test `unwrap`/`expect`**: `#![deny(clippy::unwrap_used, clippy::expect_used)]` across all production code.
- **Private token file enforcement**: Verifies `TOKEN_PATH` via `symlink_metadata` and `O_NOFOLLOW` open—must be a regular file, mode `0600`, owned by the effective UID (`geteuid()`), with `nlink == 1`, and identical `(dev, ino)` before and after opening. Intermediate directory symlinks are permitted; ACLs are not inspected.
- **Memory zeroization**: Both the loaded token and the assembled wire request are held in `ZeroizingBytes` buffers that zeroize on `Drop`.
- **Token-echo suppression**: Any server response containing the authentication token (exact match or any ASCII case variant) is suppressed and fails with an error so credentials are never printed.
- **Terminal escape sanitization**: Escapes Unicode/ASCII control characters (e.g., `\x1b`, `\x07`, `\x00`, `\x08`, C1 `\u{9b}`) via `char::escape_default` while preserving `\n`, `\r`, and `\t`, preventing terminal escape injection from untrusted responses. Invalid UTF-8 responses emit nothing and fail.
- **Timeout caveat**: A client timeout does not establish whether the remote operation was applied; inspect `status` before retrying.

## Testing

Run all 6 unit tests offline from `lts_harness/`:

```sh
cargo test --offline -p lts-control-client
```

Covers token byte/length/hex validation, `0600`/symlink/hardlink file invariants, fresh `/dev/urandom` nonce + `ts=` request generation, terminal control-character escaping, exact and case-variant token-echo suppression, response validation/1 MiB cap, and full `exchange_request` round-trips.
