> **DEPRECATED / ARCHIVED — Historical Prototype Only**
>
> This React Native / Expo mobile prototype is retired and no longer receives feature development.
> - **Canonical mobile & desktop app (Android, iOS, macOS, Windows, Linux/Flatpak):** [`tauri/`](../tauri/README.md)
> - **Canonical embedded Iroh QUIC mesh crate:** [`tauri/crates/iroh-mesh/`](../tauri/crates/iroh-mesh/README.md)
> - **Canonical public contributor Iroh gateway:** [`public-iroh-rs/`](../public-iroh-rs/README.md)
> - **Workspace quickstart:** [`README.md`](../README.md)
>
> Do not add new features here; direct all mobile, UI, prover, and mesh changes to `tauri/` and `public-iroh-rs/`.

# LeftAFewThingsOut Mobile (Android + iOS) [Deprecated]

Contribute **CPU + Native Mobile GPU (Apple Metal / Android GLES 3.1 Compute) + Multi-Account LLM theorem proving** directly from an iPhone, iPad, or Android device.

> **Attribution / Credit Notice:** For now, accepted proofs routed through our shared Iroh swarm coordinator appear under **`@faddat`** on Left to Solve (until per-contributor split-credit routing is added). Signed-in OAuth tokens and API keys stay **strictly on-device** and are sent only to the chosen model provider.

## Features
- **CPU Engine (`src/engines/cpuHunter.ts`):** Exact 64-bit deterministic Miller-Rabin counterexample engine targeting disjoint `50B+` mobile lanes (`oeis-a000215` 40 pts, `oeis-a085053` 32 pts) with built-in thermal duty-cycle cap (`25%–85%`).
- **Native GPU Compute Engine (`src/engines/gpuBridge.ts`):**
  - **iOS (`native/ios/MetalHunterModule.swift` + `HunterShaders.metal`):** Native Apple Metal compute shaders for A-series & M-series GPUs.
  - **Android (`native/android/AndroidGpuHunterModule.kt`):** Native headless EGL + OpenGL ES 3.1 compute shader for Snapdragon Adreno, ARM Mali, and Google Tensor GPUs.
  - **Web fallback:** WebGPU adapter detection when running via `npx expo start --web`.
- **Multi-Account Sign-In (`src/auth/providerCatalog.ts`):** Connect one or more accounts and keep credentials on-device:
  - **Antigravity** — Google Antigravity OAuth, companion session, or API token (Neon / Hydrogen / Carbon).
  - **Google** — Google OAuth 2.0 PKCE Bearer token (`ya29...`) or Gemini AI Studio API key (`AIza...`).
  - **Grok** — xAI account OAuth or xAI API key, routed to `https://api.x.ai/v1`.
  - **DeepSeek** — DeepSeek API key for `deepseek-reasoner` (R1) and `deepseek-chat` (V3).
  - **Kimi** — Moonshot Kimi account or API key, routed to `https://api.moonshot.ai/v1`.
  - **Muse** — Muse account OAuth or Muse API token, routed to `https://api.muse.ai/v1`.
  - **Claude** — Anthropic API key for Sonnet / Opus.
  - **OpenAI** — OpenAI API key for o3 / GPT-4.1.
  - **OpenRouter** — 1-tap PKCE OAuth (no client ID required) plus optional API key.
  - OAuth uses RFC 7636 PKCE (`S256`). Callbacks arrive on `leftafewthingsout://oauth/callback`. The pool round-robins healthy accounts and skips any account cooling down after HTTP 429.
- **Multi-Account LLM Theorem Prover (`src/engines/llmContributor.ts`):** Implements the `leftafewthingsout` protocol from the phone — leases compact open roots, screens out open conjectures, drafts Lean 4 proofs, and sends them to the Swarm Hub for kernel verification. Google OAuth uses `Authorization: Bearer`; Gemini API keys use `?key=`. DeepSeek / Kimi `<think>...</think>` blocks are stripped before Lean extraction.
- **Contribution scales:**
  - **Eco (1x):** 1 prover lane, 2 Lean repair attempts.
  - **Turbo (3x):** 3 parallel prover lanes, 3 Lean repair attempts.
  - **BIG WAY (6x Max):** 6 parallel multi-account prover lanes plus a 4-shot Lean 4.33.1 repair loop. Each repair prompt includes the previous Lean file and the exact compiler error output so the next attempt can fix the failure.
- **Swarm Mesh Bridge (`src/swarm/swarmClient.ts`):** Connects to `iroh_cluster_hub.py` over LAN or an Iroh `dumbpipe` gateway (`POST /heartbeat`, `POST /hit`, `GET /health`).

## Quickstart

```bash
cd mobile
npm install

# Run unit tests (zero external deps, Node 22+):
npm test

# Start Expo dev server (scan QR with Expo Go on iOS/Android, or press `w` for Web):
npx expo start

# Build native iOS (with Metal GPU module) or Android (with GLES 3.1 Compute module):
npx expo prebuild
# Copy native/ios/* into ios/ and native/android/* into android/app/src/main/java/com/faddat/leftafewthingsout/
npx expo run:ios      # requires Xcode on macOS
npx expo run:android  # requires Android SDK / adb
```
