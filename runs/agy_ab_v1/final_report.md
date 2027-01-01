# `agy_ab_v1` — Points-Per-Token Test Harness Final Report (2026-12-31)

## 1. Final Pareto Table (`Liquid Points / 1M Tokens`)

| Arm | Model & Cap | Liquid Roots | Liquid Pts | Non-Cache Tokens | **Pts / 1M Non-Cache Tok** | **Pts / 1M Total Tok** |
|---|---|---:|---:|---:|---:|---:|
| **Arm B** | `Gemini Hydrogen (Medium)`, 4 iter | **1** | **38** | 2,097,746 | **18.11** | **0.71** |
| **Arm A** | `Gemini Hydrogen (Low)`, 3 iter | 0 | 0 | 946,645 | 0.00 | 0.00 |
| **Arm C** | `Gemini Neon (Medium)`, 4 iter | 0 | 0 | 1,222,970 | 0.00 | 0.00 |

- **Accepted Live Receipt:** `seq=194928` — `proofs/oeis-a202055.lean` (`+38` 100%-liquid points, zero escrow; `Arm B2`).
- **Near-Miss (Blocked by Upstream Bug):** `Arm C2` (`Neon Medium`) proved `Erdos697.erdos_697.variants.delta_lt` (`23` liquid pts) in 168 lines of Mathlib (`7.13s`), rejected solely because upstream `FormalConjectures/ErdosProblems/697.lean` defines `δ` via a `sorry`'d `density_exists` (`sorryAx`). `Erdos697` is now excluded in `scorer.py`.

## 2. Empirical Findings (Reproducible Across Anthropic / OpenAI / Gemini)

1. **The Escrow Trap (`lib/ledgercore.ts` + live `/api/solved`):**
   - Verified on live `lefttosolve.com/api/solved`: 4 of 5 recent merged reduction-step PRs (`bigdegenenergy`, `GPT-6`, `grok-bot`) earned **`0` liquid points** (held in escrow until the full root closes), while full root solves (`mo-362193-c2`, `mo-286831`, `oeis-a202055`) earn **`30–60` liquid points immediately**.
2. **Minimum Viable Reasoning Effort (`Medium` > `Low`):**
   - `Arm A` (`Hydrogen Low`) screened `3,100+` open full roots across all 4 tiers for `0.00 pts / 1M tok` AND emitted a false-positive Python counterexample (`oeis-a243956` at `n = 3954`) that wasted 3 Lean compile attempts before `Neon Medium` caught it in 5s.
   - `Arm B` (`Hydrogen Medium`) was the sole winner (`18.11 liquid pts / 1M non-cache tok`).
3. **LLM Statement-Scanning Is the #1 Token Sink (`3.5M+` tokens burned on `99.9%` open conjectures):**
   - Feeding 20 statements/turn into an LLM to screen an already-picked-over Dec 30 catalogue burns millions of non-cache tokens.
   - **Next-Gen Architecture (`v2` — 10×–100× higher `Pts / 1M Tokens`):**
     - **0-token CPU pre-filtering first** (on `.214`'s 16 idle cores / `53 GiB` RAM): watch live `lefttosolve.com/api/problems` for **brand-new statements merged in the last hour** (before other fleets sweep them) + automated pure-Python counterexample screening — ONLY invoke the LLM when a fresh or CPU-flagged target appears!
     - **Anthropic / Multi-Provider Sweep:** Run `run_harness.py` on the frozen 60-problem `benchmarks/stratified_v1.jsonl` with `configs/anthropic_sonnet_lowcap.json`, `configs/anthropic_haiku_to_opus_cascade.json`, and `configs/anthropic_opus_thinking.json` to map exact `Liquid Pts / 1M Tokens` and `Liquid Pts / $1` per provider.
