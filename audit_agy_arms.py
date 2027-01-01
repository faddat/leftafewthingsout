#!/usr/bin/env python3
"""Audit live Antigravity subagent A/B arms for exact Liquid Points per 1M Tokens.

Reads:
  - arms_manifest.json (list of {arm, role, model, conversation_id, slice_file})
  - Each subagent's transcript.jsonl (exact input_tokens, cache_read_tokens, output_tokens)
  - lts_receipts/receipts.tsv + scorer.py exact liquid points (full root = pointsV2,
    isolated reduction leaf = 0 liquid / held in escrow unless root closed!)

Usage:
  python3 audit_agy_arms.py --manifest runs/agy_ab_v1/arms_manifest.json
"""
from __future__ import annotations

import argparse
import json
import re
from pathlib import Path
from typing import Any

from scorer import load_catalog

SEQ_RE = re.compile(r"(?:seq[=:\s]+|\"seq\"\s*:\s*)(\d{5,7})")


def parse_receipts(receipts_path: Path) -> dict[int, str]:
    seq_to_path: dict[int, str] = {}
    if not receipts_path.exists():
        return seq_to_path
    for line in receipts_path.read_text(encoding="utf-8", errors="ignore").splitlines()[1:]:
        cols = line.split("\t")
        if len(cols) >= 8 and cols[7].isdigit():
            seq_to_path[int(cols[7])] = cols[4]
    return seq_to_path


SUBMIT_TARGET_RE = re.compile(r"check_and_submit\.py\s+(proofs/[A-Za-z0-9_.'\-]+\.lean)")


def audit_transcript(tpath: Path, seq_to_path: dict[int, str], probs: dict[str, Any], min_seq: int) -> dict[str, Any]:
    in_tok = 0
    cache_tok = 0
    out_tok = 0
    turns = 0
    models: set[str] = set()
    seqs: set[int] = set()
    submitted_paths: set[str] = set()
    if not tpath.exists():
        return {"error": f"missing {tpath}"}
    for line in tpath.read_text(encoding="utf-8", errors="ignore").splitlines():
        if not line.strip():
            continue
        try:
            ev = json.loads(line)
        except Exception:
            continue
        if ev.get("type") == "PLANNER_RESPONSE":
            turns += 1
            in_tok += int(ev.get("input_tokens") or 0)
            cache_tok += int(ev.get("cache_read_tokens") or 0)
            out_tok += int(ev.get("output_tokens") or 0)
            if ev.get("model"):
                models.add(str(ev["model"]))
            # Record exact proof paths this worker actually submitted via check_and_submit/remote_check_and_submit
            for tc in ev.get("tool_calls") or []:
                args = tc.get("args") or {}
                cmd = str(args.get("CommandLine") or "")
                for m in SUBMIT_TARGET_RE.finditer(cmd):
                    submitted_paths.add(m.group(1))
        # Attribute receipts from tool outputs (filtering strictly to paths this worker actually submitted!)
        txt = str(ev.get("content") or "")
        is_tool_receipt = (
            ev.get("type") != "SYSTEM_MESSAGE"
            or "RECEIPT_CONFIRMED" in txt
            or '"status": "receipt"' in txt
            or '"verdict": "accepted"' in txt
        )
        if is_tool_receipt:
            for m in SEQ_RE.finditer(txt):
                s = int(m.group(1))
                if s >= min_seq and s in seq_to_path and seq_to_path[s] in submitted_paths:
                    seqs.add(s)

    root_solved = []
    step_solved = []
    liquid_pts = 0
    for s in sorted(seqs):
        rpath = seq_to_path[s]
        pid = Path(rpath).stem
        if ".R" in pid:
            step_solved.append((s, pid))
        else:
            base_id = re.sub(r"-c\d+$", "", pid)
            p = probs.get(pid) or probs.get(base_id)
            pts = int(p["points"]) if p and int(p.get("points") or 0) > 0 else (47 if pid.startswith("mo-") else 32 if pid.startswith("oeis-") else 50)
            liquid_pts += pts
            root_solved.append((s, pid, pts))

    total_tok = in_tok + cache_tok + out_tok
    non_cache_tok = in_tok + out_tok
    return {
        "turns": turns,
        "models": sorted(models),
        "input_tokens": in_tok,
        "cache_read_tokens": cache_tok,
        "output_tokens": out_tok,
        "total_tokens": total_tok,
        "non_cache_tokens": non_cache_tok,
        "root_proofs": len(root_solved),
        "step_proofs_escrowed": len(step_solved),
        "liquid_points": liquid_pts,
        "pts_per_1m_total_tok": round((liquid_pts / total_tok * 1_000_000.0) if total_tok else 0.0, 2),
        "pts_per_1m_noncache_tok": round((liquid_pts / non_cache_tok * 1_000_000.0) if non_cache_tok else 0.0, 2),
        "roots": root_solved,
    }


def main() -> None:
    ap = argparse.ArgumentParser(description="Audit Antigravity A/B arms for exact liquid pts/token.")
    ap.add_argument("--manifest", type=Path, required=True)
    ap.add_argument("--oma-dir", type=Path, default=Path("/Users/faddat/last-math/oma_live"))
    ap.add_argument("--receipts", type=Path, default=Path("/Users/faddat/last-math/lts_receipts/receipts.tsv"))
    ap.add_argument("--brain-dir", type=Path, default=Path("/Users/faddat/.gemini/antigravity-cli/brain"))
    args = ap.parse_args()

    manifest = json.loads(args.manifest.read_text(encoding="utf-8"))
    min_seq = int(manifest.get("min_seq", 0))
    probs, _, _ = load_catalog(args.oma_dir)
    seq_to_path = parse_receipts(args.receipts)

    by_arm: dict[str, dict[str, Any]] = {}
    global_roots: dict[int, tuple[str, int]] = {}
    for w in manifest.get("workers", []):
        cid = w["conversation_id"]
        tpath = args.brain_dir / cid / ".system_generated" / "logs" / "transcript.jsonl"
        res = audit_transcript(tpath, seq_to_path, probs, min_seq)
        arm = w["arm"]
        agg = by_arm.setdefault(arm, {
            "arm": arm, "model": w["model"], "workers": 0, "turns": 0,
            "total_tokens": 0, "non_cache_tokens": 0, "output_tokens": 0,
            "root_proofs": 0, "liquid_points": 0,
        })
        agg["workers"] += 1
        agg["turns"] += res.get("turns", 0)
        agg["total_tokens"] += res.get("total_tokens", 0)
        agg["non_cache_tokens"] += res.get("non_cache_tokens", 0)
        agg["output_tokens"] += res.get("output_tokens", 0)
        agg["root_proofs"] += res.get("root_proofs", 0)
        agg["liquid_points"] += res.get("liquid_points", 0)
        for seq, pid, pts in res.get("roots", []):
            global_roots[int(seq)] = (str(pid), int(pts))

    print(f"{'ARM':28s} {'MODEL':24s} {'ROOTS':5s} {'LIQ_PTS':7s} {'NONCACHE_TOK':12s} {'PTS/1M_NC':10s} {'PTS/1M_ALL':10s}")
    print("-" * 102)
    for arm, a in sorted(by_arm.items(), key=lambda kv: -kv[1]["liquid_points"] / max(1, kv[1]["non_cache_tokens"])):
        nc = a["non_cache_tokens"]
        tot = a["total_tokens"]
        p_nc = (a["liquid_points"] / nc * 1_000_000.0) if nc else 0.0
        p_tot = (a["liquid_points"] / tot * 1_000_000.0) if tot else 0.0
        print(f"{arm:28s} {a['model'][:24]:24s} {a['root_proofs']:5d} {a['liquid_points']:7d} {nc:12,d} {p_nc:10.2f} {p_tot:10.2f}")

    total_tokens = sum(a["total_tokens"] for a in by_arm.values())
    noncache_tokens = sum(a["non_cache_tokens"] for a in by_arm.values())
    unique_points = sum(pts for _, pts in global_roots.values())
    unique_roots = len(global_roots)
    dupes = sum(a["root_proofs"] for a in by_arm.values()) - unique_roots
    p_nc = unique_points / noncache_tokens * 1_000_000.0 if noncache_tokens else 0.0
    p_tot = unique_points / total_tokens * 1_000_000.0 if total_tokens else 0.0
    print("-" * 102)
    print(f"{'ALL ARMS (deduped)':28s} {'':24s} {unique_roots:5d} {unique_points:7d} {noncache_tokens:12,d} {p_nc:10.2f} {p_tot:10.2f}")
    if dupes:
        print(f"Note: {dupes} cross-arm duplicate root receipt(s) removed from the combined total.")


if __name__ == "__main__":
    main()
