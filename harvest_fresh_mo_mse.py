#!/usr/bin/env python3
"""
0-Token Fresh MO/MSE/arXiv Root Harvester & Statement-Compactness Ranker (v2.4)
Queries live lefttosolve.com/api/problems + local live_liquid_roots.jsonl for
100% liquid open `mo-*`, `mse-*`, and `arxiv-*` roots (excluding open OEIS/WP conjectures),
verifies HTTP 404 on live GitHub main/proofs/<id>.lean, caches statements locally,
rejects sorryAx traps, and ranks by compactness + liquid points for maximal Pts / 1M Tokens!
"""
import argparse
import concurrent.futures
import json
import pathlib
import re
import time
import urllib.error
import urllib.request

DEFAULT_ROOT = pathlib.Path(__file__).resolve().parent
DEFAULT_OMA = DEFAULT_ROOT.parent / "oma_live"
ROOT = DEFAULT_ROOT
OMA = DEFAULT_OMA
STMTS = OMA / "statements"
RECEIPTS = OMA / "receipts.tsv"
OUT = ROOT / "queues" / "live_fresh_mo_mse_arxiv.jsonl"

EXCLUDED = {"Erdos128", "Erdos697"}
UA = {"User-Agent": "lts-points-per-token-harness/2.4"}


def load_receipt_ids():
    ids = set()
    for rp in [RECEIPTS, OMA.parent / "lts_receipts" / "receipts.tsv"]:
        if rp.exists():
            for line in rp.read_text(errors="ignore").splitlines():
                parts = line.split("\t")
                if len(parts) >= 3:
                    ids.add(parts[2].replace("proofs/", "").replace(".lean", "").strip())
    return ids


def fetch_json(url, timeout=15):
    req = urllib.request.Request(url, headers=UA)
    with urllib.request.urlopen(req, timeout=timeout) as r:
        return json.loads(r.read())


def head_is_open(pid):
    """True if proofs/<pid>.lean returns 404 on live GitHub main."""
    url = f"https://raw.githubusercontent.com/lefttosolve2/open-math-agents/main/proofs/{pid}.lean"
    req = urllib.request.Request(url, method="HEAD", headers=UA)
    try:
        with urllib.request.urlopen(req, timeout=10) as r:
            return r.status == 404
    except urllib.error.HTTPError as e:
        return e.code == 404
    except Exception:
        return False


def fetch_stmt(pid):
    p = STMTS / f"{pid}.lean"
    if p.exists() and p.stat().st_size > 10:
        return p.read_text(errors="ignore")
    url = f"https://raw.githubusercontent.com/lefttosolve2/open-math-agents/main/statements/{pid}.lean"
    req = urllib.request.Request(url, headers=UA)
    try:
        with urllib.request.urlopen(req, timeout=10) as r:
            txt = r.read().decode("utf-8", errors="ignore")
            p.write_text(txt)
            return txt
    except Exception:
        return ""


def has_sorry_before_main(txt):
    idx = txt.find("theorem main")
    if idx == -1:
        return True
    prefix = txt[:idx]
    return bool(re.search(r"\bsorry\b|\badmit\b|\baxiom\b", prefix))


def stmt_compactness_score(pid, pts, txt):
    """Higher = cleaner, shorter, more Mathlib-tractable high-ROI liquid root."""
    if not txt or "theorem main" not in txt or has_sorry_before_main(txt):
        return None
    lines = [l for l in txt.splitlines() if l.strip() and not l.strip().startswith("--") and not l.strip().startswith("/-")]
    nlines = len(lines)
    # Count custom defs/structures before theorem main
    prefix = txt[: txt.find("theorem main")]
    n_defs = len(re.findall(r"^\s*(?:def|noncomputable def|structure|class|inductive|abbrev)\b", prefix, re.M))
    # Bonus for fresh -c2/-c3/-c4 or recent mo-5 / mo-4 / mse- / arxiv-
    fresh_bonus = 25.0 if re.search(r"-c[2-9]$", pid) else 0.0
    if pid.startswith("mo-5") or pid.startswith("mse-5") or pid.startswith("mse-4"):
        fresh_bonus += 15.0
    elif pid.startswith("mo-4") or pid.startswith("mo-3") or pid.startswith("mse-"):
        fresh_bonus += 10.0
    elif pid.startswith("arxiv-"):
        fresh_bonus += 8.0
    # Penalize huge boilerplate statements (> 80 code lines or > 5 custom defs)
    len_penalty = max(0, nlines - 18) * 1.2 + n_defs * 6.0
    # Slight penalty for heavy bespoke/obscure imports or complex analysis/measure theory if huge
    score = float(pts) + fresh_bonus - len_penalty
    return {
        "id": pid,
        "liquid_points": int(pts),
        "code_lines": nlines,
        "custom_defs": n_defs,
        "score": round(score, 2),
    }


def main():
    global ROOT, OMA, STMTS, RECEIPTS, OUT
    ap = argparse.ArgumentParser(description="0-Token Fresh MO/MSE/arXiv Root Harvester & Compactness Ranker")
    ap.add_argument("--oma-dir", default=str(DEFAULT_OMA), help="Path to open-math-agents checkout (default: ../oma_live)")
    ap.add_argument("--out-dir", default=str(DEFAULT_ROOT), help="Path to harness output dir (default: repo root)")
    args = ap.parse_args()
    ROOT = pathlib.Path(args.out_dir).resolve()
    OMA = pathlib.Path(args.oma_dir).resolve()
    STMTS = OMA / "statements"
    STMTS.mkdir(parents=True, exist_ok=True)
    RECEIPTS = OMA / "receipts.tsv"
    OUT = ROOT / "queues" / "live_fresh_mo_mse_arxiv.jsonl"

    t0 = time.time()
    done = load_receipt_ids()
    candidates = {}  # id -> pts

    # 1. Query live lefttosolve.com/api/problems across fresh prefixes & recent pages
    queries = [
        "https://lefttosolve.com/api/problems?status=open&sort=newest&limit=200",
        "https://lefttosolve.com/api/problems?status=open&q=mo-51&limit=100",
        "https://lefttosolve.com/api/problems?status=open&q=mo-50&limit=100",
        "https://lefttosolve.com/api/problems?status=open&q=mo-4&limit=100",
        "https://lefttosolve.com/api/problems?status=open&q=mse-5&limit=100",
        "https://lefttosolve.com/api/problems?status=open&q=mse-4&limit=100",
        "https://lefttosolve.com/api/problems?status=open&q=mse-3&limit=100",
        "https://lefttosolve.com/api/problems?status=open&q=arxiv-2&limit=100",
        "https://lefttosolve.com/api/problems?status=open&q=-c2&limit=200",
        "https://lefttosolve.com/api/problems?status=open&q=-c3&limit=200",
    ]
    api_hits = 0
    for url in queries:
        try:
            data = fetch_json(url)
            items = data if isinstance(data, list) else data.get("problems", data.get("items", []))
            for it in items:
                pid = it.get("id") or ""
                if not pid or pid in done or pid in EXCLUDED:
                    continue
                if not (pid.startswith("mo-") or pid.startswith("mse-") or pid.startswith("arxiv-")):
                    continue
                pts = it.get("points") or it.get("liquid_points") or 40
                candidates[pid] = max(candidates.get(pid, 0), int(pts))
                api_hits += 1
        except Exception:
            pass

    # 2. Also scan local live_liquid_roots.jsonl for compact mo-/mse-/arxiv- roots (top 350)
    liq = ROOT / "queues" / "live_liquid_roots.jsonl"
    if liq.exists():
        local_pool = []
        for line in liq.read_text(errors="ignore").splitlines():
            if not line.strip():
                continue
            r = json.loads(line)
            pid = r["id"]
            if pid in done or pid in EXCLUDED or pid in candidates:
                continue
            if pid.startswith("mo-") or pid.startswith("mse-") or pid.startswith("arxiv-"):
                pts = int(r.get("liquid_points") or r.get("points") or 40)
                if 25 <= pts <= 75:
                    local_pool.append((pid, pts))
        # Prefer newest/highest IDs (mo-5xx, mse-5xx, arxiv-25xx) first, plus a diverse slice
        local_pool.sort(key=lambda x: (x[0].startswith("mse-5"), x[0].startswith("mo-5"), x[0].startswith("mse-4"), x[0].startswith("mo-4"), x[1]), reverse=True)
        for pid, pts in local_pool[:300]:
            candidates[pid] = pts

    print(f"Collected {len(candidates)} candidate mo/mse/arxiv roots (api_hits={api_hits}). Running parallel HEAD + statement compactness filter...")

    # 3. Parallel HTTP HEAD check on live GitHub main/proofs/<id>.lean
    open_ids = []
    with concurrent.futures.ThreadPoolExecutor(max_workers=24) as ex:
        futs = {ex.submit(head_is_open, pid): pid for pid in candidates}
        for fut in concurrent.futures.as_completed(futs):
            pid = futs[fut]
            if fut.result():
                open_ids.append(pid)

    print(f"HTTP HEAD verified {len(open_ids)}/{len(candidates)} still 404-open on live main.")

    # 4. Parallel statement fetch & 0-token compactness scoring
    ranked = []
    with concurrent.futures.ThreadPoolExecutor(max_workers=24) as ex:
        futs = {ex.submit(fetch_stmt, pid): pid for pid in open_ids}
        for fut in concurrent.futures.as_completed(futs):
            pid = futs[fut]
            txt = fut.result()
            sc = stmt_compactness_score(pid, candidates[pid], txt)
            if sc is not None:
                ranked.append(sc)

    ranked.sort(key=lambda r: (r["score"], -r["code_lines"], r["liquid_points"]), reverse=True)
    OUT.parent.mkdir(parents=True, exist_ok=True)
    with OUT.open("w") as f:
        for r in ranked:
            f.write(json.dumps(r) + "\n")

    print(f"Wrote {len(ranked)} pre-screened compact mo/mse/arxiv roots to {OUT} in {time.time()-t0:.1f}s!")
    print("Top 15:")
    for r in ranked[:15]:
        print(f"  {r['id']:28s} pts={r['liquid_points']:3d} lines={r['code_lines']:3d} defs={r['custom_defs']} score={r['score']}")


if __name__ == "__main__":
    main()
