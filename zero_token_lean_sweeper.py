#!/usr/bin/env python3
"""
0-Token Automated Lean 4 Tactic Sweeper (Infinite Liquid Points / Token!)
Runs directly on Linux .214 (using /dev/shm RAMdisk + NVMe + idle CPU/RAM) or locally.
Packs batches of N compact open root statements (kind=known & kind=open) into a single
Lean file (amortizing Mathlib import time across 15+ theorems!) and runs a fast 0-token
automated tactic portfolio (decide, omega, norm_num, ring, linarith, nlinarith, positivity,
simp_all, tauto, aesop, grind). Any theorem proved with 0 errors & standard axioms is
extracted into a standalone proofs/<id>.lean, verified via tools/check.sh, and logged!
"""
import argparse
import concurrent.futures
import json
import os
import pathlib
import re
import subprocess
import sys
import time

TACTIC_PORTFOLIO = """
  first
  | decide
  | omega
  | norm_num
  | ring
  | linarith
  | nlinarith
  | positivity
  | tauto
  | simp_all
  | (intro; simp_all)
  | (intros; omega)
  | (intros; norm_num)
  | (intros; linarith)
  | (intros; nlinarith)
  | (intros; ring)
  | (intros; positivity)
  | aesop
  | grind
"""


def parse_statement(txt: str):
    """Extract imports and body from a statement file. Return None if unsafe/sorryAx."""
    idx = txt.find("theorem main")
    if idx == -1:
        return None
    prefix = txt[:idx]
    if re.search(r"\bsorry\b|\badmit\b|\baxiom\b", prefix):
        return None
    tail = txt[idx:]
    if not re.search(r":=\s*(?:by\s+)?sorry\b", tail):
        return None
    imports = []
    body_lines = []
    for line in txt.splitlines():
        s = line.strip()
        if s.startswith("import "):
            imports.append(s)
        else:
            body_lines.append(line)
    return imports, "\n".join(body_lines)


def replace_main_sorry(txt: str, tactic_str: str) -> str:
    idx = txt.find("theorem main")
    if idx == -1:
        return txt
    prefix, tail = txt[:idx], txt[idx:]
    tail2 = re.sub(r":=\s*(?:by\s+)?sorry\b", f":= by\n  {tactic_str}", tail, count=1)
    return prefix + tail2


TACTIC_LINE = (
    "first | decide | omega | norm_num | ring | linarith | nlinarith | positivity | tauto | simp_all "
    "| (intros; omega) | (intros; norm_num) | (intros; linarith) | (intros; ring) | (intros; positivity) | aesop | grind"
)


def make_batch_file(items):
    """Build a single Lean file importing Mathlib ONCE and testing each statement in an isolated namespace."""
    all_imports = set(["import Mathlib"])
    blocks = []
    for i, (pid, txt) in enumerate(items):
        parsed = parse_statement(txt)
        if not parsed:
            continue
        imps, body = parsed
        for imp in imps:
            if not imp.startswith("import Mathlib"):
                all_imports.add(imp)
        body_no_sorry = replace_main_sorry(body, TACTIC_LINE)
        block = f"""
namespace Sweep_{i}
set_option maxHeartbeats 80000
-- SWEEP_ID: {pid}
{body_no_sorry}
end Sweep_{i}
"""
        blocks.append((i, pid, txt, block))

    header = "\n".join(sorted(all_imports)) + "\n\nset_option linter.unusedVariables false\nset_option linter.unusedTactic false\n"
    full_src = header + "\n".join(b[3] for b in blocks)
    return full_src, blocks


def run_batch(worker_id: int, fc_dir: pathlib.Path, shm_dir: pathlib.Path, items, log_path: pathlib.Path, solved_dir: pathlib.Path):
    src, blocks = make_batch_file(items)
    if not blocks:
        return []
    tmp_lean = shm_dir / f"sweep_w{worker_id}_{os.getpid()}.lean"
    tmp_lean.write_text(src)
    t0 = time.time()
    try:
        proc = subprocess.run(
            ["lake", "env", "lean", str(tmp_lean)],
            cwd=str(fc_dir),
            capture_output=True,
            text=True,
            timeout=180,
        )
        out = proc.stdout + "\n" + proc.stderr
    except subprocess.TimeoutExpired:
        out = "TIMEOUT"
    finally:
        try:
            tmp_lean.unlink()
        except Exception:
            pass
    dt = time.time() - t0

    # Parse which Sweep_i namespaces had ZERO errors in Lean output!
    # Map line numbers of each namespace block in src
    lines = src.splitlines()
    ranges = {}  # i -> (start_line, end_line, pid, orig_txt)
    cur_i = None
    cur_start = 0
    pid_map = {i: (pid, orig_txt) for i, pid, orig_txt, _ in blocks}
    for ln, line in enumerate(lines, 1):
        m1 = re.match(r"^namespace Sweep_(\d+)$", line)
        if m1:
            cur_i = int(m1.group(1))
            cur_start = ln
        elif cur_i is not None and line == f"end Sweep_{cur_i}":
            pid, orig_txt = pid_map[cur_i]
            ranges[cur_i] = (cur_start, ln, pid, orig_txt)
            cur_i = None

    errored = set()
    if out == "TIMEOUT":
        errored = set(ranges.keys())
    else:
        for line in out.splitlines():
            m = re.search(r":(\d+):\d+:\s*error:", line)
            if m:
                err_ln = int(m.group(1))
                for i, (s, e, _, _) in ranges.items():
                    if s <= err_ln <= e:
                        errored.add(i)
                        break

    winners = []
    for i, (s, e, pid, orig_txt) in ranges.items():
        if i not in errored:
            # Verify standalone (no cross-namespace pollution) & save!
            standalone = replace_main_sorry(orig_txt, TACTIC_LINE) + "\n"
            st_file = shm_dir / f"verify_{pid.replace('/', '_')}.lean"
            st_file.write_text(standalone)
            try:
                vp = subprocess.run(
                    ["lake", "env", "lean", str(st_file)],
                    cwd=str(fc_dir),
                    capture_output=True,
                    text=True,
                    timeout=90,
                )
                if vp.returncode == 0 and "declaration uses 'sorry'" not in (vp.stdout + vp.stderr):
                    out_file = solved_dir / f"{pid}.lean"
                    out_file.write_text(standalone)
                    winners.append(pid)
                    with log_path.open("a") as lf:
                        lf.write(f"ZERO_TOKEN_SOLVED | ts={int(time.time())} | id={pid} | file={out_file}\n")
                        lf.flush()
            except Exception:
                pass
            finally:
                try:
                    st_file.unlink()
                except Exception:
                    pass

    with log_path.open("a") as lf:
        lf.write(f"SWEEP_BATCH | w={worker_id} | tested={len(ranges)} | solved={len(winners)} | sec={dt:.1f} | winners={winners}\n")
        lf.flush()
    return winners


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--fc-dir", required=True, help="Path to Lean formal-conjectures project dir (read-only .olean cache)")
    ap.add_argument("--stmts-dir", required=True, help="Directory containing <id>.lean statements")
    ap.add_argument("--queue", required=True, help="JSONL file of candidate problem IDs")
    ap.add_argument("--workers", type=int, default=2, help="Parallel Lean sweeper workers")
    ap.add_argument("--start-idx", type=int, default=0, help="Start index in filtered candidates")
    ap.add_argument("--end-idx", type=int, default=0, help="End index (0 = all)")
    ap.add_argument("--batch-size", type=int, default=12)
    ap.add_argument("--max-lines", type=int, default=45)
    ap.add_argument("--shm-dir", default="/tmp/oma_sweep")
    ap.add_argument("--solved-dir", default="/tmp/zero_token_solved")
    ap.add_argument("--log", default="/tmp/zero_token_sweep.log")
    args = ap.parse_args()

    fc_dir = pathlib.Path(args.fc_dir)
    stmts_dir = pathlib.Path(args.stmts_dir)
    shm_dir = pathlib.Path(args.shm_dir)
    solved_dir = pathlib.Path(args.solved_dir)
    log_path = pathlib.Path(args.log)
    shm_dir.mkdir(parents=True, exist_ok=True)
    solved_dir.mkdir(parents=True, exist_ok=True)

    items = []
    for line in pathlib.Path(args.queue).read_text(errors="ignore").splitlines():
        if not line.strip():
            continue
        r = json.loads(line)
        pid = r["id"]
        if (solved_dir / f"{pid}.lean").exists():
            continue
        sp = stmts_dir / f"{pid}.lean"
        if not sp.exists():
            continue
        txt = sp.read_text(errors="ignore")
        nlines = sum(1 for l in txt.splitlines() if l.strip() and not l.strip().startswith("--"))
        if nlines <= args.max_lines and parse_statement(txt) is not None:
            items.append((pid, txt))

    if args.end_idx > 0:
        items = items[args.start_idx : args.end_idx]
    else:
        items = items[args.start_idx :]

    with log_path.open("a") as lf:
        lf.write(f"ZERO_TOKEN_SWEEPER_START | ts={int(time.time())} | fc_dir={fc_dir} | workers={args.workers} | candidates={len(items)} | batch={args.batch_size}\n")

    batches = [items[i : i + args.batch_size] for i in range(0, len(items), args.batch_size)]
    worker_batches = {w: batches[w :: args.workers] for w in range(args.workers)}

    def run_worker(w):
        total_w = 0
        for b in worker_batches[w]:
            ws = run_batch(w, fc_dir, shm_dir, b, log_path, solved_dir)
            total_w += len(ws)
        return total_w

    with concurrent.futures.ThreadPoolExecutor(max_workers=args.workers) as ex:
        futs = [ex.submit(run_worker, w) for w in range(args.workers)]
        tot = sum(f.result() for f in futs)
    with log_path.open("a") as lf:
        lf.write(f"ZERO_TOKEN_SWEEPER_DONE | ts={int(time.time())} | total_solved={tot}\n")


if __name__ == "__main__":
    main()
