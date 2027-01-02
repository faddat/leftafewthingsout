# `lafto-protocol`

Shared protocol library for **LeftAFewThingsOut**. It centralizes canonical protocol constants, the 10% protocol fee split, exact number-theory kernels, constant-time authentication & log redaction, and crash-safe synced persistence so all workspace crates and services enforce identical invariants.

## Protocol Constants

Exported from the crate root (`src/lib.rs`):

| Constant | Value | Purpose |
|---|---|---|
| `API_VERSION` | `"v1"` | Canonical HTTP/control API version prefix |
| `PROTOCOL_EPOCH` | `"genesis-v1"` | Protocol epoch identifier |
| `ALPN_PUBLIC` | `b"lafto/public/v1"` | Public contributor Iroh ALPN |
| `ALPN_CONTROL` | `b"lafto/control/v1"` | Private coordinator/fleet control-plane Iroh ALPN |

## Modules

### `fees` (`src/fees.rs`)

Canonical protocol fee accounting shared with `hub-rs` and mirrored in `tauri/src-tauri/src/fees.rs`:

- `DEFAULT_FEE_BPS = 1_000` (10.00%) credited to `@faddat` (`FEE_RECIPIENT_HANDLE = "@faddat"`, `FEE_RECIPIENT_ACCOUNT = "faddat"`); contributors keep 90%.
- `MAX_FEE_BPS = 2_500` (25.00% hard cap).
- `round4(v: f64) -> f64` — rounds to 4 decimal places using IEEE-754 ties-to-even (`round_ties_even()`), matching Python's `round(x, 4)`.
- `split_fee(gross_points: f64, fee_bps: u64) -> FeeSplit` — computes `fee = round4(gross * clamped_bps / 10_000)` and `net = round4(gross - fee)`, clamping negative, `NaN`, and infinite `gross_points` to `0.0` and clamping `fee_bps` to `MAX_FEE_BPS`.

### `math` (`src/math.rs`)

Exact number-theory kernels shared across CPU workers, GPU self-tests, and verifiers:

- `mul_mod64(a, b, m)` and `pow_mod64(base, exp, m)` — overflow-free 64-bit modular multiplication and exponentiation (using 128-bit intermediates).
- `is_prime_u64(n)` — deterministic primality test valid for all `u64`, using trial division by the first 25 primes (`2..=97`) followed by the 7-base deterministic Miller-Rabin witness set `[2, 325, 9375, 28178, 450775, 9780504, 1795265022]`.
- `a085053_is_candidate(n, k_max)` — exact OEIS A085053 screen returning `true` iff no `1 <= k <= min(n, k_max)` yields a prime `n * k + 1` (using checked arithmetic).
- `mul_mod128(a, b, m)` and `pow_mod128(base, exp, m)` — overflow-free arbitrary `u128` modular arithmetic (fast path via `checked_mul`, fallback via carry-safe binary doubling).
- `a000215_divides(n)` — exact OEIS A000215 divisibility check testing whether `((n - 1)^4 - 1) | (2^(n - 1) - 1)` for `n >= 3`. Uses full `u128` modulus `(m^2 - 1)(m^2 + 1)` when it fits and switches cleanly to the coprime factored check (`(m^2 - 1)` and `(m^2 + 1)` separately for even `m`) for `n > 2^32 + 1`.

### `security` (`src/security.rs`)

Constant-time secret handling, zero-downtime key rotation, and log scrubbing:

- `Redacted` — secret `String` wrapper whose `Debug` and `Display` implementations always emit `[REDACTED]`; inner text is only accessible via explicit `.expose()`.
- `ct_eq(a: &[u8], b: &[u8]) -> bool` — constant-time byte-slice comparison backed by `subtle::ConstantTimeEq`.
- `TokenRing` — zero-downtime secret rotation holding a `current: Redacted` secret and an optional `previous: Option<Redacted>` rollover secret, with `new`, `verify`, `rotate`, `revoke_previous`, and a secret-safe `Debug` impl. Empty `current` fails closed.
- `sanitize_log_line(line: &str) -> String` — idempotently redacts secrets from log lines while keeping public metadata fields intact, covering:
  - PEM private key blocks (`-----BEGIN ... PRIVATE KEY-----`)
  - `Authorization` headers (Bearer, Basic, Digest, OAuth, raw, and quoted forms)
  - `X-Coordinator-Secret` and `node_token` headers, query parameters, and JSON fields
  - `ssh-ed25519` private key blobs and raw OpenSSH private key base64 payloads (`b3BlbnNzaC1rZXktdjE...`)
  - Prefix markers: `Bearer `, `sk-or-v1-`, `gho_`, `ghp_`, `lafto_`, `nodea`, and `endpointa`

### `storage` (`src/storage.rs`)

Crash-safe file persistence and SHA-256 ledger hash-chain verification:

- `atomic_write_synced(path, bytes)` — writes to a unique PID/sequence-tagged sibling temporary file, calls `sync_all()`, atomically renames over `path`, and `fsync`s the parent directory on Unix (cleaning up the temp file on error).
- `append_jsonl_synced(path, line)` — creates parent directories as needed, appends a single newline-terminated JSONL record, and calls `sync_all()`.
- `ledger_entry_hash(entry_without_hash)` — computes the canonical lowercase 64-hex SHA-256 digest of a serialized JSON ledger entry, matching `hub-rs` `prev_hash` chaining.
- `verify_ledger_chain(jsonl) -> Result<ChainReport, String>` — verifies that every non-empty row in a JSONL ledger is valid JSON, links `prev_hash` starting from `"genesis"` to the prior row's `entry_hash`, and carries a valid 64-character hex `entry_hash`.

## Lint & Panic-Freedom Policy

`src/lib.rs` enforces:

```rust
#![deny(clippy::unwrap_used, clippy::expect_used)]
```

All library and test code in `lafto-protocol` must avoid `.unwrap()` and `.expect()`. Core Crates CI (`.github/workflows/core-crates-ci.yml`) gates merges on `cargo fmt -p lafto-protocol -- --check` and `cargo clippy -p lafto-protocol ... --all-targets -- -D warnings`.

## Test Suite (31 Tests)

`lafto-protocol` ships **31** deterministic offline tests combining unit tests, high-iteration property tests, and crash/fuzz tests:

| Module | Count | Coverage |
|---|---|---|
| `fees::tests` | 9 | Default 10% split (`46.0 -> 4.6 / 41.4`), non-finite/negative clamping, zero-bps waiver, `MAX_FEE_BPS` clamping, exact IEEE-754 ties-to-even & cross-service vectors, plus 10k+-iteration property tests for conservation, bounds, monotonicity, and cap invariance |
| `math::tests` | 8 | Known primes/Carmichael/strong-pseudoprimes, exhaustive `0..=50_000` trial-division agreement, 10k+-iteration ring-law & 256-bit oracle checks for `mul_mod64`/`mul_mod128`, Fermat & multiplicative `pow_mod64` properties, A085053 screening, and A000215 Fermat identities & above-`2^32` checks |
| `security::tests` | 7 | `Redacted` formatting, single-bit-flip & corpus `ct_eq` verification, zero-downtime `TokenRing` rotation/eviction/revocation, expanded secret-class log scrubbing, and idempotency/Unicode/multi-occurrence delimiter fuzzing |
| `storage::tests` | 7 | Atomic write & JSONL append round-trips, valid/tampered chain checks, crash recovery with leftover `.tmp.*` siblings, byte-by-byte truncated trailing JSONL lines, start/middle/end tamper & malformed JSON detection, 6-writer / 2-reader concurrent `atomic_write_synced` stress test, and verification of `tests/fixtures/sample_ledger.jsonl` |

## Local Verification Commands

Run from the repository root (`lts_harness/`):

```bash
cargo fmt -p lafto-protocol -- --check
cargo clippy -p lafto-protocol --all-targets -- -D warnings
cargo test -p lafto-protocol --locked
```

## Workspace Consumers

`lafto-protocol` is a workspace dependency of the root crates (`hub-rs`, `worker-rs`, `gpu-rs`, `fleet-rs`, `intake-rs`, `prover-rs`, `receipts-rs`, `artifact-rs`, `control-rs`, `control-client-rs`, `visualizer`), and its `fees` vectors are cross-checked against the standalone `tauri/` workspace (`tauri/src-tauri/src/fees.rs`).
