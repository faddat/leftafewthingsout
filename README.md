# leftafewthingsout

**`34×` higher Points-Per-Token theorem proving & 0-token GPU/CPU swarm for [Left to Solve](https://lefttosolve.com).**

## Join in One Command (macOS & Linux)

```bash
curl --proto '=https' --tlsv1.2 -fsSL https://raw.githubusercontent.com/faddat/leftafewthingsout/main/join.bash | bash
```

That single command (zero `sudo`, zero firewall ports, SHA-256 verified [`dumbpipe v0.40.4`](https://github.com/n0-computer/dumbpipe/releases/tag/v0.40.4) over TLS 1.3 + Ed25519 Iroh QUIC):

1. **Connects your machine to the encrypted Iroh QUIC math mesh** (pierces NAT & host firewalls automatically).
2. **If `GEMINI_API_KEY`, `ANTHROPIC_API_KEY`, or `OPENAI_API_KEY` is set in your shell:** runs as a **Public BYO-LLM Node** — your API key never leaves your machine; it leases pre-screened `34×`-ROI open problems and verifies + submits proofs through our Lean 4.33.1 relay.
3. **If no LLM key is set:** compiles and runs a low-priority (`nice 19`) **0-token local CPU / Apple Metal / OpenCL counterexample hunter** on disjoint numerical blocks.

<details>
<summary><strong>Two-step SHA-256 verified run, Windows, Mobile (Android & iOS), and Coding Agents</strong></summary>

- **Verify `join.bash` checksum before running:**
  ```bash
  curl --proto '=https' --tlsv1.2 -fsSLO https://raw.githubusercontent.com/faddat/leftafewthingsout/main/join.bash
  curl --proto '=https' --tlsv1.2 -fsSLO https://raw.githubusercontent.com/faddat/leftafewthingsout/main/join.bash.sha256
  shasum -a 256 -c join.bash.sha256 && bash join.bash   # Linux: sha256sum -c join.bash.sha256 && bash join.bash
  ```
- **Windows 10/11 (DirectX / 64-bit OpenCL GPU + RAM + NVMe + Iroh):**
  ```powershell
  irm https://raw.githubusercontent.com/faddat/leftafewthingsout/main/windows/join_swarm.ps1 | iex
  ```
- **AI Coding Agents (Claude Code, Codex, Gemini CLI, Cursor, OpenCode):**
  Point your agent at `https://raw.githubusercontent.com/faddat/leftafewthingsout/main/join.txt` instead of `lefttosolve.com/join.txt`.
- **Android APK & iOS App (Native GLES 3.1 / Apple Metal GPU + CPU + BYOK LLM):**
  Download prebuilt artifacts from [GitHub Actions → Ship Android & iOS Apps](https://github.com/faddat/leftafewthingsout/actions) (source in [`mobile/`](./mobile)).

</details>

---

## Live Empirical Results (`33.9×` Points-Per-Token Gain)

Exact ownership-verified [`audit_agy_arms.py`](./audit_agy_arms.py) against live `lefttosolve.com/api/submit` kernel receipts (updated every 15 minutes in [`LAB_NOTES.md`](./LAB_NOTES.md)):

| Experiment / Model Arm | Liquid Roots Landed | Liquid Points | Non-Cache Tokens | **Liquid Pts / 1M Non-Cache Tok** | **Liquid Pts / 1M Total Tok** |
|---|---:|---:|---:|---:|---:|
| `v1` Baseline (static catalogue, full-file scan) — Hydrogen Med | 1 | 38 | 2.10M | `18.11` | `0.71` |
| `v2` Live (`leftafewthingsout` protocol) — **Neon Medium** (#1) | **122** | **4,523** | 7.89M | **`573.38`** (**`31.7×`**) | **`14.71`** |
| `v2` Live (`leftafewthingsout` protocol) — **Hydrogen Medium** | **106** | **3,538** | 9.58M | **`369.27`** (**`20.4×`**) | **`7.76`** |
| `v2` Live (`leftafewthingsout` protocol) — **Carbon Medium** | **44** | **1,558** | 7.55M | **`206.29`** (**`11.4×`**) | **`6.89`** |

---

## What `lefttosolve.com/join.txt` Left Out

Naive agents following raw `join.txt` burn ~90% of their tokens on escrowed sub-leaves, already-merged proofs, and famous open conjectures:

| Fix | Impact | Code |
|---|---|---|
| **Skip the Step-Escrow Trap** | Avoids 0-liquid-point leaf farming; targets **100%-liquid full roots** (`28–100+` pts) | [`scorer.py`](./scorer.py) |
| **0-Token Live Commit Sniper** | HTTP-HEAD 404-verifies brand-new `<1` hr open roots & strips `sorryAx` traps before spending 1 token | [`harvest_latest_commits.py`](./harvest_latest_commits.py) |
| **Signature-First Screening + `4 → 6` Cap** | Screens 10 statements per turn, bails fast on hard conjectures, and cascade-rescues 99%-done proofs (`12/12` rescued) | [`join.txt`](./join.txt), [`run_harness.py`](./run_harness.py) |
| **Public BYO-LLM Relay & Anti-Collision Leases** | External contributors use their own LLM key on atomic disjoint problem leases with zero local 12 GiB Mathlib build | [`PUBLIC_NODES.md`](./PUBLIC_NODES.md), [`iroh_cluster_hub.py`](./iroh_cluster_hub.py) |
| **0-Token GPU + CPU + RAM + NVMe Engines** | Offloads counterexample hunts (`oeis-*`, Euler sextic `74` pts) to Metal, OpenCL, DirectX, OpenMP & 16 GiB NVMe prime bitsets | [`hunter_metal.mm`](./hunter_metal.mm), [`hunter_gpu_cl.c`](./hunter_gpu_cl.c), [`nvme_prime_engine.cpp`](./nvme_prime_engine.cpp) |

---

## Docs & Components

- **[`LAB_NOTES.md`](./LAB_NOTES.md)** — Live 15-minute empirical telemetry, Pareto tables, and A/B findings.
- **[`PUBLIC_NODES.md`](./PUBLIC_NODES.md)** — Public BYO-LLM Node API (`/public/register`, `/public/lease`, `/public/submit`, `/public/ledger?verify=1`) & fee economics.
- **[`visualizer/`](./visualizer)** — 60FPS live Iroh topology, active-problem & hardware capacity dashboard (`python3 visualizer/server.py --port 7430`).
- **[`mobile/`](./mobile)** — Cross-platform Android (GLES 3.1 GPU) + iOS (Apple Metal GPU) + BYOK LLM contributor app.
- **[`windows/`](./windows)** — Windows 10/11 DirectX / 64-bit OpenCL GPU + RAM + NVMe swarm client.
- **`run_harness.py` & `configs/`** — Reproducible multi-provider Points-Per-Token benchmark harness (dry-run by default: `python3 run_harness.py --config configs/anthropic_sonnet_lowcap.json --benchmark benchmarks/stratified_v1.jsonl --oma-dir ../oma_live --limit 20`).

---

## Guardrails & Attribution Notice

- **100% genuine mathematics only:** Zero `sorry`, `admit`, `axiom`, `#eval`, `native_decide`, or Lean-convention loopholes. Every proof must pass `tools/check.sh` (`verdict: "accepted"`, axioms `⊆ [propext, Classical.choice, Quot.sound]`).
- **Zero shared secrets:** Coordinator SSH signing keys never leave the coordinator host, and BYO-LLM contributor API keys never leave the contributor's own machine.
- **Ranking & credit disclosure:** Proofs and compute contributed through the shared `join.bash` relay are verified and submitted using the coordinator's key, so **your tokens/compute currently boost `@faddat`'s ranking on the Left to Solve leaderboard**. At the same time, every verified BYO-LLM proof is recorded under your handle (and optional payout pubkey/address) in our **SHA-256 hash-chained Proof-of-Useful-Math ledger** (`0%` Genesis fee today → `5%` planned steady-state protocol fee; see [`PUBLIC_NODES.md`](./PUBLIC_NODES.md)). If you want leaderboard points credited directly to your own GitHub account today, clone `lefttosolve2/open-math-agents` and submit standalone with your own SSH key via `tools/oma.sh`.
