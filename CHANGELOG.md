# Changelog

All notable changes to LeftAFewThingsOut are documented here following
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- Root Cargo workspace uniting all 12 core Rust crates plus shared `crates/lafto-protocol`.
- Shared `lafto-protocol` crate with canonical 10% (`1000 bps`) fee accounting, exact A085053/A000215 math, constant-time auth & token rotation, atomic `fsync` storage, and SHA-256 hash-chain verification.
- Core crates CI workflow (`.github/workflows/core-crates-ci.yml`), Dependabot configuration, `justfile`, `rust-toolchain.toml`, `LICENSE`, `SECURITY.md`, `CONTRIBUTING.md`, `configs/lean-toolchain.pins`, `docs/RELEASING.md`, and OpenAPI `docs/api/hub-v1.openapi.yaml`.
- Offline test fixtures under `tests/fixtures/` and comprehensive unit/integration tests across previously untested core crates.
- Restart-safe `hub-rs` persistence (`public_leases.json`, `iroh_cluster_hits.jsonl`, `/work/lease` rollback), `LTS_HARD_TEMP_C` hard thermal cap + alerting, `lts-gpu self-test`, and shared A085053 CPU/GPU benchmarks.

### Fixed
- Tauri CI multi-platform builds: Android SDK preinstalled `sdkmanager` + numeric platform fallback, Flatpak icon dimensions, iOS `apple-native-keyring-store` `protected` feature, and iOS `SystemConfiguration.framework` / `libresolv.tbd` linking.
- Removed stale experimental transport `Cargo.lock` files (`public-iroh-rs/transports/{ble,nym,tor}/Cargo.lock`) resolving all 10 Dependabot alerts on `main`.

## [1.2.0] - 2027-01-02

### Added
- Merged Tauri multi-platform app (`tauri/` — Android, iOS, macOS, Windows, Linux/Flatpak) with embedded `iroh-mesh`, `last-math-core`, `last-math-tui`, Artificial Analysis catalog, and opt-in OpenRouter free-only drafting.
- `public-iroh-v2` dual-protocol public gateway with `iroh-ping` quickstart support.
- `genesis-v1` protocol epoch with 10% (`1000 bps`) coordinator fee default (`@faddat`).
