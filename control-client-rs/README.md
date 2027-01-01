# Local control client

Dependency-free Rust client for an existing Iroh TCP tunnel:

```text
lts-control-client TOKEN_PATH status|start|restart|stop [PORT]
```

Destination is always `127.0.0.1`, default port `7462`. It does not launch a
tunnel or connect automatically when built. The wire request is exactly
`<64-hex-token> <operation>\n`. The client requires a single newline-terminated
`OK` acknowledgement, limited to 1 MiB and a ten-second overall deadline.

Token files must be owned by the effective user, regular, mode exactly 0600,
and have one hard link. Final-component symlinks are refused using both
metadata validation and `O_NOFOLLOW`; inode/device identity is rechecked
on the opened descriptor. The token is exactly 64 hexadecimal characters,
with an optional final LF. No token is accepted from command arguments or
printed. A response echoing the token is suppressed; control characters
are escaped. Intermediate directory symlinks are permitted, while the
opened token itself must satisfy all checks. ACLs are not inspected.

Supported targets: Linux and macOS. Compile without network access:

```sh
cargo build --release --offline --manifest-path lts_harness/control-client-rs/Cargo.toml
```

Client timeouts do not establish whether a requested remote
operation was applied; inspect status before deciding whether to retry.
