# CI/CD & Developer Tooling Guide

This guide documents the GitHub Actions workflows running on `main`, automated dependency management via Dependabot, local developer commands (`justfile` and `scripts/validate_catalog.sh`), release checksum attestations, and optional store/notarization signing secrets for **LeftAFewThingsOut**.

---

## 1. Repository Workspaces & CI Overview

LeftAFewThingsOut spans three independent Cargo lockfiles so `tauri/` (standalone Flatpak source) and `public-iroh-rs/` (standalone transport crate) remain cleanly decoupled from the root workspace:

| Workspace / Crate | Manifest | CI Workflow |
|---|---|---|
| Root workspace (`lafto-protocol`, `iroh-cluster-hub`, workers, intake, prover, receipts, visualizer) | `Cargo.toml` | `.github/workflows/core-crates-ci.yml` |
| Public Iroh standalone crate | `public-iroh-rs/Cargo.toml` | `.github/workflows/public-iroh.yml` |
| Tauri desktop & mobile app (`leftafewthingsout-app`, `iroh-mesh`, `last-math-core`, `last-math-tui`) | `tauri/Cargo.toml` | `.github/workflows/tauri-ci-release.yml` |

All three workflows follow least-privilege permissions (`permissions: contents: read` at the workflow level; write permission is scoped exclusively to the tag-gated `release` job in `tauri-ci-release.yml`) and enforce `--locked` builds so lockfile drift fails early.

---

## 2. GitHub Actions Workflows on `main`

### 2.1 Core Crates CI (`.github/workflows/core-crates-ci.yml`)

Validates formatting, lints, unit/integration tests, and secret hygiene for the root workspace.

- **Triggers:** `push` to `main` and `pull_request` (with `paths-ignore: ['**.md', 'docs/**']`), plus `workflow_dispatch`.
- **Concurrency:** `${{ github.workflow }}-${{ github.ref }}` with `cancel-in-progress: true`.
- **Environment:** `CARGO_TERM_COLOR=always`, `CARGO_NET_RETRY=5`, `RUST_BACKTRACE=1`.
- **Jobs:**
  1. **`check-test` (`Build, Test & Lint`):** Matrix over `ubuntu-24.04` and `macos-15` (`fail-fast: false`), using `dtolnay/rust-toolchain@stable` (`rustfmt`, `clippy`) and `Swatinem/rust-cache@v2`.
     - Installs `ocl-icd-opencl-dev` on Linux for `gpu-rs` OpenCL headers.
     - Runs `cargo fmt -p lafto-protocol -- --check`.
     - Runs `cargo clippy -p lafto-protocol -p iroh-cluster-hub -p lts-worker-control -p lts-control-client --all-targets -- -D warnings`.
     - Runs `cargo test --workspace --locked`.
  2. **`secret-scan` (`Secret & Advisory Check`):** Runs on `ubuntu-24.04` (`fetch-depth: 0`) and scans the tracked tree with `git grep -nE` for leaked GitHub tokens (`gho_*`, `ghp_*`), OpenRouter keys (`sk-or-v1-*`), and PEM private keys (`BEGIN (OPENSSH|RSA|EC) PRIVATE KEY`), excluding only `.github/workflows/core-crates-ci.yml` and `crates/lafto-protocol/src/security.rs`.

---

### 2.2 Public Iroh (`.github/workflows/public-iroh.yml`)

Validates the standalone `public-iroh-rs` transport crate across desktop OSes and mobile cross-compilation targets.

- **Triggers:** `push` to `main` and `pull_request` targeting `main` when `public-iroh-rs/src/**`, `public-iroh-rs/tests/**`, `public-iroh-rs/Cargo.*`, or `.github/workflows/public-iroh.yml` change, plus `workflow_dispatch`.
- **Jobs:**
  1. **`desktop`:** Matrix over `ubuntu-latest`, `macos-latest`, and `windows-latest` (`fail-fast: false`).
     - `cargo clippy --locked --all-targets --manifest-path public-iroh-rs/Cargo.toml -- -D warnings`
     - `cargo test --locked --all-targets --manifest-path public-iroh-rs/Cargo.toml`
     - `cargo test --locked --doc --manifest-path public-iroh-rs/Cargo.toml`
     - `cargo build --locked --manifest-path public-iroh-rs/Cargo.toml`
  2. **`mobile`:** Cross-compiles the library (`cargo build --lib --locked --target <target>`) for:
     - `aarch64-apple-ios` on `macos-latest`
     - `aarch64-linux-android` on `ubuntu-latest` (configured against `$ANDROID_NDK_HOME` LLVM toolchain `aarch64-linux-android26-clang` and `llvm-ar`).

---

### 2.3 Tauri CI / Release (`.github/workflows/tauri-ci-release.yml`)

Tests the `tauri/` workspace and `iroh-cluster-hub`, builds all six platform targets (no npm anywhere—the frontend is script-free HTML rendered in Rust), and attaches release bundles plus `SHA256SUMS.txt` on version tags.

- **Triggers:**
  - `push` to `main` or `v*` tags on `tauri/**`, `hub-rs/**`, or `.github/workflows/tauri-ci-release.yml`
  - `pull_request` on the same paths
  - `workflow_dispatch` (manual runs build and upload artifacts only; they never publish a GitHub Release, even when dispatched on a tag)
- **Concurrency:** `${{ github.workflow }}-${{ github.event_name }}-${{ github.ref }}` with `cancel-in-progress: ${{ github.ref_type != 'tag' }}` so in-flight release tag builds are never cancelled.

#### Decoupled OS Test Jobs

Instead of gating every platform bundle behind a single monolithic test matrix, OS test jobs are split by host runner so a queue delay or failure on one OS does not stall packaging on unaffected platforms:

```text
tests-linux   (ubuntu-24.04) ──┬──► desktop-linux (deb + AppImage)
                               ├──► flatpak       (leftafewthingsout.flatpak)
                               └──► android       (APK + AAB)

tests-macos   (macos-15)     ──┬──► desktop-macos (app + dmg)
                               └──► ios           (aarch64-sim simulator zip)

tests-windows (windows-2022) ─────► desktop-windows (nsis + msi)
```

Each OS test job (`tests-linux`, `tests-macos`, `tests-windows`) runs the same three verification steps (with WebKit/GTK dev packages installed on `ubuntu-24.04`):
1. `cargo test --workspace --locked` in `tauri/` (covering `iroh-mesh`, `last-math-core`, `last-math-tui`, and `leftafewthingsout-app`).
2. `cargo test --locked -p last-math-core -p leftafewthingsout-app --no-default-features --lib` (ensures the CPU-only fallback keeps compiling without the GPU feature).
3. `cargo build --release --locked -p iroh-cluster-hub` (verifies the hub builds cleanly with the `DEFAULT_FEE_BPS = 1000` 10% protocol fee default).

#### Cached Pinned `tauri-cli =2.13.1`

Every job that invokes `cargo tauri` (`desktop-macos`, `desktop-windows`, `desktop-linux`, `android`, `ios`) pins `tauri-cli` to exact version `=2.13.1` and caches the compiled binary with `actions/cache@v4`:

- **Cached path:** `~/.cargo/bin/cargo-tauri` (Unix) or `~/.cargo/bin/cargo-tauri.exe` (Windows)
- **Cache key:** `tauri-cli-2.13.1-${{ runner.os }}-${{ runner.arch }}`
- **Install on miss:** `cargo install tauri-cli --version "=2.13.1" --locked --force`

Workspace crate compilation is cached separately via `Swatinem/rust-cache@v2` (`workspaces: tauri -> target`). When bumping `tauri-cli`, update both the cache key and `--version` pin across all five build jobs in `.github/workflows/tauri-ci-release.yml`.

#### Platform Packaging Details

| Job | Runner | `needs` | Output Artifact | Notes |
|---|---|---|---|---|
| `desktop-macos` | `macos-15` | `tests-macos` | `tauri-macOS-bundles` (`.app`, `.dmg`) | `cargo tauri build --bundles app,dmg` |
| `desktop-windows` | `windows-2022` | `tests-windows` | `tauri-Windows-bundles` (`.exe`, `.msi`) | `cargo tauri build --bundles nsis,msi` |
| `desktop-linux` | `ubuntu-24.04` | `tests-linux` | `tauri-Linux-bundles` (`.deb`, `.AppImage`) | Installs WebKitGTK 4.1 + `patchelf` |
| `flatpak` | `ubuntu-24.04` | `tests-linux` | `tauri-Linux-flatpak` (`leftafewthingsout.flatpak`) | `flatpak-builder` with GNOME SDK/Platform `51` and Rust extension `26.08` |
| `android` | `ubuntu-24.04` | `tests-linux` | `tauri-android` (unsigned APK × 4 ABIs, AAB × 2 ABIs) | Java 21, `build-tools;36.0.0`, `ndk;29.0.14206865`; auto-falls back if generated `compileSdk` (e.g. `37`) is not yet published in `sdkmanager` |
| `ios` | `macos-15` | `tests-macos` | `tauri-ios-simulator` (`leftafewthingsout-ios-simulator.zip`) | Links `SystemConfiguration.framework` + `libresolv.tbd` in `project.yml`, builds unsigned `aarch64-sim` via `xcodegen`, archives with `ditto` |

---

## 3. Release Publishing & `SHA256SUMS.txt` Attestations

The `release` job in `.github/workflows/tauri-ci-release.yml` runs only when:

1. `github.event_name == 'push' && github.ref_type == 'tag' && startsWith(github.ref, 'refs/tags/v')`
2. All 6 platform jobs (`desktop-macos`, `desktop-windows`, `desktop-linux`, `flatpak`, `android`, `ios`) succeed.
3. The tag matches strict SemVer: `^v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?(\+[0-9A-Za-z.-]+)?$`.

Before calling `softprops/action-gh-release@v2` (with job-scoped `permissions: contents: write`), the job downloads all six artifact bundles and generates a deterministic manifest:

```sh
(cd artifacts && find . -type f \( \
  -name '*.dmg' -o -name '*.app.tar.gz' -o -name '*.exe' -o -name '*.msi' \
  -o -name '*.deb' -o -name '*.AppImage' -o -name '*.flatpak' \
  -o -name '*.apk' -o -name '*.aab' -o -name 'leftafewthingsout-ios-simulator.zip' \
\) -print0 | sort -z | xargs -0 sha256sum) > artifacts/SHA256SUMS.txt
```

`SHA256SUMS.txt` is uploaded alongside every bundle asset. Users can verify downloaded release artifacts locally with:

```sh
# Linux
sha256sum -c --ignore-missing SHA256SUMS.txt

# macOS
shasum -a 256 -c --ignore-missing SHA256SUMS.txt
```

See [docs/RELEASING.md](RELEASING.md) for the full pre-tag and post-tag release checklist.

---

## 4. Dependabot Configuration (`.github/dependabot.yml`)

Dependabot runs weekly and groups updates per workspace/ecosystem to minimize PR churn while keeping security patches timely:

| Ecosystem | Directory | Schedule | Group Name | Patterns |
|---|---|---|---|---|
| `cargo` | `/` | `weekly` | `workspace-deps` | `["*"]` |
| `cargo` | `/tauri` | `weekly` | `tauri-deps` | `["*"]` |
| `cargo` | `/public-iroh-rs` | `weekly` | `public-iroh-deps` | `["*"]` |
| `github-actions` | `/` | `weekly` | `actions` | `["*"]` |

Each Dependabot PR triggers the corresponding path-filtered CI workflow(s) on `main`. Before merging, confirm `--locked` builds pass and `just audit` reports no unresolved high/critical advisories.

---

## 5. Developer Task Runner (`justfile`) & Local Validation

Install [`just`](https://github.com/casey/just) to run standardized local checks matching CI:

| Target | Command Summary | Purpose |
|---|---|---|
| `just` (`default`) | `just --list` | Lists all available recipes |
| `just fmt` | `cargo fmt --check` across root, `tauri/`, and `public-iroh-rs/` | Formatting parity across all 3 workspaces |
| `just lint` | `cargo clippy --workspace --all-targets -- -D warnings` | Strict Clippy lint check on root workspace |
| `just test` | `cargo test --workspace` | Root workspace unit & integration tests |
| `just tauri-test` | `cargo test --workspace --locked --manifest-path tauri/Cargo.toml` | Locked Tauri workspace tests |
| `just public-iroh-test` | `cargo test --locked --manifest-path public-iroh-rs/Cargo.toml` | Locked `public-iroh-rs` tests |
| `just test-all` | `test` + `tauri-test` + `public-iroh-test` | Full test suite across all 3 workspaces |
| `just build-hub` | `cargo build --release -p iroh-cluster-hub` | Release hub binary (`DEFAULT_FEE_BPS = 1000`) |
| `just build-workers` | `cargo build --release -p lts-worker -p lts-gpu -p lts-fleet -p swarm-visualizer` | Release worker, GPU, fleet, and dashboard binaries |
| `just bench-a085053` | `cargo run --release -p lts-worker -- bench <start> <count> <k>` | CPU A085053 throughput benchmark |
| `just gpu-self-test` | `cargo run --release -p lts-gpu -- self-test <start> <count>` | GPU hunter correctness self-test |
| `just status` | `cargo run --release -p lts-fleet -- status` | Local fleet status summary |
| `just tauri-dev` | `cd tauri && cargo tauri dev` | Launch Tauri app in development mode |
| `just audit` | `cargo audit` on root, `tauri/`, and `public-iroh-rs/` `Cargo.lock` | RustSec vulnerability audit across all 3 lockfiles |

### Offline Catalog & Toolchain Pin Validation (`scripts/validate_catalog.sh`)

Run `./scripts/validate_catalog.sh` (Bash 3.2+ compatible, works completely offline) whenever modifying `tauri/src/data/aaCatalog.json`, `tauri/src/data/hf_repos.json`, `configs/aa/*.json`, or `configs/lean-toolchain.pins`:

```sh
./scripts/validate_catalog.sh
```

It performs three checks in order:
1. Confirms [`configs/lean-toolchain.pins`](../configs/lean-toolchain.pins) exists, has no malformed or duplicate keys, and defines valid `LEAN_TOOLCHAIN`, 40-char hex `MATHLIB_REV` / `FORMAL_CONJECTURES_REV`, and positive integer `MAX_SUBMIT_BATCH`.
2. Runs `cargo test --offline -p lts-intake catalog` (model catalog schema & `configs/aa/` parity tests).
3. Runs `cargo test --locked --offline --manifest-path tauri/Cargo.toml -p last-math-core --lib catalog` (embedded catalog route resolution and pinned fee/handle checks).

See [docs/CATALOG_SCHEMA.md](CATALOG_SCHEMA.md) for the full catalog refresh and repricing pipeline.

---

## 6. Optional Store & Notarization Signing Secrets

Default CI and tag releases intentionally produce **unsigned** desktop/Android installers and an **unsigned** iOS simulator archive so anyone can reproduce builds without private credentials. Maintainers enabling signed, notarized, or app-store distribution should store the following optional secrets in a protected GitHub Actions environment (e.g. scoped to release tags):

### macOS (Developer ID Signing & Apple Notarization)
- `APPLE_CERTIFICATE` — Base64-encoded `.p12` Developer ID Application certificate
- `APPLE_CERTIFICATE_PASSWORD` — Password for the `.p12` bundle
- `APPLE_SIGNING_IDENTITY` — Signing identity string (e.g. `Developer ID Application: ...`)
- `APPLE_ID` — Apple account email used for `notarytool`
- `APPLE_PASSWORD` — App-specific password for notarization
- `APPLE_TEAM_ID` — 10-character Apple Developer Team ID

### Windows (Tauri Updater & Authenticode)
- `TAURI_SIGNING_PRIVATE_KEY` — Tauri updater private key (plus `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` if encrypted)
- Authenticode code-signing certificate secrets (e.g. `WINDOWS_CERTIFICATE` / `WINDOWS_CERTIFICATE_PASSWORD`, or cloud HSM / Azure Trusted Signing credentials)

### Android (Google Play / Signed APK & AAB)
- `ANDROID_KEYSTORE_BASE64` — Base64-encoded JKS/PKCS12 upload keystore
- `ANDROID_KEYSTORE_PASSWORD` — Keystore password
- `ANDROID_KEY_ALIAS` — Signing key alias
- `ANDROID_KEY_PASSWORD` — Key password

### iOS (TestFlight / App Store Distribution)
- `APPLE_DEVELOPMENT_TEAM` — Apple Developer Team ID
- Distribution certificate (`.p12` + password) and App Store provisioning profile secrets

> **Secret hygiene:** Never print, echo, log, or commit signing certificates, keystores, Iroh tickets, node tokens, LLM API keys, or coordinator secrets in workflow logs or repository files. See [SECURITY.md](../SECURITY.md) and [CONTRIBUTING.md](../CONTRIBUTING.md).
