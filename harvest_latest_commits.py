#!/usr/bin/env python3
"""
0-Token Real-Time GitHub Statement-Commit Sniper (v2.8)
Watches the latest commits touching `statements/` on lefttosolve2/open-math-agents,
extracts every newly merged statement (typically 5-60 min old!), HTTP-HEAD verifies
that `proofs/<id>.lean` is still 404-open on live `main`, caches statements locally,
rejects `sorryAx` traps, and writes a ranked queue (`queues/live_hot_last_hour.jsonl`).
"""
import argparse
import concurrent.futures
import json
import os
import pathlib
import re
import subprocess
import urllib.error
import urllib.request

DEFAULT_ROOT = pathlib.Path(__file__).resolve().parent
DEFAULT_OMA = DEFAULT_ROOT.parent / "oma_live"
UA = {"User-Agent": "leftafewthingsout/2.8"}
EXCLUDED = {"Erdos128", "Erdos697"}


def github_headers():
    h = dict(UA)
    tok = os.environ.get("GITHUB_TOKEN", "").strip()
    if not tok:
        try:
            tok = subprocess.check_output(["gh", "auth", "token"], text=True, stderr=subprocess.DEVNULL, timeout=5).strip()
        except Exception:
            tok = ""
    if tok:
        h["Authorization"] = f"Bearer {tok}"
    return h


def load_receipts(oma_dir: pathlib.Path):
    rec = set()
    for rp in [oma_dir / "receipts.tsv", oma_dir.parent / "lts_receipts" / "receipts.tsv"]:
        if rp.exists():
            for line in rp.read_text(errors="ignore").splitlines():
                parts = line.split("\t")
                if len(parts) >= 3:
                    rec.add(parts[2].replace("proofs/", "").replace(".lean", "").strip())
    return rec


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--oma-dir", default=str(DEFAULT_OMA))
    ap.add_argument("--out-dir", default=str(DEFAULT_ROOT))
    ap.add_argument("--commits", type=int, default=15)
    args = ap.parse_args()

    oma_dir = pathlib.Path(args.oma_dir).resolve()
    out_dir = pathlib.Path(args.out_dir).resolve()
    stmts = oma_dir / "statements"
    stmts.mkdir(parents=True, exist_ok=True)
    rec = load_receipts(oma_dir)

    gh_h = github_headers()
    req = urllib.request.Request(
        f"https://api.github.com/repos/lefttosolve2/open-math-agents/commits?path=statements&per_page={args.commits}",
        headers=gh_h,
    )
    commits = json.loads(urllib.request.urlopen(req, timeout=15).read())

    new_ids = []
    seen = set()
    for c in commits[: args.commits]:
        sha = c["sha"]
        dt = c["commit"]["committer"]["date"]
        try:
            cd = json.loads(
                urllib.request.urlopen(
                    urllib.request.Request(
                        f"https://api.github.com/repos/lefttosolve2/open-math-agents/commits/{sha}",
                        headers=gh_h,
                    ),
                    timeout=15,
                ).read()
            )
            for f in cd.get("files", []):
                fn = f.get("filename", "")
                if fn.startswith("statements/") and fn.endswith(".lean"):
                    pid = fn[len("statements/") : -len(".lean")]
                    if pid not in seen and pid not in rec and pid not in EXCLUDED:
                        seen.add(pid)
                        new_ids.append((pid, dt))
        except Exception as e:
            print("ERR commit", sha[:8], e)

    newest_dt = commits[0]["commit"]["committer"]["date"] if commits else "?"
    print(f"Extracted {len(new_ids)} unique statement IDs from latest {args.commits} commits (newest={newest_dt})")

    def verify_and_fetch(item):
        pid, dt = item
        url = f"https://raw.githubusercontent.com/lefttosolve2/open-math-agents/main/proofs/{pid}.lean"
        try:
            r = urllib.request.urlopen(urllib.request.Request(url, method="HEAD", headers=UA), timeout=8)
            if r.status != 404:
                return None
        except urllib.error.HTTPError as e:
            if e.code != 404:
                return None
        except Exception:
            return None
        sp = stmts / f"{pid}.lean"
        try:
            surl = f"https://raw.githubusercontent.com/lefttosolve2/open-math-agents/main/statements/{pid}.lean"
            txt = urllib.request.urlopen(urllib.request.Request(surl, headers=UA), timeout=8).read().decode("utf-8", "ignore")
            sp.write_text(txt)
        except Exception:
            return None
        idx = txt.find("theorem main")
        if idx == -1 or re.search(r"\bsorry\b|\badmit\b|\baxiom\b", txt[:idx]):
            return None
        nlines = sum(1 for x in txt.splitlines() if x.strip() and not x.strip().startswith("--"))
        return {"id": pid, "commit_date": dt, "code_lines": nlines, "liquid_points": 46}

    open_new = []
    with concurrent.futures.ThreadPoolExecutor(max_workers=24) as ex:
        for r in ex.map(verify_and_fetch, new_ids):
            if r:
                open_new.append(r)

    open_new.sort(key=lambda r: (r["commit_date"], -r["code_lines"]), reverse=True)
    out = out_dir / "queues" / "live_hot_last_hour.jsonl"
    out.parent.mkdir(parents=True, exist_ok=True)
    with out.open("w") as f:
        for r in open_new:
            f.write(json.dumps(r) + "\n")
    print(f"HTTP-HEAD 404-VERIFIED FRESH STATEMENTS: {len(open_new)}/{len(new_ids)} -> {out}")
    for r in open_new[:20]:
        print(" ", r)


if __name__ == "__main__":
    main()
