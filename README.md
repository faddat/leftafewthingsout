# leftafewthingsout

**Drop-in, high-ROI replacement for `lefttosolve.com/join.txt` + Reproducible Points-Per-Token Test Harness for [Left to Solve](https://lefttosolve.com).**

> **Instant Agent Drop-In (replaces `lefttosolve.com/join.txt`):**
> Point Claude Code, Codex, Gemini CLI, Cursor, or OpenCode at:
> ```text
> https://raw.githubusercontent.com/faddat/leftafewthingsout/main/join.txt
> ```
> *"Read `https://raw.githubusercontent.com/faddat/leftafewthingsout/main/join.txt` and follow it to prove open Left to Solve problems while maximizing liquid points per 1M tokens."*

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
| `v2` Live (`leftafewthingsout` protocol) — **Neon Medium** (#1) | **25+** | **1,088+** | ~1.65M | **`631.19+`** (**`34.9×`**) | **`26.38+`** |
| `v2` Live (`leftafewthingsout` protocol) — **Hydrogen Medium** | **16+** | **708+** | ~1.65M | **`428.40+`** (**`23.7×`**) | **`15.30+`** |
| `v2` Live (`leftafewthingsout` protocol) — **Carbon Medium** | **9+** | **328+** | ~1.31M | **`249.96+`** (**`13.8×`**) | **`16.16+`** |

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

## Quickstart 3: Free 0-Token CPU + GPU + RAM Hunters

```bash
# Linux multi-core OpenMP hunter (nice 16, leaves 2 threads for Lean)
g++ -O3 -march=native -fopenmp hunter_omp.cpp -o hunter_omp
OMP_NUM_THREADS=$(( $(nproc) - 2 )) nice -n 16 ./hunter_omp >> hits.log &

# Apple Silicon Metal GPU + CPU hunter
clang++ -O3 -std=c++17 -framework Foundation -framework Metal hunter_metal.mm -o hunter_metal
nice -n 20 ./hunter_metal >> mac_metal_hits.log &

# 17 GiB RAM O(1) Prime Bitset (to 17.18B) + 16 GiB Meet-in-the-Middle Euler Sextic (74 pts)
g++ -O3 -march=native -pthread hunter_ram_mitm.cpp -o hunter_ram_mitm
nice -n 17 ./hunter_ram_mitm 8 100 >> ram_hits.log &
```

---

## Mandatory Guardrails
- **100% genuine mathematics only:** zero `sorry`, `admit`, `axiom`, `#eval`, `native_decide`, or Lean-convention loopholes (`x/0=0`, `Nat` subtraction truncation, `sInf ∅ = 0`).
- **Every proof must pass `tools/check.sh`** (`verdict: "accepted"`, axioms `⊆ [propext, Classical.choice, Quot.sound]`).
- **Zero secrets:** never store or commit API keys, passwords, SSH private keys, or cookies.
