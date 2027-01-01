# Restricted Linux worker control

Dependency-free Rust service. Compile with `cargo build --offline`.
Invocation: `lts-worker-control /absolute/path/to/0600-token`.

The token file must contain exactly 64 hexadecimal ASCII characters, optionally
followed by one newline. It must be a regular file, mode 0600, owned by the
service user, with one hard link. Symlink path components and final symlinks are
rejected. The service reads the token once; rotation requires its restart.

Binds only 127.0.0.1:7461. Expose this loopback port through the intended dumbpipe
transport separately. One request per TCP connection:

    <token> status\n
    <token> start\n
    <token> stop\n
    <token> restart\n

Only `/usr/bin/systemctl --user` and the fixed `lts-jacob-worker.service` unit
are permitted. No shell, executable name, unit name, or arguments come from the
request. Operations are serialized; concurrent operations receive `ERR busy`.
There are at most 16 connections, 96 request bytes, short socket deadlines, and
a 15-second systemctl timeout with process-group cleanup. A timeout does not
cancel a job already accepted by systemd; inspect status before retrying.

Status returns a fixed allowlist of ActiveState values plus numeric-only
progress extracted from `~/.local/share/lts-jacob/state/lease.json`. Arbitrary
JSON text, keys outside the allowlist, strings, command diagnostics and token
material are never returned or logged. Missing/unusable progress is reported
as unavailable. The lease file is read-only and limited to 64 KiB.

No systemd unit, credential, transport configuration, deployment, or service
launch is performed by this crate. The service refuses to run outside Linux;
macOS compilation only checks the source, not Linux runtime behavior.
