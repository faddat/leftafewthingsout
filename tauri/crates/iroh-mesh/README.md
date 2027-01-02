# iroh-mesh (Rust)

Native Iroh QUIC mesh for the **Tauri** app (`tauri/`). A Tauri build for Android / iOS / desktop cannot
ship a Python runtime or a separate `dumbpipe` executable, so the mesh is linked in natively. It is
wire-compatible with the hub's existing `dumbpipe listen-tcp --host 127.0.0.1:7420` deployment
(dumbpipe v0.40.4 = `iroh` 1.7 + `iroh-tickets` 1.0):

| Piece | Replaces | Notes |
|---|---|---|
| `ticket.rs` | `join.bash` ticket regex gate | strict `endpoint…` validation (`36..=1024` bytes), legacy `node…` (iroh 0.x) → actionable error, `redact()` for logs |
| `node.rs` | `IROH_SECRET` / `hub_iroh_secret.key` | same 64-hex identity file (`0600`) so a ticket is stable across restarts; `TransportDiagnostics` / `TransportKind` |
| `http.rs` | `dumbpipe connect-tcp` + curl | one HTTP/1.1 request per Iroh bidi stream (`hello` handshake on `DUMBPIPEV0`, none on `/lafto/hub/1`), strict framing/chunk bounds, `X-Request-Id` propagation |
| `tunnel.rs` | `dumbpipe connect-tcp` / `listen-tcp` | `TcpTunnel::bind` + `serve` (connect side), `serve_gateway` (listen side); loopback-only, `ReconnectBackoff`, `TunnelDiagnosticsHandle` |
| `lafto-iroh` | the `dumbpipe` binary | `ticket`, `http`, `probe` (`diag`/`diagnostics`), `connect-tcp`, `listen-tcp`, `info` |

```bash
cargo test -p iroh-mesh                       # unit + loopback end-to-end tests (both wire modes)
cargo run -p iroh-mesh --bin lafto-iroh -- ticket --json
cargo run -p iroh-mesh --bin lafto-iroh -- probe @/private/path/hub.ticket --json
cargo run -p iroh-mesh --bin lafto-iroh -- connect-tcp @/private/path/hub.ticket --addr 127.0.0.1:17420
```

## `lafto-iroh probe`

`lafto-iroh probe` (aliases: `diag`, `diagnostics`) dials a hub ticket without sending an HTTP
payload and prints structured transport telemetry — whether the selected path is **direct** or
**relayed**, its RTT, remote address, remote endpoint ID, ALPN, connect latency, and reconnect
count — while always redacting the raw ticket and never printing secret keys:

```bash
lafto-iroh probe @/private/path/hub.ticket [--mode lafto|dumbpipe] [--timeout 15] [--json]
```

Prefer passing `@FILE` (a non-empty regular UTF-8 file with mode `0600`, single hard link, no
symlink, ≤ 16 KiB) to `probe`, `http`, `connect-tcp`, and `info` so raw tickets stay out of
command-line arguments and shell history.

## HTTP, chunk, and stream bounds

All HTTP requests, responses, and proxied tunnel heads enforce strict framing and I/O limits
(`http.rs`, `tunnel.rs`, `ticket.rs`) and reject CRLF header injection / malformed framing before
opening streams:

| Constant | Default | Purpose |
|---|---:|---|
| `MAX_REQUEST_LINE_BYTES` | 8 KiB | Maximum HTTP request or status line length |
| `MAX_HEADER_COUNT` | 100 | Maximum HTTP headers per request or response |
| `MAX_HEADER_BYTES` | 64 KiB | Maximum total HTTP header block (start line + headers + CRLF) |
| `MAX_REQUEST_BYTES` | 2 MiB | Maximum HTTP request body size |
| `MAX_RESPONSE_BYTES` | 16 MiB | Maximum buffered HTTP response body size |
| `MAX_CHUNK_SIZE` | 16 MiB | Maximum single chunk size for `Transfer-Encoding: chunked` |
| `MAX_CHUNK_COUNT` | 65,536 | Maximum chunks permitted in one chunked body |
| `MAX_TRAILER_HEADERS` | 32 | Maximum trailer headers following a terminal `0\r\n` chunk |
| `STREAM_IO_TIMEOUT` | 30 s | Per-operation idle timeout protecting against stalled streams |
| `TUNNEL_IO_TIMEOUT` | 120 s | Hard cap on a single tunnelled TCP connection |
| `ONLINE_TIMEOUT` | 5 s | Relay/address discovery wait before minting a ticket |
| `MIN_TICKET_LEN` / `MAX_TICKET_LEN` | 36 / 1024 B | Ticket string length bounds |

## `X-Request-Id` propagation

`http.rs` defines the canonical `REQUEST_ID_HEADER` (`x-request-id`) and validates values as
1–128 printable visible ASCII bytes (`0x21..=0x7e`, no whitespace or control characters):

- On direct mesh calls (`IrohHttpRequest::ensure_request_id` / `to_wire`), any existing valid
  `X-Request-Id` is preserved verbatim; missing or invalid values are replaced with a fresh
  random 128-bit lowercase hex ID (`generate_request_id`).
- On loopback TCP tunnels (`rewrite_proxied_http_request_head`), proxied HTTP request heads are
  validated against the bounds above and automatically injected with a valid `X-Request-Id` when
  absent so requests correlate end-to-end across `iroh-mesh`, `last-math-core`, `lts-tui`, and
  the hub.

## `ReconnectBackoff`

`tunnel.rs` provides `ReconnectBackoff`, an overflow-safe exponential backoff policy with
symmetric random jitter for reconnecting dropped QUIC sessions:

- `DEFAULT_BACKOFF_INITIAL`: `200 ms`
- `DEFAULT_BACKOFF_MAX`: `30 s`
- `DEFAULT_BACKOFF_MAX_ATTEMPTS`: `5`
- `DEFAULT_BACKOFF_JITTER_BPS`: `2500` (±25%)

`base_delay(attempt)` computes `min(initial * 2^attempt, max)` without overflowing, `delay`
applies bounded symmetric jitter (with a deterministic `delay_with_sample` hook for tests), and
retry loops cancel promptly when the caller's `CancellationToken` fires while incrementing
`reconnect_count`.

## `TransportDiagnostics`

`node.rs` exposes `TransportDiagnostics` (and `TransportKind`: `direct`, `relay`, `custom`,
`unknown`) via `TransportDiagnostics::from_connection`, `diagnostics_from_connection`, and
`MeshNode::connection_diagnostics`:

- `transport`, `is_direct`, `is_relay`: selected path classification
- `rtt_ms`: selected-path round-trip time estimate in milliseconds
- `remote_addr`: selected IP socket address or `relay:<url>`
- `remote_id`: remote peer's 64-char lowercase hex endpoint ID
- `reconnect_count`: cumulative reconnect attempts for the peer/tunnel

Running tunnels expose a thread-safe `TunnelDiagnosticsHandle` (`TcpTunnel::diagnostics_handle`)
whose `.snapshot()` and `.reconnect_count()` feed `lafto-iroh probe`, `last-math-core`, and
`lts-tui`.

## Security boundary

Security boundary is unchanged from the Python hub: nodes hold **zero** LLM API keys and **zero** SSH
submission keys; only the coordinator signs and submits. Tickets are routing info but are never logged
in full (`ticket::redact`), and both `TcpTunnel` and `serve_gateway` bind strictly to loopback.
