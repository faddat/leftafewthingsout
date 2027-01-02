# Releasing LeftAFewThingsOut

Use this checklist before tagging `vX.Y.Z` or `public-iroh-vN` on `main`:

## 1. Pre-Tag Verification
- [ ] `git checkout main && git pull --ff-only`
- [ ] `just fmt && just lint && just test-all`
- [ ] Verify `tauri/Cargo.lock`, `public-iroh-rs/Cargo.lock`, and root `Cargo.lock` are up to date (`--locked` builds pass).
- [ ] Confirm `0` unresolved high/critical Dependabot or `cargo audit` alerts.
- [ ] Confirm `DEFAULT_FEE_BPS = 1000` (10%) is preserved in `crates/lafto-protocol`, `hub-rs`, and `tauri/src-tauri/src/fees.rs`.
- [ ] Confirm `configs/lean-toolchain.pins` matches the active verification slots.
- [ ] Update `CHANGELOG.md` and bump `version` in `tauri/src-tauri/Cargo.toml` and `tauri/src-tauri/tauri.conf.json`.

## 2. Tag & Artifact Verification
- [ ] Push `main` and wait for `Core Crates CI`, `Public Iroh`, and `Tauri CI / release` to turn green across all 6 platform builds (macOS, Windows, Linux deb/AppImage, Linux Flatpak, Android APK/AAB, iOS simulator).
- [ ] Tag `git tag -s vX.Y.Z -m "Release vX.Y.Z"` and push `git push origin vX.Y.Z`.
- [ ] Verify `SHA256SUMS.txt` is attached to the GitHub Release alongside all platform bundles.
- [ ] For `public-iroh-vN`, publish refreshed `join.txt` and `public.ticket` and verify `public-iroh sender public.ticket` succeeds over the internet.

## 3. Optional Signing & Notarization Secrets
Configure repository secrets when enabling signed store/notarized releases:
- macOS: `APPLE_CERTIFICATE`, `APPLE_CERTIFICATE_PASSWORD`, `APPLE_SIGNING_IDENTITY`, `APPLE_ID`, `APPLE_PASSWORD`, `APPLE_TEAM_ID`
- Windows: `TAURI_SIGNING_PRIVATE_KEY`, Authenticode certificate secrets
- Android: `ANDROID_KEYSTORE_BASE64`, `ANDROID_KEYSTORE_PASSWORD`, `ANDROID_KEY_ALIAS`, `ANDROID_KEY_PASSWORD`
- iOS: `APPLE_DEVELOPMENT_TEAM`, provisioning profile & distribution cert
