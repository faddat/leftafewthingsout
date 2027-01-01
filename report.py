#!/usr/bin/env python3
"""Pareto Leaderboard Reporter for the Left-to-Solve Points-Per-Token Test Harness.

Aggregates:
  1. Standard harness runs in runs/*/trials.jsonl (Anthropic, OpenAI, Gemini, etc.)
  2. Optional live Antigravity subagent telemetry (--ingest-agy <conv_ids_json>)

Primary optimization metric: LIQUID POINTS PER 1M TOKENS (and LIQUID POINTS PER $1).
"""
from __future__ import annotations

import argparse
import json
from pathlib import Path
from typing import Any


def summarize_trials(run_name: str, cfg: dict[str, Any], trials: list[dict[str, Any]]) -> dict[str, Any]:
    n = len(trials)
    solved = [t for t in trials if t.get("verdict") == "accepted"]
    bailed = [t for t in trials if str(t.get("verdict", "")).startswith("bailed")]
    pts = sum(int(t.get("liquid_points_earned", 0)) for t in trials)
    tok = sum(sum((t.get("usage") or {}).values()) + sum((t.get("triage_usage") or {}).values()) for t in trials)
    non_cache_tok = sum(
        (t.get("usage") or {}).get("input_tokens", 0)
        + (t.get("usage") or {}).get("cache_write_tokens", 0)
        + (t.get("usage") or {}).get("output_tokens", 0)
        + (t.get("triage_usage") or {}).get("input_tokens", 0)
        + (t.get("triage_usage") or {}).get("output_tokens", 0)
        for t in trials
    )
    usd = sum(float(t.get("est_usd", 0.0)) for t in trials)
    wall = sum(float(t.get("wall_seconds", 0.0)) for t in trials)
    return {
        "run": run_name,
        "provider": cfg.get("provider", "?"),
        "model": cfg.get("model", "?"),
        "triage": cfg.get("triage_model") or "-",
        "max_iters": cfg.get("max_iters", "-"),
        "token_cap": cfg.get("token_cap_per_problem", "-"),
        "n": n,
        "solved": len(solved),
        "solve_rate_pct": round(100.0 * len(solved) / max(1, n), 1),
        "bail_rate_pct": round(100.0 * len(bailed) / max(1, n), 1),
        "liquid_pts": pts,
        "total_tokens": tok,
        "non_cache_tokens": non_cache_tok,
        "pts_per_1m_tokens": round((pts / tok * 1_000_000.0) if tok else 0.0, 2),
        "pts_per_1m_noncache": round((pts / non_cache_tok * 1_000_000.0) if non_cache_tok else 0.0, 2),
        "est_usd": round(usd, 4),
        "pts_per_usd": round((pts / usd) if usd > 0 else 0.0, 2),
        "pts_per_hour": round((pts / wall * 3600.0) if wall > 0 else 0.0, 1),
    }


def main() -> None:
    ap = argparse.ArgumentParser(description="Print Pareto points-per-token leaderboard across harness runs.")
    ap.add_argument("--runs-dir", type=Path, default=Path("/Users/faddat/last-math/lts_harness/runs"))
    ap.add_argument("--json", action="store_true")
    args = ap.parse_args()

    rows: list[dict[str, Any]] = []
    if args.runs_dir.is_dir():
        for rdir in sorted(args.runs_dir.iterdir()):
            tfile = rdir / "trials.jsonl"
            if not tfile.exists():
                continue
            cfg_file = rdir / "config.json"
            cfg = json.loads(cfg_file.read_text(encoding="utf-8")) if cfg_file.exists() else {}
            trials = [json.loads(l) for l in tfile.read_text(encoding="utf-8").splitlines() if l.strip()]
            if trials:
                rows.append(summarize_trials(rdir.name, cfg, trials))

    rows.sort(key=lambda r: (-r["pts_per_1m_tokens"], -r["pts_per_usd"], -r["liquid_pts"]))
    if args.json:
        print(json.dumps(rows, indent=2))
        return

    if not rows:
        print("No completed runs found in", args.runs_dir)
        return

    hdr = f"{'RUN':34s} {'PROVIDER':10s} {'MODEL':20s} {'SOLVED':7s} {'PTS':5s} {'PTS/1M_TOK':10s} {'PTS/$1':8s} {'PTS/HR':7s}"
    print(hdr)
    print("-" * len(hdr))
    for r in rows:
        print(
            f"{r['run'][:34]:34s} {r['provider'][:10]:10s} {r['model'][:20]:20s} "
            f"{r['solved']:2d}/{r['n']:<4d} {r['liquid_pts']:5d} {r['pts_per_1m_tokens']:10.2f} "
            f"{r['pts_per_usd']:8.2f} {r['pts_per_hour']:7.1f}"
        )


if __name__ == "__main__":
    main()
