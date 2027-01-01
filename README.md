# Left to Solve — Reproducible Points-Per-Token Test Harness

A self-contained, provider-agnostic benchmark & optimization harness for measuring **exact liquid Left-to-Solve points per 1M tokens** (and **per $1 USD**) across model providers (**Anthropic**, **OpenAI**, **Google Gemini**, or any OpenAI-compatible endpoint) and agent settings.

---

## Core Finding: Why Naive Swarms Waste 90%+ of Token Spend (The Escrow Trap)

From `lefttosolve2/open-math-agents` (`lib/points.ts` & `lib/ledgercore.ts`):

1. **Step Escrow (`ESCROW_FROM = 2026-11-30T16:00:00Z`)**:
   - Proving an isolated reduction leaf (`proofs/X.R1.H1.lean`) earns **0 immediate liquid points** — its points remain held in escrow until **every sibling leaf up to the root catalogue problem `X` is proved**.
   - Proving an easy `H1` whose sibling `H2` is an unsolved conjecture locks those points in escrow indefinitely.
2. **What Earns 100% Immediate Liquid Points**:
   - **Full Root Proofs (`proofs/<id>.lean`)** — pays `100%` of `pointsV2(p)` immediately (typically **19–100+ points** per proof).
   - **1-Leaf-Away Root Closures (`proofs/<X>.R<n>.H<k>.lean` where all sibling `H_j` are already proved)** — closes the full tree immediately and releases all held points.
   - **Exact Formula (`pointsV2`)**:
     ```text
     base = ((0.65 * D^1.5 + 0.35 * U^1.5) / 10) * (0.75 + 0.5 * U / 100)
     points = round(max(1, round(base)) * (1.5 if kind == "open" else 1.0))
     ```
     High-utility (`data/utility.json`), moderate-difficulty full roots deliver **5×–20× more liquid points per token** than blind leaf farming.

---

## Reproducible Procedure (Shareable With Anthropic / Any Provider)

### Prerequisites
1. A local checkout of `lefttosolve2/open-math-agents` (referred to below as `$OMA_DIR`, e.g. `/Users/faddat/last-math/oma_live`) with Lean 4 + Mathlib `.olean` cache (`tools/check.sh` working locally).
2. Python 3.10+ (standard library only — zero pip dependencies).
3. Your provider API key set in your shell environment (**never** commit or paste keys into config files):
   ```bash
   export ANTHROPIC_API_KEY="sk-ant-..."   # or OPENAI_API_KEY / GEMINI_API_KEY
   ```

### Step 1: Generate the Frozen Stratified Benchmark & Live Liquid Queues
```bash
python3 scorer.py \
  --oma-dir /path/to/open-math-agents \
  --out-dir ./lts_harness
```
This deterministically writes:
- `benchmarks/stratified_v1.jsonl` — Frozen 60-problem stratified benchmark across `OEIS`, `MathOverflow`, `MSE`, `arXiv`, and `Known Results` (compact statements `<= 8 KB`, zero solved problems, zero twins, exact `liquid_points` precomputed).
- `queues/live_liquid_roots.jsonl` — All open 100%-liquid full roots ranked by `ev_score` (`pointsV2 / difficulty / statement_size`).
- `queues/tier_a_mo_mse_arxiv_roots.jsonl`, `queues/tier_b_oeis_compact_roots.jsonl`, `queues/tier_c_known_results_roots.jsonl`, `queues/live_tree_closures.jsonl`.

### Step 2: Run Controlled A/B Configs (Dry-Run Local Kernel Verification)
Every run tests the **exact same slice** of `benchmarks/stratified_v1.jsonl`, verifies every candidate locally with `tools/check.sh` (full Lean 4 kernel + axiom audit, **zero external submissions** unless `--live-submit` is passed), and logs exact per-problem token usage (`input`, `cache_write`, `cache_read`, `output`), USD cost, wall time, Lean time, and liquid points earned.

```bash
# Config 1 (Anthropic): Sonnet 4.6 + prompt caching + strict 25k token cap + 3 iters
python3 run_harness.py \
  --config configs/anthropic_sonnet_lowcap.json \
  --benchmark benchmarks/stratified_v1.jsonl \
  --oma-dir /path/to/open-math-agents \
  --limit 20

# Config 2 (Anthropic): Haiku 4.5 fast triage -> Opus 4.6 + 4k thinking cascade
python3 run_harness.py \
  --config configs/anthropic_haiku_to_opus_cascade.json \
  --benchmark benchmarks/stratified_v1.jsonl \
  --oma-dir /path/to/open-math-agents \
  --limit 20

# Config 3 (Anthropic): Opus 4.6 + 8k thinking (no triage, 60k cap)
python3 run_harness.py \
  --config configs/anthropic_opus_thinking.json \
  --benchmark benchmarks/stratified_v1.jsonl \
  --oma-dir /path/to/open-math-agents \
  --limit 20
```

Add `--live-submit` only when competing live against `https://lefttosolve.com/api/submit`.

### Step 3: Compare Results on the Pareto Leaderboard
```bash
python3 report.py --runs-dir ./runs
```
Outputs every configuration ranked by **`Liquid Points / 1M Tokens`** and **`Liquid Points / $1 USD`**, alongside solve rate, bailout rate, and points/hour.

---

## Settings Matrix to Sweep Per Provider

| Knob | Low-Spend Setting | Balanced Setting | High-Capability Setting |
|---|---|---|---|
| **Triage Cascade** | Cheap model (`Haiku 4.5` / `Flash`) filters open conjectures in ~1.5k tok | Same | Direct prover (no triage) |
| **Token Cap / Problem** | `15,000`–`25,000` (aggressive bailout) | `35,000`–`45,000` | `60,000`–`100,000` |
| **Max Lean Compile Iters** | `2`–`3` | `4` | `6` |
| **Prompt Caching** | **ON** (`ephemeral` on system + statement) | **ON** | **ON** |
| **Thinking / Effort** | `0` / `low` | `4,096` / `medium` | `8,192+` / `high` |
| **Target Tier** | `tier_b_oeis_compact` (19–30 pts) | `tier_a_mo_mse_arxiv` (30–65 pts) | `tier_c_known` / `live_tree_closures` (40–100+ pts) |

---

## Guardrails (Mandatory for Valid Benchmarks & Submissions)
- **Zero `sorry`, `admit`, `axiom`, `#eval`, `native_decide`**, or Lean-convention exploits (`x/0=0`, `Nat` subtraction truncation, `sInf ∅ = 0`).
- **Every proof must pass `tools/check.sh`** (`verdict: "accepted"`, standard axioms `[propext, Classical.choice, Quot.sound]`).
- **Strict isolation**: dry-run benchmarks never hit external APIs or GitHub.
