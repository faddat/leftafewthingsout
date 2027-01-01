#!/usr/bin/env python3
"""
Coordinator Public-Proof Verification & Sole-Signer Relay Daemon
=================================================================
Runs STRICTLY on the sole-signer coordinator MacBook (never on public nodes).
1. Syncs the latest 0-token HTTP-HEAD 404-verified open roots to the hub's
   `/public/queue/sync` endpoint so external BYO-LLM public nodes get our
   26x-ROI curated feed.
2. Polls `/public/submissions?status=queued_for_verify&include_code=1` over our
   encrypted Iroh tunnel (`127.0.0.1:7420`).
3. Runs `remote_check_and_submit.py` to verify each candidate proof in Lean 4.33.1
   on `.214` and sign+submit accepted proofs ONLY from this MacBook.
4. Settles each submission via `POST /public/settle`, appending the final
   SHA-256 hash-chained Proof-of-Useful-Math credit block (gross pts, protocol
   fee pts, net contributor credit, and upstream Left to Solve receipt `seq`).
"""
import argparse
import json
import os
import pathlib
import re
import subprocess
import tempfile
import time
import urllib.request

SECRET_FILE = pathlib.Path.home() / ".config/leftafewthingsout/coordinator_secret.txt"
REMOTE_CHECK = pathlib.Path("/Users/faddat/last-math/oma_live/remote_check_and_submit.py")
SEQ_RE = re.compile(r'"seq"\s*:\s*(\d+)')


def load_secret() -> str:
    return os.environ.get("IROH_COORDINATOR_SECRET", "").strip() or SECRET_FILE.read_text().strip()


def hub_call(endpoint: str, path: str, secret: str, method: str = "GET", payload=None):
    hdrs = {"Content-Type": "application/json", "X-Coordinator-Secret": secret}
    data = json.dumps(payload).encode("utf-8") if payload is not None else None
    req = urllib.request.Request(f"{endpoint.rstrip('/')}{path}", data=data, headers=hdrs, method=method)
    with urllib.request.urlopen(req, timeout=30) as resp:
        return json.loads(resp.read().decode("utf-8"))


def sync_queue(endpoint: str, secret: str, queue_file: pathlib.Path):
    if not queue_file.exists():
        return 0
    items = []
    for line in queue_file.read_text(errors="ignore").splitlines():
        line = line.strip()
        if not line:
            continue
        try:
            items.append(json.loads(line))
        except Exception:
            continue
    resp = hub_call(endpoint, "/public/queue/sync", secret, "POST", {"problems": items})
    return int(resp.get("synced", 0))


def verify_and_settle_once(endpoint: str, secret: str):
    resp = hub_call(endpoint, "/public/submissions?status=queued_for_verify&include_code=1", secret)
    subs = resp.get("submissions", [])
    if not subs:
        return 0
    processed = 0
    for sub in subs:
        sub_id = sub["submission_id"]
        pid = sub["problem_id"]
        repo_path = sub.get("repo_path", f"proofs/{pid}.lean")
        code = sub.get("lean_code", "")
        with tempfile.NamedTemporaryFile("w", suffix=".lean", prefix=f"pub_{pid}_", delete=False) as tf:
            tf.write(code)
            tmp_path = tf.name
        try:
            proc = subprocess.run(
                ["python3", str(REMOTE_CHECK), repo_path, tmp_path],
                capture_output=True,
                text=True,
                timeout=620,
            )
            combined = (proc.stdout or "") + "\n" + (proc.stderr or "")
            if proc.returncode == 0:
                m = SEQ_RE.search(combined)
                seq = int(m.group(1)) if m else None
                hub_call(
                    endpoint,
                    "/public/settle",
                    secret,
                    "POST",
                    {
                        "submission_id": sub_id,
                        "status": "verified_submitted",
                        "liquid_points": sub.get("estimated_liquid_points", 46),
                        "lts_receipt_seq": seq,
                        "feedback": "Verified in Lean 4.33.1 and relayed to lefttosolve.com/api/submit.",
                    },
                )
                print(f"[SETTLED OK] {sub_id} ({pid}) handle={sub['handle']} seq={seq}", flush=True)
            else:
                hub_call(
                    endpoint,
                    "/public/settle",
                    secret,
                    "POST",
                    {
                        "submission_id": sub_id,
                        "status": "rejected",
                        "feedback": combined[-1800:],
                    },
                )
                print(f"[REJECTED]   {sub_id} ({pid}) handle={sub['handle']}", flush=True)
            processed += 1
        finally:
            try:
                os.unlink(tmp_path)
            except Exception:
                pass
    return processed


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--endpoint", default="http://127.0.0.1:7420")
    ap.add_argument("--queue", default="/Users/faddat/last-math/lts_harness/queues/live_hot_cycle8.jsonl")
    ap.add_argument("--once", action="store_true")
    ap.add_argument("--interval", type=int, default=20)
    args = ap.parse_args()
    sec = load_secret()
    synced = sync_queue(args.endpoint, sec, pathlib.Path(args.queue))
    print(f"[PUBLIC_RELAY] Synced {synced} fresh open roots to {args.endpoint}/public/queue/sync", flush=True)
    while True:
        try:
            verify_and_settle_once(args.endpoint, sec)
        except Exception as e:
            print(f"[PUBLIC_RELAY WARN] {e}", flush=True)
        if args.once:
            break
        time.sleep(args.interval)


if __name__ == "__main__":
    main()
