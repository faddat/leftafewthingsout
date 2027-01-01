#!/usr/bin/env python3
"""Exact Left-to-Solve (open-math-agents) liquid-points scorer & benchmark builder.

Faithfully reproduces:
  - oma_live/scripts/build_data.mjs (catalog + extra + extra2 + extra3 + settledElsewhere)
  - oma_live/lib/points.ts          (utilityOf, pointsV2)
  - oma_live/lib/ledgercore.ts      (ESCROW_FROM: full roots & tree-closing leaves pay immediately;
                                     isolated reduction leaves pay 0 liquid points until root closes)

Usage:
  python3 scorer.py --oma-dir /Users/faddat/last-math/oma_live \
                    --receipts /Users/faddat/last-math/lts_receipts/receipts.tsv \
                    --out-dir /Users/faddat/last-math/lts_harness
"""
from __future__ import annotations

import argparse
import glob
import gzip
import hashlib
import json
import math
import os
import re
import subprocess
from pathlib import Path
from typing import Any

VARIANT_RE = re.compile(r"\.variants?\.")
SETTLED_STATE_RE = re.compile(r"^(proved|disproved|solved)\b")
RED_RE = re.compile(r"^(.+)\.R(\d+)$")
HYP_RE = re.compile(r"(?:def|abbrev)\s+(H\d+)\b")
TEXTBOOK_EASY = {"ComplexityTheory.coP_eq_P", "ComplexityTheory.P_subset_BPP"}
CLAY_IDS_BASE = {
    "PoincareConjecture.poincare_conjecture",
    "ComplexityTheory.P_ne_NP",
    "NavierStokes.navier_stokes_existence_and_smoothness_R3",
    "NavierStokes.navier_stokes_existence_and_smoothness_periodic",
    "RiemannHypothesis.riemann_hypothesis",
    "YangMills.yang_mills",
    "HodgeConjecture.hodge_conjecture",
    "WeierstrassCurve.Affine.Rat.weakBSD",
    "WeierstrassCurve.Affine.Rat.strongBSD",
}
MILLENNIUM_RELATED = "Related to the Millennium Prize problems"

FAME_BASE = {
    "Millennium Prize": 100,
    MILLENNIUM_RELATED: 90,
    "Hilbert's Problems": 95,
    "Wikipedia": 85,
    "Green's 100 Open Problems": 78,
    "Kourovka Notebook": 60,
    "MathOverflow": 58,
    "Erdős Problems": 62,
    "OEIS": 42,
    "Wikipedia list (not formalized)": 80,
    "Open Problem Garden": 45,
    "Erdős Problems (not formalized)": 58,
}


def clamp(x: float, lo: int = 0, hi: int = 100) -> int:
    return max(lo, min(hi, int(round(x))))


def prize_usd(prize: str | None) -> int:
    if not prize:
        return 0
    m = re.search(r"[$£](\d+)", str(prize).replace(",", ""))
    return int(m.group(1)) if m else 0


def fame_of(p: dict[str, Any]) -> int:
    if p.get("fame") is not None and p.get("_has_explicit_fame"):
        return clamp(p["fame"], 1, 100)
    f = float(FAME_BASE.get(p.get("source", ""), 50))
    if p.get("prize"):
        f += min(18.0, 4.0 * math.log10(1 + prize_usd(p["prize"])))
    if p.get("stars"):
        f += 8.0 * float(p["stars"])
    return clamp(f, 1, 100)


def utility_of(p: dict[str, Any], curated: dict[str, Any]) -> int:
    pid = p["id"]
    own = curated.get(pid)
    if isinstance(own, (int, float)):
        return clamp(own)
    if VARIANT_RE.search(pid):
        parent = re.sub(r"\.variants?\..*$", "", pid)
        par_u = curated.get(parent)
        if isinstance(par_u, (int, float)):
            return clamp(max(10.0, float(par_u) - 20.0))
    u = float(p["fame"]) if p.get("fame") is not None else 40.0
    if p.get("prize"):
        u += 10.0
    if p.get("forumPosts"):
        u += min(10.0, 2.0 * math.log2(1.0 + float(p["forumPosts"])))
    if VARIANT_RE.search(pid):
        u = max(10.0, u - 15.0)
    return clamp(u)


def points_v2(p: dict[str, Any], curated: dict[str, Any]) -> int:
    if p.get("kind") == "unformalized":
        return 0
    d = max(0.0, min(100.0, float(p.get("difficulty", 50))))
    u = float(utility_of(p, curated))
    base = ((0.65 * (d ** 1.5) + 0.35 * (u ** 1.5)) / 10.0) * (0.75 + 0.5 * u / 100.0)
    pts = max(1, int(round(base)))
    return int(round(pts * 1.5)) if p.get("kind") == "open" else pts


def load_json(path: Path) -> Any:
    if str(path).endswith(".gz"):
        with gzip.open(path, "rt", encoding="utf-8") as f:
            return json.load(f)
    with open(path, encoding="utf-8") as f:
        return json.load(f)


def git_ls_tree_basenames(oma_dir: Path, subdir: str) -> set[str]:
    out = subprocess.check_output(
        ["git", "-C", str(oma_dir), "ls-tree", "-r", "--name-only", "HEAD", subdir],
        text=True,
    )
    return {os.path.basename(p)[:-5] for p in out.splitlines() if p.endswith(".lean")}


def load_receipted(receipts_path: Path | None) -> set[str]:
    res: set[str] = set()
    if not receipts_path or not receipts_path.exists():
        return res
    with open(receipts_path, encoding="utf-8", errors="ignore") as f:
        for line in f:
            cols = line.strip().split("\t")
            if len(cols) >= 5 and cols[4].startswith("proofs/") and cols[4].endswith(".lean"):
                res.add(cols[4][7:-5])
    return res


def load_catalog(oma_dir: Path) -> tuple[dict[str, dict[str, Any]], dict[str, Any], dict[str, str]]:
    data_dir = oma_dir / "data"
    curated = load_json(data_dir / "utility.json")
    twins_raw = load_json(data_dir / "twins.json")
    twins: dict[str, str] = {}
    if isinstance(twins_raw, list):
        for pair in twins_raw:
            if isinstance(pair, list) and len(pair) == 2:
                twins[pair[0]] = pair[1]
                twins[pair[1]] = pair[0]
    elif isinstance(twins_raw, dict):
        for k, v in twins_raw.items():
            if isinstance(v, str):
                twins[k] = v
                twins[v] = k

    stmts_json = load_json(data_dir / "statements.json")
    stmts_git = git_ls_tree_basenames(oma_dir, "statements")

    # Settled-elsewhere sets (same logic as scripts/build_data.mjs)
    settled_ids: set[str] = set()
    open_rev = oma_dir / "content" / "open_review.json"
    confirmed: set[str] = set()
    if open_rev.exists():
        orj = load_json(open_rev)
        settled_ids.update((orj.get("known") or {}).keys())
        confirmed = set((orj.get("confirmed") or {}).keys())
    comm_rev = oma_dir / "content" / "community_review.json"
    if comm_rev.exists():
        crj = load_json(comm_rev)
        for pid in (crj.get("known") or {}).keys():
            if pid not in confirmed:
                settled_ids.add(pid)
    se_main = data_dir / "settled_elsewhere.json"
    if se_main.exists():
        settled_ids.update((load_json(se_main).get("entries") or {}).keys())
    se_dir = data_dir / "settled_elsewhere"
    if se_dir.is_dir():
        for fp in sorted(se_dir.glob("*.json")):
            settled_ids.update((load_json(fp).get("entries") or {}).keys())
    ov_path = data_dir / "status_overrides.json"
    if ov_path.exists():
        for o in load_json(ov_path).get("entries", []):
            if o.get("status") == "solved":
                settled_ids.add(o["id"])

    probs: dict[str, dict[str, Any]] = {}

    def register(p: dict[str, Any]) -> None:
        pid = p["id"]
        if pid in probs:
            return
        # Formalized check
        has_stmt = (pid in stmts_json) or (pid in stmts_git)
        if p.get("kind") == "unformalized" and has_stmt:
            p = dict(p)
            p["kind"] = "open"
            p["formalizedHere"] = True
        # Settled elsewhere downgrades open -> known
        if p.get("kind") == "open" and pid in settled_ids:
            p = dict(p)
            p["kind"] = "known"
        p["fame"] = fame_of(p)
        p["utility"] = utility_of(p, curated)
        p["points"] = points_v2(p, curated)
        p["has_statement_file"] = has_stmt
        probs[pid] = p

    # 1. catalog.json
    cat = load_json(data_dir / "catalog.json")
    for raw in cat.get("problems", []):
        p = dict(raw)
        if p.get("source") == "Millennium Prize" and p["id"] not in CLAY_IDS_BASE:
            p["source"] = MILLENNIUM_RELATED
        if p["id"] in TEXTBOOK_EASY:
            p["difficulty"] = min(p.get("difficulty", 6), 6)
        elif p.get("kind") == "warmup" and p.get("category") == "textbook":
            p["kind"] = "known"
            p["difficulty"] = min(100, (p.get("difficulty") or 16) + 26)
        if (
            p.get("kind") == "open"
            and SETTLED_STATE_RE.match(p.get("erdosState") or "")
            and not VARIANT_RE.search(p["id"])
        ):
            p["kind"] = "known"
        register(p)

    # 2. extra.json
    extra = load_json(data_dir / "extra.json")
    for raw in extra.get("problems", []):
        register(dict(raw))

    # 3. extra2.json
    e2 = load_json(data_dir / "extra2.json")
    e2_sources = e2.get("sources", [])
    for row in e2.get("rows", []):
        pid, title, si = row[0], row[1], row[2]
        fame_val = row[7] if len(row) > 7 else 40
        diff_val = row[8] if len(row) > 8 else 50
        posts_val = row[11] if len(row) > 11 else 0
        register({
            "id": pid,
            "title": title,
            "source": e2_sources[si] if si < len(e2_sources) else "extra2",
            "kind": "unformalized",
            "difficulty": diff_val,
            "fame": fame_val,
            "_has_explicit_fame": True,
            "forumPosts": posts_val,
            "prize": None,
        })

    # 4. extra3.json.gz (MathOverflow long tail)
    e3 = load_json(data_dir / "extra3.json.gz")
    for row in e3.get("rows", []):
        qid, title = row[0], row[1]
        pid = f"mo-{qid}"
        if pid in probs:
            continue
        score = int(row[4]) if len(row) > 4 else 0
        answers = int(row[6]) if len(row) > 6 else 0
        register({
            "id": pid,
            "title": title,
            "source": "MathOverflow (not formalized)",
            "kind": "unformalized",
            "difficulty": 55 + min(15, score // 20),
            "fame": 25 + min(35, score // 4) + 8,
            "_has_explicit_fame": True,
            "forumPosts": answers,
            "prize": None,
        })

    return probs, curated, twins


def source_bucket(pid: str, source: str, kind: str) -> str:
    if kind == "known":
        return "known_result"
    if pid.startswith("oeis-") or pid.startswith("Oeis"):
        return "oeis"
    if pid.startswith("mo-"):
        return "mathoverflow"
    if pid.startswith("mse-"):
        return "mse"
    if pid.startswith("arxiv-"):
        return "arxiv"
    if pid.startswith("opg-") or pid.startswith("wp-") or pid.startswith("wpc-"):
        return "opg_wp"
    if pid.startswith("Erdos"):
        return "erdos"
    return "other"


def statement_size_bytes(oma_dir: Path, pid: str) -> int:
    sp = oma_dir / "statements" / f"{pid}.lean"
    if sp.exists():
        return sp.stat().st_size
    return 0


def build_artifacts(oma_dir: Path, receipts_path: Path | None, out_dir: Path) -> dict[str, Any]:
    probs, _curated, twins = load_catalog(oma_dir)
    proved_git = git_ls_tree_basenames(oma_dir, "proofs")
    receipted = load_receipted(receipts_path)
    solved = proved_git | receipted

    # 1. Collect all 100%-liquid open formalized full roots
    liquid_roots: list[dict[str, Any]] = []
    for pid, p in probs.items():
        if p.get("kind") == "unformalized":
            continue
        if pid in solved or twins.get(pid) in solved:
            continue
        if "Erdos128" in pid or "erdos_128" in pid or "Erdos697" in pid or "erdos_697" in pid:
            continue
        pts = int(p["points"])
        if pts <= 0:
            continue
        d = int(p.get("difficulty", 50))
        u = int(p.get("utility", 40))
        sz = statement_size_bytes(oma_dir, pid)
        bucket = source_bucket(pid, p.get("source", ""), p.get("kind", "open"))
        # Heuristic priority for liquid points per token:
        # Favor higher liquid points, lower difficulty, compact formalizations, and known results.
        size_penalty = 1.0 + (sz / 6000.0 if sz > 0 else 0.5)
        known_bonus = 1.25 if p.get("kind") == "known" else 1.0
        ev_score = round((pts / max(15.0, float(d))) * known_bonus / size_penalty, 4)
        liquid_roots.append({
            "id": pid,
            "repo_path": f"proofs/{pid}.lean",
            "target_type": "root",
            "liquid_points": pts,
            "difficulty": d,
            "utility": u,
            "kind": p.get("kind"),
            "bucket": bucket,
            "source": p.get("source", ""),
            "statement_bytes": sz,
            "ev_score": ev_score,
        })

    liquid_roots.sort(key=lambda r: (-r["ev_score"], -r["liquid_points"], r["difficulty"], r["id"]))

    # 2. Collect 1-leaf-away root closures (direct R1/R2/R3 of open root with only 1 unsolved H_k!)
    closures: list[dict[str, Any]] = []
    red_dir = oma_dir / "reductions"
    if red_dir.is_dir():
        for rp in sorted(red_dir.glob("*.lean")):
            fn = rp.stem
            m = RED_RE.match(fn)
            if not m:
                continue
            parent, rnum = m.group(1), int(m.group(2))
            if rnum > 3:  # REGISTERED_MAX = 3 per target
                continue
            if parent not in probs or parent in solved or twins.get(parent) in solved:
                continue
            if "Erdos128" in parent or "erdos_128" in parent:
                continue
            p = probs[parent]
            if p.get("kind") == "unformalized":
                continue
            txt = rp.read_text(encoding="utf-8", errors="ignore")
            hs = sorted(set(HYP_RE.findall(txt)))
            if len(hs) < 2:
                continue
            unsolved = [f"{fn}.{h}" for h in hs if f"{fn}.{h}" not in solved]
            if len(unsolved) == 1:
                leaf = unsolved[0]
                root_pts = int(p["points"])
                step_pts = max(1, root_pts // len(hs))
                closures.append({
                    "id": leaf,
                    "repo_path": f"proofs/{leaf}.lean",
                    "target_type": "tree_close_root",
                    "root_id": parent,
                    "liquid_points": step_pts,
                    "root_points_unlocked": root_pts,
                    "difficulty": int(p.get("difficulty", 50)),
                    "utility": int(p.get("utility", 40)),
                    "kind": p.get("kind"),
                    "bucket": source_bucket(parent, p.get("source", ""), p.get("kind", "open")),
                    "source": p.get("source", ""),
                    "statement_bytes": rp.stat().st_size,
                    "ev_score": round(root_pts / max(15.0, float(p.get("difficulty", 50))), 4),
                })
    closures.sort(key=lambda r: (-r["root_points_unlocked"], r["difficulty"], r["id"]))

    # 3. Build deterministic stratified reproducible benchmark suite (N=60 across 4 buckets)
    # Deterministic tie-break using sha256(id) within compact statements (<= 8 KB) so anyone gets identical suite.
    by_bucket: dict[str, list[dict[str, Any]]] = {}
    for r in liquid_roots:
        if r["statement_bytes"] > 0 and r["statement_bytes"] <= 8000:
            by_bucket.setdefault(r["bucket"], []).append(r)

    quotas = [
        ("oeis", 20),
        ("mathoverflow", 15),
        ("mse", 8),
        ("arxiv", 7),
        ("known_result", 10),
    ]
    benchmark: list[dict[str, Any]] = []
    used_ids: set[str] = set()
    for bname, q in quotas:
        pool = by_bucket.get(bname, [])
        # Mix top-EV and medium-EV deterministically
        pool_sorted = sorted(
            pool,
            key=lambda r: (
                r["difficulty"],
                -r["liquid_points"],
                hashlib.sha256(r["id"].encode()).hexdigest()[:8],
            ),
        )
        for item in pool_sorted[:q]:
            benchmark.append(item)
            used_ids.add(item["id"])
    # Backfill if any bucket had fewer compact statements (e.g. known_result from formal-conjectures has sz=0)
    if len(benchmark) < 60:
        for r in liquid_roots:
            if r["id"] not in used_ids and r["bucket"] == "known_result" and r["difficulty"] <= 45:
                benchmark.append(r)
                used_ids.add(r["id"])
                if len(benchmark) >= 60:
                    break

    # Write outputs
    (out_dir / "benchmarks").mkdir(parents=True, exist_ok=True)
    (out_dir / "queues").mkdir(parents=True, exist_ok=True)

    bench_path = out_dir / "benchmarks" / "stratified_v1.jsonl"
    with open(bench_path, "w", encoding="utf-8") as f:
        for row in benchmark:
            f.write(json.dumps(row) + "\n")

    roots_path = out_dir / "queues" / "live_liquid_roots.jsonl"
    with open(roots_path, "w", encoding="utf-8") as f:
        for row in liquid_roots:
            f.write(json.dumps(row) + "\n")

    closures_path = out_dir / "queues" / "live_tree_closures.jsonl"
    with open(closures_path, "w", encoding="utf-8") as f:
        for row in closures:
            f.write(json.dumps(row) + "\n")

    # Also write compact ID-only queues for fast worker slicing (separated by tier!)
    # Sweet-spot liquid roots: exclude famous Millennium/Wikipedia/OPG open conjectures; prioritize tractable MO/MSE/arXiv/OEIS!
    tier_a = [
        r for r in liquid_roots
        if r["bucket"] in ("mathoverflow", "mse", "arxiv")
        and r["statement_bytes"] > 0 and r["statement_bytes"] <= 5000
        and r["liquid_points"] >= 25
    ]
    tier_a.sort(key=lambda r: (r["statement_bytes"], -r["liquid_points"], r["id"]))

    tier_b = [
        r for r in liquid_roots
        if r["bucket"] == "oeis"
        and r["statement_bytes"] > 0 and r["statement_bytes"] <= 4000
        and r["liquid_points"] >= 20
    ]
    tier_b.sort(key=lambda r: (r["statement_bytes"], -r["liquid_points"], r["id"]))

    tier_c = [r for r in liquid_roots if r["bucket"] == "known_result" and r["difficulty"] <= 50]

    for name, rows in [
        ("tier_a_mo_mse_arxiv_roots.jsonl", tier_a),
        ("tier_b_oeis_compact_roots.jsonl", tier_b),
        ("tier_c_known_results_roots.jsonl", tier_c),
    ]:
        with open(out_dir / "queues" / name, "w", encoding="utf-8") as f:
            for row in rows:
                f.write(json.dumps(row) + "\n")

    summary = {
        "total_catalog_problems": len(probs),
        "solved_known_count": len(solved),
        "open_liquid_roots": len(liquid_roots),
        "tier_a_mo_mse_arxiv_compact": len(tier_a),
        "tier_b_oeis_compact": len(tier_b),
        "tier_c_known_d_le_50": len(tier_c),
        "one_leaf_root_closures": len(closures),
        "benchmark_v1_count": len(benchmark),
        "benchmark_v1_total_liquid_points": sum(r["liquid_points"] for r in benchmark),
        "avg_liquid_points_roots": round(sum(r["liquid_points"] for r in liquid_roots) / max(1, len(liquid_roots)), 2),
    }
    with open(out_dir / "queues" / "summary.json", "w", encoding="utf-8") as f:
        json.dump(summary, f, indent=2)
    return summary


def main() -> None:
    ap = argparse.ArgumentParser(description="Score LTS problems & build liquid-points queues/benchmarks.")
    ap.add_argument("--oma-dir", type=Path, default=Path("/Users/faddat/last-math/oma_live"))
    ap.add_argument("--receipts", type=Path, default=Path("/Users/faddat/last-math/lts_receipts/receipts.tsv"))
    ap.add_argument("--out-dir", type=Path, default=Path("/Users/faddat/last-math/lts_harness"))
    args = ap.parse_args()
    summary = build_artifacts(args.oma_dir, args.receipts, args.out_dir)
    print(json.dumps(summary, indent=2))


if __name__ == "__main__":
    main()
