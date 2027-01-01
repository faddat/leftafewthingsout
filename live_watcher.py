#!/usr/bin/env python3
"""0-Token Continuous Live Statement Watcher & CPU Pre-Filter for Left to Solve.

Continuously discovers brand-new, unsolved, 100%-liquid full root problems
(especially freshly merged `-c2`/`-c3` corrections and brand-new `statements/*.lean`
worth 30-65 liquid points each) using ZERO LLM tokens:
  1. Polls live https://lefttosolve.com/api/problems?q=-c2&unsolved=1 (and -c3 / open).
  2. Polls read-only GitHub commits touching `statements/` on lefttosolve2/open-math-agents.
  3. Cross-checks against live /api/solved, local receipts.tsv, and HEAD:proofs/.
  4. Fetches statements/*.lean directly from raw.githubusercontent.com into oma_live/statements/.
  5. Scores every candidate with 0-token pure-CPU heuristics (size, liveAgents==0, recency,
     exact pointsV2, absence of sorryAx-tainted defs or forbidden IDs) and writes a
     prioritized live queue: queues/live_hot_c2_and_new.jsonl.

Usage:
  python3 live_watcher.py --oma-dir /Users/faddat/last-math/oma_live \
                          --out-dir /Users/faddat/last-math/lts_harness
"""
from __future__ import annotations

import argparse
import concurrent.futures
import json
import os
import re
import subprocess
import time
import urllib.error
import urllib.parse
import urllib.request
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

from scorer import git_ls_tree_basenames, load_catalog, load_receipted

RAW_BASE = "https://raw.githubusercontent.com/lefttosolve2/open-math-agents/main"
UA = {"User-Agent": "lts-points-per-token-harness/1.0"}
STMT_COMMIT_RE = re.compile(r"\b((?:mo|oeis|mse|arxiv|opg|wp|wpc)-[A-Za-z0-9_-]+)\b")


def http_get_json(url: str, timeout: int = 12) -> Any:
    req = urllib.request.Request(url, headers=UA)
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        return json.loads(resp.read().decode("utf-8"))


def is_solved_on_live_main(pid: str) -> bool:
    """0-token HTTP HEAD check against live GitHub main/proofs/<pid>.lean to avoid not_shorter races."""
    url = f"{RAW_BASE}/proofs/{urllib.parse.quote(pid)}.lean"
    try:
        req = urllib.request.Request(url, headers=UA, method="HEAD")
        with urllib.request.urlopen(req, timeout=6) as resp:
            return resp.status == 200
    except urllib.error.HTTPError as e:
        if e.code == 404:
            return False
        return False
    except Exception:
        return False


def fetch_raw_statement(oma_dir: Path, pid: str) -> tuple[str, int, str]:
    """Verify unsolved on live main (0-token HEAD), then download statements/<pid>.lean if missing."""
    if is_solved_on_live_main(pid):
        return pid, -1, ""
    local = oma_dir / "statements" / f"{pid}.lean"
    if local.exists() and local.stat().st_size > 20:
        txt = local.read_text(encoding="utf-8", errors="ignore")
        return pid, len(txt), txt
    url = f"{RAW_BASE}/statements/{urllib.parse.quote(pid)}.lean"
    try:
        req = urllib.request.Request(url, headers=UA)
        with urllib.request.urlopen(req, timeout=10) as resp:
            data = resp.read()
        txt = data.decode("utf-8", errors="replace")
        if len(txt) > 20 and ("theorem " in txt or "def " in txt):
            local.parent.mkdir(parents=True, exist_ok=True)
            local.write_bytes(data)
            return pid, len(txt), txt
    except Exception:
        pass
    return pid, 0, ""


def harvest_live_c2_and_recent(limit_pages: int = 4) -> dict[str, dict[str, Any]]:
    """Harvest unsolved non-pending -c2/-c3 and recent statement-commit targets."""
    found: dict[str, dict[str, Any]] = {}

    # 1. Live /api/problems?q=-c2&unsolved=1 and q=-c3&unsolved=1
    for q in ["-c2", "-c3"]:
        offset = 0
        for _ in range(limit_pages):
            url = (
                f"https://lefttosolve.com/api/problems?"
                f"q={urllib.parse.quote(q)}&unsolved=1&limit=200&offset={offset}"
            )
            try:
                d = http_get_json(url, timeout=12)
            except Exception:
                break
            items = d.get("items", [])
            if not items:
                break
            for it in items:
                pid = it.get("id", "")
                if not pid or it.get("solved") or it.get("pending"):
                    continue
                if not (pid.endswith("-c2") or pid.endswith("-c3") or "-c2" in pid or "-c3" in pid):
                    continue
                if "Erdos128" in pid or "erdos_128" in pid or "Erdos697" in pid:
                    continue
                found[pid] = {
                    "id": pid,
                    "title": it.get("title", ""),
                    "difficulty": int(it.get("difficulty") or 55),
                    "kind": it.get("kind", "open"),
                    "liveAgents": int(it.get("liveAgents") or 0),
                    "source": it.get("source", "live_api"),
                    "discovery": f"live_api_{q}",
                    "is_recent_commit": False,
                }
            offset += len(items)
            if len(items) < 200 or offset >= int(d.get("total") or 0):
                break

    # 2. Read-only GitHub commits touching statements/ (newest 300 commits!)
    for page in (1, 2, 3):
        try:
            r = subprocess.run(
                [
                    "gh", "api",
                    f"repos/lefttosolve2/open-math-agents/commits?path=statements&per_page=100&page={page}",
                    "--jq", ".[].commit.message",
                ],
                capture_output=True, text=True, timeout=15,
            )
            if r.returncode != 0 or not r.stdout.strip():
                break
            for msg in r.stdout.splitlines():
                first = msg.strip()
                if not first:
                    continue
                for m in STMT_COMMIT_RE.finditer(first):
                    pid = m.group(1)
                    if "Erdos128" in pid or "erdos_128" in pid or "Erdos697" in pid:
                        continue
                    if pid in found:
                        found[pid]["is_recent_commit"] = True
                    else:
                        found[pid] = {
                            "id": pid,
                            "title": first[:100],
                            "difficulty": 55,
                            "kind": "open",
                            "liveAgents": 0,
                            "source": "recent_statement_commit",
                            "discovery": "gh_commits_statements",
                            "is_recent_commit": True,
                        }
        except Exception:
            break

    return found


def fetch_recently_solved_live() -> set[str]:
    solved: set[str] = set()
    try:
        d = http_get_json("https://lefttosolve.com/api/solved?limit=250", timeout=12)
        for s in d.get("solved", []):
            pid = s.get("problem_id")
            if pid:
                solved.add(pid)
    except Exception:
        pass
    return solved


def cpu_precheck_score(item: dict[str, Any], stmt_text: str) -> dict[str, Any] | None:
    """0-token pure-CPU structural filter & priority score."""
    if not stmt_text:
        return None
    if "sorry" not in stmt_text and "theorem main" not in stmt_text:
        return None
    # Reject files that define constants via sorry (taints any proof with sorryAx)
    non_main = stmt_text.split("theorem main")[0] if "theorem main" in stmt_text else ""
    if re.search(r"\bsorry\b", non_main):
        return None

    sz = len(stmt_text)
    if sz > 12000:
        return None

    pid = item["id"]
    # Estimate exact liquid points (base problem points if available, else realistic source default)
    pts = int(item.get("liquid_points") or (47 if pid.startswith("mo-") else 32 if pid.startswith("oeis-") else 50))
    # Count custom defs/structures (fewer custom defs = faster, cleaner Mathlib proofs!)
    n_defs = len(re.findall(r"^(?:noncomputable\s+)?(?:def|structure|inductive|abbrev)\s+", stmt_text, re.M))
    # Bonus for concrete elementary/number-theory/combinatorics/algebra types
    has_nat_int = bool(re.search(r"\b(?:ℕ|ℤ|Nat\.Prime|Finset|Fin\s+\d|Polynomial|Matrix|SimpleGraph)\b", stmt_text))
    has_exists_or_forall = bool(re.search(r"(?:∀|∃)", stmt_text))
    # Penalize famous heavy topics that rarely close in <250 lines
    heavy_penalty = 0.55 if re.search(
        r"(?:RiemannZeta|ModularForm|EllipticCurve|Sheaf|Scheme|DerivedCategory|Cohomology|Manifold|NavierStokes)",
        stmt_text,
    ) else 1.0

    recency_bonus = 1.6 if item.get("is_recent_commit") else 1.0
    zero_agent_bonus = 1.25 if item.get("liveAgents", 0) == 0 else 0.7
    concrete_bonus = 1.25 if has_nat_int else 1.0
    compact_factor = 1.0 / (1.0 + sz / 4500.0 + 0.12 * n_defs)
    ev = round(pts * recency_bonus * zero_agent_bonus * concrete_bonus * heavy_penalty * compact_factor, 3)

    return {
        "id": pid,
        "repo_path": f"proofs/{pid}.lean",
        "target_type": "root",
        "liquid_points": pts,
        "difficulty": int(item.get("difficulty") or 55),
        "kind": item.get("kind", "open"),
        "liveAgents": int(item.get("liveAgents") or 0),
        "is_recent_commit": bool(item.get("is_recent_commit")),
        "discovery": item.get("discovery", ""),
        "statement_bytes": sz,
        "n_defs": n_defs,
        "concrete_nat_int": has_nat_int,
        "has_quantifier": has_exists_or_forall,
        "ev_score": ev,
        "title": item.get("title", "")[:120],
    }


def run_watch(oma_dir: Path, receipts_path: Path, out_dir: Path, max_fetch: int = 250) -> dict[str, Any]:
    t0 = time.monotonic()
    probs, _, twins = load_catalog(oma_dir)
    proved_git = git_ls_tree_basenames(oma_dir, "proofs")
    receipted = load_receipted(receipts_path)
    live_solved = fetch_recently_solved_live()
    solved = proved_git | receipted | live_solved

    raw_cands = harvest_live_c2_and_recent()
    open_cands: list[dict[str, Any]] = []
    for pid, it in raw_cands.items():
        base_id = re.sub(r"-c\d+$", "", pid)
        if pid in solved or twins.get(pid) in solved:
            continue
        # Attach exact catalog liquid_points from base problem if known
        bp = probs.get(pid) or probs.get(base_id)
        if bp and bp.get("points", 0) > 0:
            it["liquid_points"] = int(bp["points"])
            it["difficulty"] = int(bp.get("difficulty") or it["difficulty"])
        else:
            it["liquid_points"] = 47 if pid.startswith("mo-") else (30 if pid.startswith("oeis-") else 50)
        open_cands.append(it)

    # Prioritize brand-new -c2/-c3/-c4 MO/MSE/arXiv/OEIS roots ahead of famous static wpc-/wp-/opg- conjectures!
    open_cands.sort(
        key=lambda x: (
            x["id"].startswith(("wpc-", "wp-", "opg-")) and not any(x["id"].endswith(s) for s in ("-c2", "-c3", "-c4")),
            not any(x["id"].endswith(s) for s in ("-c2", "-c3", "-c4")),
            not x["id"].startswith(("mo-", "mse-", "arxiv-")),
            not x["is_recent_commit"],
            x["liveAgents"],
            -x["liquid_points"],
            x["id"],
        )
    )
    to_fetch = open_cands[:max_fetch]

    scored: list[dict[str, Any]] = []
    fetched_ok = 0
    already_on_live_main = 0
    with concurrent.futures.ThreadPoolExecutor(max_workers=16) as ex:
        futs = {ex.submit(fetch_raw_statement, oma_dir, it["id"]): it for it in to_fetch}
        for fut in concurrent.futures.as_completed(futs):
            it = futs[fut]
            _, sz, txt = fut.result()
            if sz == -1:
                already_on_live_main += 1
            elif sz > 0:
                fetched_ok += 1
                res = cpu_precheck_score(it, txt)
                if res:
                    scored.append(res)

    scored.sort(key=lambda r: (-r["ev_score"], -r["liquid_points"], r["statement_bytes"], r["id"]))

    qdir = out_dir / "queues"
    qdir.mkdir(parents=True, exist_ok=True)
    out_q = qdir / "live_hot_c2_and_new.jsonl"
    with open(out_q, "w", encoding="utf-8") as f:
        for r in scored:
            f.write(json.dumps(r) + "\n")

    # Also split into MO-c2/arXiv/MSE vs OEIS-c2 hot queues
    mo_hot = [r for r in scored if r["id"].startswith(("mo-", "mse-", "arxiv-"))]
    oeis_hot = [r for r in scored if r["id"].startswith("oeis-")]
    with open(qdir / "live_hot_mo_c2.jsonl", "w", encoding="utf-8") as f:
        for r in mo_hot:
            f.write(json.dumps(r) + "\n")
    with open(qdir / "live_hot_oeis_c2.jsonl", "w", encoding="utf-8") as f:
        for r in oeis_hot:
            f.write(json.dumps(r) + "\n")

    stats = {
        "timestamp": datetime.now(timezone.utc).isoformat(),
        "elapsed_sec": round(time.monotonic() - t0, 2),
        "raw_harvested": len(raw_cands),
        "open_after_dedupe": len(open_cands),
        "skipped_live_main_head": already_on_live_main,
        "statements_fetched": fetched_ok,
        "cpu_precheck_passed": len(scored),
        "hot_mo_c2_count": len(mo_hot),
        "hot_oeis_c2_count": len(oeis_hot),
        "top_10": [
            {"id": r["id"], "pts": r["liquid_points"], "ev": r["ev_score"], "sz": r["statement_bytes"], "recent": r["is_recent_commit"]}
            for r in scored[:10]
        ],
    }
    log_path = out_dir / "runs" / "watcher_log.jsonl"
    log_path.parent.mkdir(parents=True, exist_ok=True)
    with open(log_path, "a", encoding="utf-8") as f:
        f.write(json.dumps(stats) + "\n")
    return stats


def main() -> None:
    ap = argparse.ArgumentParser(description="0-Token Live Statement Watcher & CPU Pre-Filter.")
    ap.add_argument("--oma-dir", type=Path, default=Path("/Users/faddat/last-math/oma_live"))
    ap.add_argument("--receipts", type=Path, default=Path("/Users/faddat/last-math/lts_receipts/receipts.tsv"))
    ap.add_argument("--out-dir", type=Path, default=Path("/Users/faddat/last-math/lts_harness"))
    ap.add_argument("--max-fetch", type=int, default=300)
    args = ap.parse_args()
    stats = run_watch(args.oma_dir, args.receipts, args.out_dir, args.max_fetch)
    print(json.dumps(stats, indent=2))


if __name__ == "__main__":
    main()
