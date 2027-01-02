# Contributing to LeftAFewThingsOut

Thank you for helping improve LeftAFewThingsOut!

## Branch & Workflow

- Target **`main`** for all pull requests.
- Keep `tauri/` self-contained (do not add path dependencies outside `tauri/` because the
  Flatpak manifest packages `tauri/` standalone).
- Preserve the **10% (1000 bps) protocol fee default** (`DEFAULT_FEE_BPS = 1000` credited to
  `@faddat`) unless explicitly testing an `--fee-bps 0` waiver.

## Local Checks Before Opening a PR

```sh
just fmt
just lint
just test
just tauri-test
```

Or directly with Cargo:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo test --workspace --locked --manifest-path tauri/Cargo.toml
cargo test --locked --manifest-path public-iroh-rs/Cargo.toml
```

## Coding Standards

- Avoid `.unwrap()` and `.expect()` in non-test code (`hub-rs`, `receipts-rs`, `control-rs`,
  `lafto-protocol`, `public-iroh-rs`).
- Every `unsafe` block must include a `// SAFETY:` comment explaining the invariant.
- Add regression or property tests for protocol math, persistence, and HTTP API changes.
- Never commit live run outputs (`runs/*.jsonl`), tickets, keys, or secrets.
