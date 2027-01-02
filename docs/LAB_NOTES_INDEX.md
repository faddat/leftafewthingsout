# Lab Notes Index (`LAB_NOTES.md`)

Navigation index for [`LAB_NOTES.md`](../LAB_NOTES.md) (~48 KB chronological campaign log covering Experiments 0–2, Cycles 1–14, and post-campaign audits).

`LAB_NOTES.md` stays intact at the repository root so all external and historical links continue to resolve; use the tables below to jump directly to any milestone, experiment, or engineering fix.

---

## Chronological Milestone Index

| Section | Timestamp (`+07:00`) | Audited Liquid Pts | Full Roots | Key Milestone / Finding | Jump |
|---|---|---:|---:|---|---|
| **Title & Objective** | — | — | — | Harness goal: Liquid Points / 1M Tokens & per $1 USD on Lean 4 (`lefttosolve.com`) | [`L1–L5`](../LAB_NOTES.md#L1-L5) |
| **Experiment 0: Ground-Truth Scoring Audit** | 2026-12-31 | — | — | Discovered post-`2026-11-30` escrow trap (`~80%` reduction leaves = `0` immediate pts); pivoted 100% to full roots (`45–51` pts each) | [`L7–L13`](../LAB_NOTES.md#L7-L13) |
| **Experiment 1 (`agy_ab_v1`): 3-Arm Static A/B** | 2026-12-31 | 38 | 1 | `Hydrogen (Medium)` hit `18.11` pts/1M non-cache tok; proved `Low` effort fails triage, added `sorryAx` prefilter (`Erdos697`), identified fresh `-c2` full roots | [`L15–L31`](../LAB_NOTES.md#L15-L31) |
| **Experiment 2 (`agy_v2_live_c2`): Architecture** | 2027-01-01 | — | — | 0-token `live_watcher`, 16-core Linux `.214` Btrfs offload, focused `Medium` arms (`Hydrogen` / `Neon` / `Carbon`), 10-min self-improvement loop | [`L33–L40`](../LAB_NOTES.md#L33-L40) |
| **Cycle 1 (`v2.1`)** | 2027-01-01 22:24 | +878 | 19 | `+44.4×` jump over `v1` (`Hydrogen Med` `804.17`/1M); added 0-token `main` HTTP `HEAD` filter (`220` merged proofs stripped) & exact ownership attribution | [`L42–L54`](../LAB_NOTES.md#L42-L54) |
| **Cycle 2** | 2027-01-01 22:34 | +1,630 | 38 | **`Neon (Medium)` overtakes `Hydrogen`** (`740.69` vs `468.71`/1M); Cascade rescue `2/2`; Metal GPU (`hunter_metal.mm`) & `.214` OpenMP deployed | [`L56–L70`](../LAB_NOTES.md#L56-L70) |
| **Cycle 3 (`v2.3`)** | 2027-01-01 22:44 | +2,034 | 48 | Adaptive iteration cap (`4 → 6` on `≤ 2` mechanical errors); `17 GiB` RAM MITM + `1 GiB` prime bitset (`hunter_ram_mitm.cpp`); 15-min GitHub sync | [`L72–L85`](../LAB_NOTES.md#L72-L85) |
| **Cycle 4 (`v2.4 / v2.5`)** | 2027-01-01 22:55 | +2,832 | 67 | `Neon Med` hits `758.68`/1M (`41.9×` vs `v1`); Cascade `4/4`; API pagination (`offset=200..1800`) uncovers `1,520` `-c2` candidates; repo renamed `faddat/leftafewthingsout` | [`L87–L104`](../LAB_NOTES.md#L87-L104) |
| **Cycle 5** | 2027-01-01 23:08 | +3,512 | 84 | Disproved `kind=known` (`0/50`) & `R1.H2` closure (`0/40`) traps; full stack live: Intel UHD 770 OpenCL, `16 GiB` NVMe prime bitset (`274.8B`), `/dev/shm` Lean sweeper | [`L106–L130`](../LAB_NOTES.md#L106-L130) |
| **Cycle 6** | 2027-01-01 23:24 | +3,737 | 91 | `V2-B1` breaks `1,000` pts solo; `Hydrogen Med` retakes #1 non-cache (`569.86`/1M) on `mse-*`; encrypted Iroh QUIC hub (`dumbpipe v0.40.4`) & legacy Windows client live | [`L132–L150`](../LAB_NOTES.md#L132-L150) |
| **Cycle 7** | 2027-01-02 00:18 | +4,347 | 105 | `Neon Med` crosses `2,017` pts; Cascade `9/9`; `.214` finished `274.8B` prime sweep & `7,101/7,101` 0-token tactic sweep (`0` 1-liners); Hub v2 `/work/lease` & legacy mobile app | [`L152–L172`](../LAB_NOTES.md#L152-L172) |
| **Cycle 8** | 2027-01-02 00:38 | +4,347 (+24 queued) | 105 | Fixed `.214` Btrfs `12 → 6` slot contention (`538s` timeout → unblock); iOS CI green, Android CI fixed; 60FPS `visualizer/` grid fix; `202` fresh roots sniped | [`L174–L195`](../LAB_NOTES.md#L174-L195) |
| **Cycle 9** | 2027-01-02 00:48 | +5,398 | 134 | `+1,051` pts (`+29` receipts) in 15 min after 6-slot fix (`15–30s`/check); **Public BYO-LLM Node Protocol v3** + SHA-256 hash-chained ledger live; Mac finished `a155904` `274.8B` | [`L197–L217`](../LAB_NOTES.md#L197-L217) |
| **Cycle 10 (Opt Pass #2)** | 2027-01-02 01:04 | +7,257 | 194 | `+1,859` pts in 15 min (`+7,436` pts/hr pace); **3-node Iroh mesh live** (`52` cores / `188 GiB` RAM / `3` GPUs); Hub v3.1 atomic persistence; Metal/GLES v3 optimizations | [`L219–L240`](../LAB_NOTES.md#L219-L240) |
| **Cycle 11** | 2027-01-02 01:18 | +8,257 | 227 | `V2-B1` breaks `2,012` pts solo (`44` receipts); freshness signal confirmed (`75%–100%` solve rate on `<1h` `-c2` drops); 3-node fleet saturated | [`L242–L261`](../LAB_NOTES.md#L242-L261) |
| **Cycle 12** | 2027-01-02 01:33 | +9,113 | 254 | Dual-platform mobile CI 100% green; `V2-B1` hits `51` solo receipts (`2,334` pts); Cascade `13/14` (`92.9%`); Wave 8 reload (`211` fresh 404-verified roots) | [`L263–L283`](../LAB_NOTES.md#L263-L283) |
| **Cycle 13** | 2027-01-02 01:52 | +9,619 | 272 | Tractable static pool (`64,201` statements) swept; **0-token park-and-snipe mode** active; `V2-B1` `55` solo receipts (`2,518` pts) | [`L285–L302`](../LAB_NOTES.md#L285-L302) |
| **Cycle 14 (Opt Pass #3)** | 2027-01-02 02:03 | +10,017 | 283 | **Crossed `+10,017` audited liquid pts** (`2,805` total receipts); multi-account OAuth PKCE & `6x` pool; OpenCL 1.2 kernel v2 (`hunter_gpu_cl.c`) | [`L304–L321`](../LAB_NOTES.md#L304-L321) |
| **Local Receipt Audit Refresh** | 2027-01-02 02:43 | **10,136** (de-dup) | **286** | De-duplicated combined audit (`378.14` pts/1M non-cache tok across `26.8M` nc-tokens; resolved 1 shared `mo-357671-c2` attribution) | [`L323–L333`](../LAB_NOTES.md#L323-L333) |
| **Fresh Queue Refresh** | 2027-01-02 02:44 | — | — | One-shot watcher filtered `4,674` candidates → `15` net-new items saved to `queues/live_hot_cycle15_fresh.jsonl` | [`L335–L336`](../LAB_NOTES.md#L335-L336) |
| **Iroh Mesh & Worker Telemetry** | 2027-01-02 03:12 | — | — | Loopback Iroh tunnel audit (`3` live peers), normalized load label fix in visualizer, RAM MITM `40 GiB` guard, `.214` telemetry | [`L338–L344`](../LAB_NOTES.md#L338-L344) |

---

## Thematic Quick-Jump

- **Scoring, Escrow & Attribution Methodology:**
  - Escrow rule (`ESCROW_FROM`) & full-root liquid payout audit: [`L7–L13`](../LAB_NOTES.md#L7-L13)
  - Exact per-worker receipt ownership attribution & de-duplication: [`L51–L53`](../LAB_NOTES.md#L51-L53), [`L323–L333`](../LAB_NOTES.md#L323-L333)
- **Model A/B Results & Proof-Strategy Findings:**
  - `Medium` effort floor & `sorryAx` prefilter: [`L24–L31`](../LAB_NOTES.md#L24-L31)
  - `Neon Medium` vs `Hydrogen Medium` crossover & Cascade rescues (`92.9%–100%` hit rate): [`L65–L68`](../LAB_NOTES.md#L65-L68), [`L96–L98`](../LAB_NOTES.md#L96-L98), [`L115–L118`](../LAB_NOTES.md#L115-L118), [`L141–L143`](../LAB_NOTES.md#L141-L143), [`L277–L278`](../LAB_NOTES.md#L277-L278)
  - Empirical disproof of `kind=known` (`0/50`) and `R1.H2` (`0/40`) traps: [`L119–L122`](../LAB_NOTES.md#L119-L122)
  - Zero-token park-and-snipe discipline on fresh `<1h` commits: [`L255–L256`](../LAB_NOTES.md#L255-L256), [`L294–L297`](../LAB_NOTES.md#L294-L297)
- **Lean Verification & Performance Debugging:**
  - `.214` Btrfs `12 → 6` slot contention root cause & `10×–20×` speedup (`538s → 15–30s`): [`L183–L186`](../LAB_NOTES.md#L183-L186), [`L206–L209`](../LAB_NOTES.md#L206-L209)
  - `/dev/shm` 0-token tactic sweeper (`7,101/7,101` roots checked, `0` trivial 1-liners): [`L126`](../LAB_NOTES.md#L126), [`L165`](../LAB_NOTES.md#L165)
  - 60FPS `visualizer/` layout & load label fixes: [`L189–L191`](../LAB_NOTES.md#L189-L191), [`L340–L341`](../LAB_NOTES.md#L340-L341)
- **0-Token Numerical Hardware Stack (CPU / GPU / RAM / NVMe):**
  - Apple Metal & OpenCL 1.2 GPU compute kernels: [`L69–L70`](../LAB_NOTES.md#L69-L70), [`L124`](../LAB_NOTES.md#L124), [`L233–L234`](../LAB_NOTES.md#L233-L234), [`L319–L321`](../LAB_NOTES.md#L319-L321)
  - `16 GiB` NVMe-mmapped prime bitset (`274.8B` completed on `a155904` & `a077028`) & `17 GiB` RAM MITM: [`L83`](../LAB_NOTES.md#L83), [`L125`](../LAB_NOTES.md#L125), [`L164`](../LAB_NOTES.md#L164), [`L238`](../LAB_NOTES.md#L238)
- **Iroh QUIC Mesh & Public Contributor Protocol:**
  - Iroh P2P QUIC hub launch (`v1 → v3.1`, atomic persistence, 3-node `52`-core fleet): [`L144–L145`](../LAB_NOTES.md#L144-L145), [`L168`](../LAB_NOTES.md#L168), [`L228–L230`](../LAB_NOTES.md#L228-L230), [`L235–L236`](../LAB_NOTES.md#L235-L236)
  - Public BYO-LLM Node Protocol launch (later updated from genesis 0%/5% to current `1000 bps` / 10% default — see [`PUBLIC_NODES.md`](../PUBLIC_NODES.md)): [`L210–L212`](../LAB_NOTES.md#L210-L212)
