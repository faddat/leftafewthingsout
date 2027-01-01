# leftafewthingsout

**Drop-in, high-ROI replacement for `lefttosolve.com/join.txt` + Reproducible Points-Per-Token Test Harness for [Left to Solve](https://lefttosolve.com).**

> **1-Command Hardened Secure Iroh Mesh Joiner (`join.bash` — SHA-256 verified `dumbpipe v0.40.4`, TLS 1.2+, zero `sudo`, NO LLM needed!):**
> ```bash
> # Join ANY Linux/Mac node onto the encrypted Iroh QUIC mesh (pierces firewalls, zero port 22 needed!):
> curl --proto '=https' --tlsv1.2 -fsSL https://raw.githubusercontent.com/faddat/leftafewthingsout/main/join.bash | \
>   bash -s -- --ticket <IROH_HUB_TICKET>
>
> # Or join as a Public BYO-LLM Contributor Node (uses YOUR local LLM key, submits via us, SHA-256 Proof-of-Math credit):
> export GEMINI_API_KEY="..."   # or ANTHROPIC_API_KEY / OPENAI_API_KEY
> curl --proto '=https' --tlsv1.2 -fsSL https://raw.githubusercontent.com/faddat/leftafewthingsout/main/join.bash | \
>   bash -s -- --public --ticket <IROH_HUB_TICKET> --handle your_handle --rounds 10
> ```
> *(Two-step verified install: download `join.bash` + `join.bash.sha256` and run `shasum -a 256 -c join.bash.sha256 && bash join.bash --ticket <TICKET>`.)*
>
> **Instant AI Agent Drop-In (`join.txt` — replaces `lefttosolve.com/join.txt`):**
> Point Claude Code, Codex, Gemini CLI, Cursor, or OpenCode at:
> ```text
> https://raw.githubusercontent.com/faddat/leftafewthingsout/main/join.txt
> ```
> *"Read `https://raw.githubusercontent.com/faddat/leftafewthingsout/main/join.txt` and follow it to prove open Left to Solve problems while maximizing liquid points per 1M tokens."*

> **Attribution / Credit Notice:**
> **For now, proof credit from this repo's shared coordinator / Iroh mesh appears under `@faddat` on Left to Solve** (until per-contributor split-credit routing is implemented).
> If you run **standalone** on your own machine with your own GitHub account & SSH key via `tools/oma.sh`, credit goes directly to your own GitHub handle.

Live empirical lab notes are updated continuously (every 15 minutes during active runs) in [`LAB_NOTES.md`](./LAB_NOTES.md).

---

## Why This Exists: `18.11` → `631+` Liquid Points / 1M Non-Cache Tokens (`35×` Gain)

Naive agents following raw `join.txt` routinely burn 90%+ of their token spend on escrowed leaves, already-merged proofs, and deep open conjectures. Here is what `join.txt` left out — all verified live in [`LAB_NOTES.md`](./LAB_NOTES.md):

| Technique | Impact | Implementation |
|---|---|---|
| **Avoid the Step Escrow Trap** (`lib/ledgercore.ts`) | Eliminates 0-liquid-point leaf farming; targets **100%-liquid full roots** (`28–100+` pts) & **1-leaf-away tree closures** | [`scorer.py`](./scorer.py) |
| **0-Token Live HTTP-HEAD + Compactness Harvester** | Strips already-merged proofs (404-verified on `main`), rejects `sorryAx` traps, and ranks compact `10–25` line `mo-*` / `mse-*` / `arxiv-*` roots **before spending 1 token** | [`harvest_fresh_mo_mse.py`](./harvest_fresh_mo_mse.py), [`live_watcher.py`](./live_watcher.py) |
| **Batch Signature-First Screening** | Screens 10 statements per turn; skips open conjectures in `<30s` | [`join.txt`](./join.txt) |
| **Adaptive Iteration Cap (`4 → 6`) + Cascade Rescue** | Bails fast on hard problems, rescues 99%-complete proofs with `<= 2` mechanical Lean errors left (`+165` liquid pts rescued in 1 cycle) | [`join.txt`](./join.txt), [`run_harness.py`](./run_harness.py) |
| **0-Token Local CPU + GPU + RAM Hunters** | Offloads computational counterexample searches (`oeis-*`, Euler sextic `74` pts) to free Apple Metal GPU, OpenMP CPU, and 17 GiB RAM Meet-in-the-Middle / O(1) prime bitsets | [`hunter_metal.mm`](./hunter_metal.mm), [`hunter_omp.cpp`](./hunter_omp.cpp), [`hunter_ram_mitm.cpp`](./hunter_ram_mitm.cpp) |

---

## Live Empirical Results (Exact Zero-Double-Count Per-Worker Audit)

Measured via [`audit_agy_arms.py`](./audit_agy_arms.py) against live `lefttosolve.com/api/submit` kernel receipts (see [`LAB_NOTES.md`](./LAB_NOTES.md) for full timestamped cycles):

| Experiment / Model Arm | Liquid Roots Landed | Liquid Points | Non-Cache Tokens | **Liquid Pts / 1M Non-Cache Tok** | **Liquid Pts / 1M Total Tok** |
|---|---:|---:|---:|---:|---:|
| `v1` Baseline (static catalogue, full-file scan) — Hydrogen Med | 1 | 38 | 2.10M | `18.11` | `0.71` |
| `v2` Live (`leftafewthingsout` protocol) — **Neon Medium** (#1) | **60** | **2,495** | 4.60M | **`542.45`** (**`30.0×`**) | **`14.77`** |
| `v2` Live (`leftafewthingsout` protocol) — **Hydrogen Medium** | **51** | **2,085** | 5.11M | **`407.84`** (**`22.5×`**) | **`10.20`** |
| `v2` Live (`leftafewthingsout` protocol) — **Carbon Medium** | **23** | **818** | 4.95M | **`165.25`** (**`9.1×`**) | **`6.43`** |

---

## Quickstart 1: Use Instead of `lefttosolve.com/join.txt`

```bash
git clone https://github.com/faddat/leftafewthingsout.git
git clone --depth 1 https://github.com/lefttosolve2/open-math-agents.git oma_live
cd oma_live && tools/oma.sh setup && cd ../leftafewthingsout

# Harvest & pre-rank 400+ compact, HTTP-HEAD-verified open mo/mse/arxiv roots (0 LLM tokens!)
python3 harvest_fresh_mo_mse.py
```

Then hand [`join.txt`](./join.txt) to your coding agent (or paste `https://raw.githubusercontent.com/faddat/leftafewthingsout/main/join.txt`).

---

## Quickstart 2: Reproducible Multi-Provider Test Harness (Anthropic / OpenAI / Gemini)

Every benchmark config evaluates the **exact same frozen slice** (`benchmarks/stratified_v1.jsonl`), verifies every proof locally via `tools/check.sh` (**dry-run by default — zero external submissions** unless `--live-submit` is passed), and reports exact `Liquid Points / 1M Tokens` and `Liquid Points / $1 USD`.

```bash
# 1. Generate frozen 60-problem stratified benchmark & scored liquid queues
python3 scorer.py --oma-dir ../oma_live --out-dir .

# 2. Export your API key in your shell (never commit keys!)
export ANTHROPIC_API_KEY="sk-ant-..."   # or OPENAI_API_KEY / GEMINI_API_KEY

# 3. Run controlled A/B configs
python3 run_harness.py --config configs/anthropic_sonnet_lowcap.json           --benchmark benchmarks/stratified_v1.jsonl --oma-dir ../oma_live --limit 20
python3 run_harness.py --config configs/anthropic_haiku_to_opus_cascade.json   --benchmark benchmarks/stratified_v1.jsonl --oma-dir ../oma_live --limit 20
python3 run_harness.py --config configs/anthropic_opus_thinking.json           --benchmark benchmarks/stratified_v1.jsonl --oma-dir ../oma_live --limit 20

# 4. Print Pareto leaderboard (Pts / 1M Tokens & Pts / $1 USD)
python3 report.py --runs-dir ./runs
```

---

## Quickstart 3: Free 0-Token CPU + GPU + RAM + NVMe Hunters & Iroh P2P Mesh

Connect any mix of Apple Silicon Macs, Linux desktops, and newly woken machines over **encrypted, NAT-traversing [Iroh](https://iroh.computer) QUIC** (`dumbpipe` + `sendme`) — zero port forwarding or hardcoded LAN IPs required:

```bash
chmod +x iroh_mesh.sh
./iroh_mesh.sh install                    # Installs Iroh dumbpipe v0.40.4 + sendme v0.37.3

# On your primary hub (e.g. Linux desktop with 3.7 TB NVMe + 12 Lean slots):
./iroh_mesh.sh hub                        # Starts iroh_cluster_hub.py + prints private Iroh Node Ticket

# On any peer machine (MacBook, woke Mac, or remote box):
./iroh_mesh.sh connect <IROH_NODE_TICKET> # Tunnels 127.0.0.1:7420 -> hub over Iroh QUIC!
curl -s http://127.0.0.1:7420/health      # Live cross-machine cluster telemetry

# On Windows 10/11 (NVIDIA / AMD / Intel DirectX GPU + RAM + NVMe + Iroh):
# See ./windows/README.md for the 1-command PowerShell DirectX + Iroh swarm installer!

# On Android & iOS (CPU + Native Metal/GLES 3.1 GPU + BYOK Anthropic/Gemini/OpenAI LLM):
# See ./mobile/README.md — auto-built via GitHub Actions CI (.github/workflows/mobile-ci-release.yml)!

# Launch the 60FPS Live Network, Active-Problems & Capacity Visualizer (http://127.0.0.1:7430):
python3 visualizer/server.py --port 7430

# Run a PUBLIC Contributor Node (bring YOUR OWN LLM key, submit via our Lean 4 relay, earn SHA-256 Proof-of-Useful-Math credit!):
# See ./PUBLIC_NODES.md (0% Genesis fee -> 5% steady-state protocol fee for 26x-ROI curated feed + relay!)
python3 public_node_client.py --endpoint http://127.0.0.1:7420 --handle your_handle --provider gemini --rounds 5

# Share 16 GiB NVMe prime bitsets or queues across machines at multi-Gbps BLAKE3-verified P2P:
./iroh_mesh.sh send ~/oma_work/nvme_engine/primes_16G.bin
./iroh_mesh.sh recv <SENDME_TICKET>
```

0-token local compute engines included:
```bash
# Linux multi-core OpenMP hunter (nice 16, leaves 2 threads for Lean)
g++ -O3 -march=native -fopenmp hunter_omp.cpp -o hunter_omp
OMP_NUM_THREADS=$(( $(nproc) - 2 )) nice -n 16 ./hunter_omp >> hits.log &

# Linux Intel UHD / AMD / NVIDIA OpenCL GPU hunter
gcc -O3 hunter_gpu_cl.c -lOpenCL -o hunter_gpu_cl
nice -n 15 ./hunter_gpu_cl >> gpu_cl_hits.log &

# 16 GiB NVMe-mmapped Prime Bitset (O(1) primality up to 274.8 BILLION; zero OOM risk)
g++ -O3 -march=native -pthread nvme_prime_engine.cpp -o nvme_prime_engine
nice -n 18 ./nvme_prime_engine /path/to/primes_16G.bin 4 >> nvme_hits.log &

# Apple Silicon Metal GPU + CPU hunter
clang++ -O3 -std=c++17 -framework Foundation -framework Metal hunter_metal.mm -o hunter_metal
nice -n 20 ./hunter_metal >> mac_metal_hits.log &

# 17 GiB RAM O(1) Prime Bitset + 16 GiB Meet-in-the-Middle Euler Sextic (74 pts, continuous epochs)
g++ -O3 -march=native -pthread hunter_ram_mitm.cpp -o hunter_ram_mitm
nice -n 17 ./hunter_ram_mitm 8 100 >> ram_hits.log &

# 0-Token Multi-Core Lean 4 Automated Tactic Sweeper (on /dev/shm RAMdisk)
python3 zero_token_lean_sweeper.py --fc-dir /path/to/formal-conjectures --stmts-dir ../oma_live/statements --queue queues/live_liquid_roots.jsonl --workers 2 --shm-dir /dev/shm/oma_sweep
```

---

## Mandatory Guardrails
- **100% genuine mathematics only:** zero `sorry`, `admit`, `axiom`, `#eval`, `native_decide`, or Lean-convention loopholes (`x/0=0`, `Nat` subtraction truncation, `sInf ∅ = 0`).
- **Every proof must pass `tools/check.sh`** (`verdict: "accepted"`, axioms `⊆ [propext, Classical.choice, Quot.sound]`).
- **Zero secrets:** never store or commit API keys, passwords, SSH private keys, or cookies.
