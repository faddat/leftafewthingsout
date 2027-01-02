# iroh-mesh (Rust)

Native Iroh QUIC mesh for the **Tauri** app (`tauri/`). A Tauri build for Android / iOS / desktop cannot
ship a Python runtime or a separate `dumbpipe` executable, so the mesh is linked in natively. It is
wire-compatible with the hub's existing `dumbpipe listen-tcp --host 127.0.0.1:7420` deployment
(dumbpipe v0.40.4 = `iroh` 1.7 + `iroh-tickets` 1.0):

| Piece | Replaces | Notes |
|---|---|---|
| `ticket.rs` | `join.bash` ticket regex gate | strict `endpoint…` validation, legacy `node…` (iroh 0.x) → actionable error, `redact()` for logs |
| `node.rs` | `IROH_SECRET` / `hub_iroh_secret.key` | same 64-hex identity file (0600) so a ticket is stable across restarts |
| `http.rs` | `dumbpipe connect-tcp` + curl | one HTTP/1.1 request per Iroh bidi stream; `hello` handshake on `DUMBPIPEV0`, none on `/lafto/hub/1` |
| `tunnel.rs` | `dumbpipe connect-tcp` / `listen-tcp` | `TcpTunnel::bind` + `serve` (connect side), `serve_gateway` (listen side); loopback-only |
| `lafto-iroh` | the `dumbpipe` binary | `ticket`, `http`, `connect-tcp`, `listen-tcp`, `info` |

```bash
cargo test -p iroh-mesh                       # unit + loopback end-to-end tests (both wire modes)
cargo run -p iroh-mesh --bin lafto-iroh -- ticket --json
cargo run -p iroh-mesh --bin lafto-iroh -- connect-tcp endpoint… --addr 127.0.0.1:17420
```

Security boundary is unchanged from the Python hub: nodes hold **zero** LLM API keys and **zero** SSH
submission keys; only the coordinator signs and submits. Tickets are routing info but are never logged
in full.
