# LeftAFewThingsOut Mobile (Android + iOS)

Contribute **CPU + Native Mobile GPU (Apple Metal / Android GLES 3.1 Compute) + BYOK LLM (Anthropic / Gemini / OpenAI / NVIDIA NIM / Ollama)** directly from an iPhone, iPad, or Android device!

> **Attribution / Credit Notice:** For now, accepted proofs routed through our shared Iroh swarm coordinator appear under **`@faddat`** on Left to Solve (until per-contributor split-credit routing is added). Your LLM API key stays **strictly on-device** and is sent only to your chosen model provider.

## Features
- **CPU Engine (`src/engines/cpuHunter.ts`):** Exact 64-bit deterministic Miller-Rabin counterexample engine targeting disjoint `50B+` mobile lanes (`oeis-a000215` 40 pts, `oeis-a085053` 32 pts) with built-in thermal duty-cycle cap (`25%–85%`).
- **Native GPU Compute Engine (`src/engines/gpuBridge.ts`):**
  - **iOS (`native/ios/MetalHunterModule.swift` + `HunterShaders.metal`):** Native Apple Metal compute shaders for A-series & M-series GPUs.
  - **Android (`native/android/AndroidGpuHunterModule.kt`):** Native headless EGL + OpenGL ES 3.1 compute shader for Snapdragon Adreno, ARM Mali, and Google Tensor GPUs.
  - **Web fallback:** WebGPU adapter detection when running via `npx expo start --web`.
- **BYOK LLM Theorem Prover (`src/engines/llmContributor.ts`):** Implements the `leftafewthingsout` protocol right from your phone — fetches live open compact `mo-*`/`mse-*`/`-c2` roots, HTTP-HEAD verifies `404` on `main`, rejects `sorryAx` traps, screens out open conjectures, and sends genuine Lean 4 proofs to the Swarm Hub for kernel verification!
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
