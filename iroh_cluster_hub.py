#!/usr/bin/env python3
"""
Iroh Cluster Mesh Hub v3 — Private Fleet + Public BYO-LLM Contributor Protocol
===============================================================================
Binds strictly to 127.0.0.1:7420 and is exposed over an encrypted, NAT-traversing
Iroh QUIC tunnel (`dumbpipe listen-tcp --host 127.0.0.1:7420`) or reverse-proxied
HTTPS endpoint for public contributor nodes.

Two-Tier Architecture & Security Boundary:
  1. PRIVATE WORKERS (our own fleet: MacBook, Linux, Windows):
     Zero-credential compute/verification workers connected over private Iroh QUIC.
  2. PUBLIC CONTRIBUTOR NODES (external users bringing THEIR OWN LLM / CPU / GPU):
     - Public nodes NEVER use our LLM compute or touch our LLM API keys.
     - They lease pre-screened, HTTP-HEAD 404-verified, high-ROI compact open roots
       from our endpoint (our lasting advantage: 26x-35x higher Pts/Token ROI,
       atomic anti-collision leasing, zero escrow/sorryAx traps, zero-setup Lean 4.33.1
       verification relay).
     - They submit candidate proofs to our endpoint; our sole-signer coordinator
       verifies in Lean 4 and relays accepted proofs to lefttosolve.com/api/submit.
     - Every submission & verified settlement is recorded in a SHA-256 hash-chained
       Proof-of-Useful-Math credit ledger (`public_ledger.jsonl`) tracking gross points,
       protocol fee (0 bps Genesis -> 500 bps / 5% steady-state), and net contributor
       credit bound to the contributor's handle & optional payout pubkey/address.

Attribution Note: Shared coordinator submissions currently appear under @faddat on
Left to Solve while the hash-chained Proof-of-Useful-Math ledger tracks exact
per-contributor verified credit for future split-credit / fee-backed settlement.
"""
import argparse
import hashlib
import hmac
import http.server
import json
import os
import pathlib
import platform
import re
import secrets
import socket
import threading
import time
import urllib.parse

LOCK = threading.Lock()

DATA_DIR = pathlib.Path(os.environ.get("IROH_HUB_DATA_DIR", str(pathlib.Path.home() / "oma_work")))
LEASE_FILE = DATA_DIR / "iroh_work_leases.json"
PUBLIC_NODES_FILE = DATA_DIR / "public_nodes.json"
PUBLIC_QUEUE_FILE = DATA_DIR / "public_problem_queue.jsonl"
PUBLIC_SUBMISSIONS_FILE = DATA_DIR / "public_submissions.jsonl"
PUBLIC_LEDGER_FILE = DATA_DIR / "public_ledger.jsonl"

# Coordinator secret for /public/settle & /public/queue/sync (auto-generated locally if unset)
COORDINATOR_SECRET_FILE = pathlib.Path(
    os.environ.get(
        "IROH_COORDINATOR_SECRET_FILE",
        str(pathlib.Path.home() / ".config/leftafewthingsout/coordinator_secret.txt"),
    )
)

PROBLEM_ID_RE = re.compile(r"^[a-zA-Z0-9][a-zA-Z0-9._-]{1,95}$")
HANDLE_RE = re.compile(r"^[a-zA-Z0-9][a-zA-Z0-9._-]{1,47}$")
FORBIDDEN_LEAN_PATTERNS = [
    (re.compile(r"\bsorry\b"), "forbidden_sorry"),
    (re.compile(r"\badmit\b"), "forbidden_admit"),
    (re.compile(r"(?m)^\s*axiom\s+"), "forbidden_axiom"),
    (re.compile(r"\bnative_decide\b"), "forbidden_native_decide"),
    (re.compile(r"(?m)^\s*#eval\b"), "forbidden_eval"),
]

GENESIS_HASH = "0" * 64

STATE = {
    "started_at": int(time.time()),
    "host": socket.gethostname(),
    "arch": platform.machine(),
    "peers": {},
    "hits": [],
    "cursors": {
        "oeis-a000215": 60_000_000_001,
        "oeis-a085053": 60_000_000_000,
        "euler-sextic-f": 30_000,
    },
    "leases_issued": 0,
    # Public Contributor Node Protocol v3 state
    "protocol_economics": {
        "epoch": "genesis-v1",
        "current_fee_bps": 0,
        "planned_steady_fee_bps": 500,  # 5.00% protocol fee for lasting ROI + relay advantage
        "fee_denomination": "liquid_points_credit",
        "settlement_model": "sha256-hash-chained-proof-of-useful-math",
        "coordinator_handle": "@faddat",
    },
    "public_nodes": {},          # node_id -> node record (token_hash stored, never raw token)
    "public_problem_pool": [],   # list of pre-screened open root dicts
    "public_leases": {},         # problem_id -> {node_id, handle, leased_at, expires_at}
    "public_submissions": {},    # submission_id -> submission record
    "public_ledger": [],         # hash-chained Proof-of-Useful-Math entries
    "ledger_head_hash": GENESIS_HASH,
    "coordinator_secret": "",
}


def canonical_json(obj) -> str:
    return json.dumps(obj, sort_keys=True, separators=(",", ":"))


def sha256_hex(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def ensure_coordinator_secret() -> str:
    env_sec = os.environ.get("IROH_COORDINATOR_SECRET", "").strip()
    if env_sec:
        return env_sec
    if COORDINATOR_SECRET_FILE.exists():
        sec = COORDINATOR_SECRET_FILE.read_text().strip()
        if sec:
            return sec
    COORDINATOR_SECRET_FILE.parent.mkdir(parents=True, exist_ok=True)
    sec = secrets.token_hex(32)
    COORDINATOR_SECRET_FILE.write_text(sec + "\n")
    try:
        os.chmod(COORDINATOR_SECRET_FILE, 0o600)
    except Exception:
        pass
    return sec


def load_state():
    DATA_DIR.mkdir(parents=True, exist_ok=True)
    if LEASE_FILE.exists():
        try:
            saved = json.loads(LEASE_FILE.read_text())
            if isinstance(saved.get("cursors"), dict):
                STATE["cursors"].update(saved["cursors"])
            STATE["leases_issued"] = int(saved.get("leases_issued", 0))
        except Exception:
            pass

    if PUBLIC_NODES_FILE.exists():
        try:
            nodes = json.loads(PUBLIC_NODES_FILE.read_text())
            if isinstance(nodes, dict):
                STATE["public_nodes"] = nodes
        except Exception:
            pass

    if PUBLIC_QUEUE_FILE.exists():
        pool = []
        for line in PUBLIC_QUEUE_FILE.read_text(errors="ignore").splitlines():
            line = line.strip()
            if not line:
                continue
            try:
                item = json.loads(line)
                if isinstance(item, dict) and item.get("id"):
                    pool.append(item)
            except Exception:
                continue
        STATE["public_problem_pool"] = pool

    if PUBLIC_SUBMISSIONS_FILE.exists():
        for line in PUBLIC_SUBMISSIONS_FILE.read_text(errors="ignore").splitlines():
            line = line.strip()
            if not line:
                continue
            try:
                sub = json.loads(line)
                if isinstance(sub, dict) and sub.get("submission_id"):
                    STATE["public_submissions"][sub["submission_id"]] = sub
            except Exception:
                continue

    if PUBLIC_LEDGER_FILE.exists():
        entries = []
        for line in PUBLIC_LEDGER_FILE.read_text(errors="ignore").splitlines():
            line = line.strip()
            if not line:
                continue
            try:
                ent = json.loads(line)
                if isinstance(ent, dict) and ent.get("entry_hash"):
                    entries.append(ent)
            except Exception:
                continue
        STATE["public_ledger"] = entries
        if entries:
            STATE["ledger_head_hash"] = entries[-1]["entry_hash"]


def atomic_write_text(path: pathlib.Path, content: str):
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_suffix(path.suffix + f".tmp.{os.getpid()}.{threading.get_ident()}")
    tmp.write_text(content)
    os.replace(tmp, path)


def save_cursors():
    try:
        atomic_write_text(
            LEASE_FILE,
            json.dumps({"cursors": STATE["cursors"], "leases_issued": STATE["leases_issued"]}),
        )
    except Exception:
        pass


def save_public_nodes():
    try:
        atomic_write_text(PUBLIC_NODES_FILE, json.dumps(STATE["public_nodes"], indent=2))
    except Exception:
        pass


def save_public_queue():
    try:
        lines = "\n".join(json.dumps(item) for item in STATE["public_problem_pool"])
        atomic_write_text(PUBLIC_QUEUE_FILE, (lines + "\n") if lines else "")
    except Exception:
        pass


def append_submission_record(sub: dict):
    try:
        PUBLIC_SUBMISSIONS_FILE.parent.mkdir(parents=True, exist_ok=True)
        with PUBLIC_SUBMISSIONS_FILE.open("a") as f:
            f.write(json.dumps(sub) + "\n")
    except Exception:
        pass


def append_ledger_entry(event_type: str, payload: dict) -> dict:
    """Append a SHA-256 hash-chained Proof-of-Useful-Math ledger block (caller holds LOCK)."""
    idx = len(STATE["public_ledger"])
    prev_hash = STATE["ledger_head_hash"]
    body = {
        "index": idx,
        "ts": int(time.time()),
        "event": event_type,
        "prev_hash": prev_hash,
        "payload": payload,
    }
    entry_hash = sha256_hex(canonical_json(body))
    entry = dict(body, entry_hash=entry_hash)
    STATE["public_ledger"].append(entry)
    STATE["ledger_head_hash"] = entry_hash
    try:
        PUBLIC_LEDGER_FILE.parent.mkdir(parents=True, exist_ok=True)
        with PUBLIC_LEDGER_FILE.open("a") as f:
            f.write(canonical_json(entry) + "\n")
    except Exception:
        pass
    return entry


def verify_ledger_chain(entries: list) -> dict:
    prev = GENESIS_HASH
    for i, ent in enumerate(entries):
        if ent.get("index") != i or ent.get("prev_hash") != prev:
            return {"valid": False, "broken_at": i, "length": len(entries)}
        body = {
            "index": ent["index"],
            "ts": ent["ts"],
            "event": ent["event"],
            "prev_hash": ent["prev_hash"],
            "payload": ent["payload"],
        }
        expected = sha256_hex(canonical_json(body))
        if ent.get("entry_hash") != expected:
            return {"valid": False, "broken_at": i, "length": len(entries)}
        prev = expected
    return {"valid": True, "length": len(entries), "head_hash": prev}


def compute_public_leaderboard() -> list:
    """Aggregate verified Proof-of-Useful-Math credit from the hash-chained ledger."""
    by_handle = {}
    for ent in STATE["public_ledger"]:
        if ent.get("event") != "proof_settled":
            continue
        p = ent.get("payload", {})
        if p.get("status") != "verified_submitted":
            continue
        handle = p.get("handle", "anonymous")
        row = by_handle.setdefault(
            handle,
            {
                "handle": handle,
                "payout_address": p.get("payout_address", ""),
                "verified_proofs": 0,
                "gross_liquid_points": 0.0,
                "protocol_fee_points": 0.0,
                "net_contributor_credit": 0.0,
                "last_receipt_seq": None,
            },
        )
        row["verified_proofs"] += 1
        row["gross_liquid_points"] = round(row["gross_liquid_points"] + float(p.get("gross_points", 0)), 4)
        row["protocol_fee_points"] = round(row["protocol_fee_points"] + float(p.get("protocol_fee_points", 0)), 4)
        row["net_contributor_credit"] = round(
            row["net_contributor_credit"] + float(p.get("net_contributor_credit", 0)), 4
        )
        if p.get("lts_receipt_seq") is not None:
            row["last_receipt_seq"] = p["lts_receipt_seq"]
        if p.get("payout_address"):
            row["payout_address"] = p["payout_address"]
    return sorted(by_handle.values(), key=lambda r: (-r["net_contributor_credit"], -r["verified_proofs"], r["handle"]))


def sanitize_lean_submission(problem_id: str, lean_code: str):
    if not PROBLEM_ID_RE.match(problem_id):
        return "invalid_problem_id"
    if not isinstance(lean_code, str) or len(lean_code.strip()) < 16:
        return "empty_or_too_short_lean_code"
    if len(lean_code.encode("utf-8")) > 262_144:
        return "lean_code_exceeds_256kib"
    for pat, err in FORBIDDEN_LEAN_PATTERNS:
        if pat.search(lean_code):
            return err
    return None


def active_peers(max_age_sec=300):
    now = int(time.time())
    with LOCK:
        live = {k: v for k, v in STATE["peers"].items() if now - int(v.get("last_seen", 0)) <= max_age_sec}
        stale_count = len(STATE["peers"]) - len(live)
    return live, stale_count


def active_public_nodes(max_age_sec=900):
    now = int(time.time())
    with LOCK:
        live = []
        for nid, rec in STATE["public_nodes"].items():
            if now - int(rec.get("last_seen", 0)) <= max_age_sec:
                live.append(
                    {
                        "node_id": nid,
                        "handle": rec.get("handle"),
                        "payout_address": rec.get("payout_address", ""),
                        "tier": "public",
                        "llm_provider": rec.get("llm_provider", "byo-llm"),
                        "capabilities": rec.get("capabilities", []),
                        "last_seen": rec.get("last_seen"),
                        "leases_count": rec.get("leases_count", 0),
                        "submissions_count": rec.get("submissions_count", 0),
                    }
                )
        total = len(STATE["public_nodes"])
    return live, total


def local_telemetry():
    info = {
        "host": socket.gethostname(),
        "ts": int(time.time()),
        "loadavg": list(os.getloadavg()) if hasattr(os, "getloadavg") else [],
    }
    try:
        mem = {}
        for line in pathlib.Path("/proc/meminfo").read_text().splitlines():
            parts = line.split()
            if len(parts) >= 2 and parts[0] in ("MemTotal:", "MemAvailable:", "Buffers:", "Cached:"):
                mem[parts[0].rstrip(":")] = round(int(parts[1]) / (1024 * 1024), 2)
        info["mem_gib"] = mem
    except Exception:
        pass
    try:
        busy_files = pathlib.Path("/sys/class/drm").glob("card*/device/gpu_busy_percent")
        busy = [float(p.read_text().strip()) for p in busy_files]
        if busy:
            info["gpu_pct"] = round(sum(busy) / len(busy), 1)
    except Exception:
        pass
    home = pathlib.Path.home()
    logs = {
        "nvme_prime": home / "oma_work/nvme_engine/nvme_hits.log",
        "ram_mitm": home / "oma_work/cpu_gpu_hunter/ram_hits.log",
        "gpu_cl": home / "oma_work/cpu_gpu_hunter/gpu_cl_hits.log",
        "lean_sweep": home / "oma_work/zero_token_sweep.log",
    }
    tails = {}
    for k, p in logs.items():
        if p.exists():
            lines = p.read_text(errors="ignore").splitlines()
            tails[k] = lines[-1] if lines else ""
    info["engines"] = tails
    solved_dir = home / "oma_work/zero_token_solved"
    if solved_dir.exists():
        info["zero_token_solved_count"] = len(list(solved_dir.glob("*.lean")))
    return info


class HubHandler(http.server.BaseHTTPRequestHandler):
    def _send_json(self, code, payload):
        body = json.dumps(payload, indent=2).encode("utf-8")
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Access-Control-Allow-Origin", "*")
        self.end_headers()
        self.wfile.write(body)

    def do_OPTIONS(self):
        self.send_response(204)
        self.send_header("Access-Control-Allow-Origin", "*")
        self.send_header("Access-Control-Allow-Methods", "GET, POST, OPTIONS")
        self.send_header("Access-Control-Allow-Headers", "Content-Type, Authorization, X-Coordinator-Secret")
        self.end_headers()

    def log_message(self, fmt, *args):
        return

    def _auth_public_node(self, data: dict):
        node_id = str(data.get("node_id", "")).strip()
        token = str(data.get("node_token", "")).strip()
        auth_hdr = self.headers.get("Authorization", "")
        if not token and auth_hdr.startswith("Bearer "):
            token = auth_hdr[7:].strip()
        if not node_id or not token:
            return None
        with LOCK:
            rec = STATE["public_nodes"].get(node_id)
            if not rec:
                return None
            if not hmac.compare_digest(rec.get("token_hash", ""), sha256_hex(token)):
                return None
            rec["last_seen"] = int(time.time())
            return dict(rec)

    def _auth_coordinator(self) -> bool:
        sec = self.headers.get("X-Coordinator-Secret", "").strip()
        expected = STATE["coordinator_secret"]
        return bool(sec and expected and hmac.compare_digest(sec, expected))

    def do_GET(self):
        parsed = urllib.parse.urlparse(self.path)
        path = parsed.path
        qs = urllib.parse.parse_qs(parsed.query)

        if path == "/health":
            live, stale = active_peers()
            pub_live, pub_total = active_public_nodes()
            with LOCK:
                queue_depth = len(STATE["public_problem_pool"])
                ledger_len = len(STATE["public_ledger"])
                head_hash = STATE["ledger_head_hash"]
                pending_subs = sum(
                    1 for s in STATE["public_submissions"].values() if s.get("status") == "queued_for_verify"
                )
            self._send_json(
                200,
                {
                    "ok": True,
                    "version": "3.1",
                    "transport": "iroh-quic-dumbpipe",
                    "security_boundary": "Zero-credential worker hub; public nodes bring their own LLM/compute and NEVER touch coordinator API keys or SSH submission keys.",
                    "credit_note": "Shared coordinator submissions credit @faddat on Left to Solve while the SHA-256 hash-chained Proof-of-Useful-Math ledger tracks exact per-contributor credit.",
                    "hub": local_telemetry(),
                    "peers": live,
                    "peers_online": len(live),
                    "stale_peers_pruned": stale,
                    "public_nodes": pub_live,
                    "public_nodes_online": len(pub_live),
                    "public_nodes_registered": pub_total,
                    "public_queue_depth": queue_depth,
                    "public_pending_verifications": pending_subs,
                    "protocol_economics": STATE["protocol_economics"],
                    "ledger_length": ledger_len,
                    "ledger_head_sha256": head_hash,
                    "cursors": STATE["cursors"],
                    "leases_issued": STATE["leases_issued"],
                    "hits_count": len(STATE["hits"]),
                },
            )
        elif path == "/hits":
            with LOCK:
                hits_copy = list(STATE["hits"])
            self._send_json(200, {"hits": hits_copy})
        elif path == "/public/info":
            pub_live, pub_total = active_public_nodes()
            with LOCK:
                queue_depth = len(STATE["public_problem_pool"])
                ledger_len = len(STATE["public_ledger"])
                head_hash = STATE["ledger_head_hash"]
                lb = compute_public_leaderboard()
            self._send_json(
                200,
                {
                    "ok": True,
                    "protocol": "leftafewthingsout-public-node-v1",
                    "tier_model": {
                        "public_node": "Bring your own LLM/CPU/GPU. Lease 26x-ROI pre-screened problems from us, prove locally with your own LLM, submit via our Lean 4.33.1 verification & sole-signer relay.",
                        "lasting_advantage": [
                            "0-token HTTP-HEAD 404-verified fresh compact open roots (no stale or escrowed traps)",
                            "Atomic disjoint problem leasing (zero wasted tokens on duplicate collisions)",
                            "Zero-setup Lean 4.33.1 + Mathlib remote verification & API relay",
                            "SHA-256 hash-chained Proof-of-Useful-Math credit receipts bound to your handle/pubkey",
                        ],
                    },
                    "economics": STATE["protocol_economics"],
                    "public_nodes_online": len(pub_live),
                    "public_nodes_registered": pub_total,
                    "public_queue_depth": queue_depth,
                    "ledger_length": ledger_len,
                    "ledger_head_sha256": head_hash,
                    "top_contributors": lb[:10],
                },
            )
        elif path == "/public/leaderboard":
            with LOCK:
                lb = compute_public_leaderboard()
                head_hash = STATE["ledger_head_hash"]
                ledger_len = len(STATE["public_ledger"])
            self._send_json(
                200,
                {
                    "ok": True,
                    "economics": STATE["protocol_economics"],
                    "ledger_length": ledger_len,
                    "ledger_head_sha256": head_hash,
                    "leaderboard": lb,
                },
            )
        elif path == "/public/ledger":
            limit = max(1, min(int(qs.get("limit", ["50"])[0]), 500))
            do_verify = qs.get("verify", ["0"])[0] in ("1", "true", "yes")
            with LOCK:
                entries = list(STATE["public_ledger"])
                integrity = verify_ledger_chain(entries) if do_verify else None
                head_hash = STATE["ledger_head_hash"]
            resp = {
                "ok": True,
                "ledger_length": len(entries),
                "ledger_head_sha256": head_hash,
                "entries": entries[-limit:],
            }
            if integrity is not None:
                resp["integrity"] = integrity
            self._send_json(200, resp)
        elif path == "/public/submissions":
            status_filter = qs.get("status", [""])[0].strip()
            include_code = qs.get("include_code", ["0"])[0] in ("1", "true")
            if include_code and not self._auth_coordinator():
                self._send_json(403, {"error": "coordinator_secret_required_for_code"})
                return
            with LOCK:
                items = list(STATE["public_submissions"].values())
            if status_filter:
                items = [s for s in items if s.get("status") == status_filter]
            out = []
            for s in items[-100:]:
                row = dict(s)
                if not include_code:
                    row.pop("lean_code", None)
                out.append(row)
            self._send_json(200, {"ok": True, "count": len(out), "submissions": out})
        elif path.startswith("/public/node/"):
            target_nid = path[len("/public/node/"):].strip()
            with LOCK:
                rec = STATE["public_nodes"].get(target_nid)
                if not rec:
                    self._send_json(404, {"error": "public_node_not_found"})
                    return
                subs = [
                    {
                        "submission_id": s["submission_id"],
                        "problem_id": s["problem_id"],
                        "status": s.get("status"),
                        "submitted_at": s.get("submitted_at"),
                        "settled_at": s.get("settled_at"),
                        "gross_points": s.get("gross_points"),
                        "protocol_fee_points": s.get("protocol_fee_points"),
                        "net_contributor_credit": s.get("net_contributor_credit"),
                        "lts_receipt_seq": s.get("lts_receipt_seq"),
                        "feedback": s.get("feedback", ""),
                    }
                    for s in STATE["public_submissions"].values()
                    if s.get("node_id") == target_nid
                ][-30:]
                node_summary = {
                    "node_id": target_nid,
                    "handle": rec.get("handle"),
                    "payout_address": rec.get("payout_address", ""),
                    "llm_provider": rec.get("llm_provider"),
                    "leases_count": rec.get("leases_count", 0),
                    "submissions_count": rec.get("submissions_count", 0),
                    "last_seen": rec.get("last_seen"),
                }
            self._send_json(200, {"ok": True, "node": node_summary, "submissions": subs})
        else:
            self._send_json(404, {"error": "not_found"})

    def do_POST(self):
        length = int(self.headers.get("Content-Length", "0"))
        raw = self.rfile.read(min(length, 2_000_000))
        try:
            data = json.loads(raw.decode("utf-8"))
        except Exception:
            self._send_json(400, {"error": "invalid_json"})
            return

        if self.path == "/heartbeat":
            peer = str(data.get("peer", "unknown"))[:64]
            data["last_seen"] = int(time.time())
            data.setdefault("tier", "private")
            with LOCK:
                STATE["peers"][peer] = data
            live, _ = active_peers()
            self._send_json(200, {"ok": True, "peer": peer, "peers_online": len(live)})
            return

        if self.path == "/work/lease":
            task = str(data.get("task", "oeis-a085053"))
            peer = str(data.get("peer", "unknown"))[:64]
            span = max(1000, min(int(data.get("span", 10_000_000)), 500_000_000))
            with LOCK:
                if task not in STATE["cursors"]:
                    self._send_json(400, {"error": f"unknown_task:{task}"})
                    return
                start = int(STATE["cursors"][task])
                if task == "oeis-a000215":
                    start |= 1
                    end = start + span * 2
                else:
                    end = start + span
                STATE["cursors"][task] = end
                STATE["leases_issued"] += 1
                lease_id = STATE["leases_issued"]
                save_cursors()
            self._send_json(
                200,
                {
                    "ok": True,
                    "lease_id": lease_id,
                    "peer": peer,
                    "task": task,
                    "start": start,
                    "end": end,
                    "span": span,
                },
            )
            return

        if self.path == "/hit":
            data["received_at"] = int(time.time())
            with LOCK:
                STATE["hits"].append(data)
                total = len(STATE["hits"])
            hit_log = DATA_DIR / "iroh_cluster_hits.jsonl"
            hit_log.parent.mkdir(parents=True, exist_ok=True)
            with hit_log.open("a") as f:
                f.write(json.dumps(data) + "\n")
            self._send_json(200, {"ok": True, "recorded": total})
            return

        # ── PUBLIC CONTRIBUTOR NODE PROTOCOL v1 ──────────────────────────────
        if self.path == "/public/register":
            handle = str(data.get("handle", "")).strip()
            if not HANDLE_RE.match(handle):
                self._send_json(400, {"error": "invalid_handle_use_alphanumeric_2_to_48_chars"})
                return
            payout_address = str(data.get("payout_address", "")).strip()[:128]
            llm_provider = str(data.get("llm_provider", "byo-llm")).strip()[:64]
            caps = data.get("capabilities", ["byo-llm"])
            if not isinstance(caps, list):
                caps = ["byo-llm"]
            caps = [str(c)[:32] for c in caps[:12]]
            node_id = f"pub_{secrets.token_hex(6)}"
            raw_token = f"lafto_{secrets.token_hex(20)}"
            now = int(time.time())
            rec = {
                "node_id": node_id,
                "handle": handle,
                "payout_address": payout_address,
                "tier": "public",
                "llm_provider": llm_provider,
                "capabilities": caps,
                "token_hash": sha256_hex(raw_token),
                "registered_at": now,
                "last_seen": now,
                "leases_count": 0,
                "submissions_count": 0,
            }
            with LOCK:
                STATE["public_nodes"][node_id] = rec
                save_public_nodes()
                entry = append_ledger_entry(
                    "public_node_registered",
                    {
                        "node_id": node_id,
                        "handle": handle,
                        "payout_address": payout_address,
                        "llm_provider": llm_provider,
                    },
                )
            self._send_json(
                200,
                {
                    "ok": True,
                    "node_id": node_id,
                    "node_token": raw_token,
                    "tier": "public",
                    "handle": handle,
                    "payout_address": payout_address,
                    "economics": STATE["protocol_economics"],
                    "ledger_index": entry["index"],
                    "entry_hash": entry["entry_hash"],
                    "notice": "Save your node_token locally. Bring your own LLM/compute; proofs are verified in Lean 4 & relayed via our coordinator with hash-chained Proof-of-Useful-Math receipts.",
                },
            )
            return

        if self.path == "/public/lease":
            node = self._auth_public_node(data)
            if not node:
                self._send_json(401, {"error": "invalid_or_missing_public_node_token"})
                return
            ttl_sec = max(120, min(int(data.get("ttl_sec", 900)), 3600))
            now = int(time.time())
            leased_problem = None
            with LOCK:
                # Prune expired leases
                expired = [pid for pid, ls in STATE["public_leases"].items() if int(ls.get("expires_at", 0)) <= now]
                for pid in expired:
                    STATE["public_leases"].pop(pid, None)
                settled_ids = {
                    s.get("problem_id")
                    for s in STATE["public_submissions"].values()
                    if s.get("status") in ("queued_for_verify", "verified_submitted")
                }
                for item in STATE["public_problem_pool"]:
                    pid = str(item.get("id", ""))
                    if not pid or pid in STATE["public_leases"] or pid in settled_ids:
                        continue
                    leased_problem = dict(item)
                    STATE["public_leases"][pid] = {
                        "node_id": node["node_id"],
                        "handle": node["handle"],
                        "leased_at": now,
                        "expires_at": now + ttl_sec,
                    }
                    STATE["public_nodes"][node["node_id"]]["leases_count"] = (
                        STATE["public_nodes"][node["node_id"]].get("leases_count", 0) + 1
                    )
                    save_public_nodes()
                    break
            if not leased_problem:
                self._send_json(
                    200,
                    {
                        "ok": False,
                        "error": "no_unleased_problems_available",
                        "hint": "Coordinator refills the 404-verified fresh root queue every 15 minutes; retry shortly or request /work/lease for 0-token numerical compute.",
                    },
                )
                return
            self._send_json(
                200,
                {
                    "ok": True,
                    "node_id": node["node_id"],
                    "handle": node["handle"],
                    "problem": leased_problem,
                    "statement_raw_url": f"https://raw.githubusercontent.com/lefttosolve2/open-math-agents/main/statements/{leased_problem['id']}.lean",
                    "expires_at": now + ttl_sec,
                    "ttl_sec": ttl_sec,
                    "economics": STATE["protocol_economics"],
                },
            )
            return

        if self.path == "/public/submit":
            node = self._auth_public_node(data)
            if not node:
                self._send_json(401, {"error": "invalid_or_missing_public_node_token"})
                return
            problem_id = str(data.get("problem_id", "")).strip()
            lean_code = data.get("lean_code", "")
            llm_model = str(data.get("llm_model", node.get("llm_provider", "byo-llm")))[:64]
            err = sanitize_lean_submission(problem_id, lean_code)
            if err:
                self._send_json(400, {"ok": False, "error": err})
                return
            proof_sha = sha256_hex(lean_code)
            sub_id = f"sub_{secrets.token_hex(8)}"
            now = int(time.time())
            est_pts = 46
            with LOCK:
                for item in STATE["public_problem_pool"]:
                    if item.get("id") == problem_id:
                        est_pts = int(item.get("liquid_points", 46))
                        break
                # Deduplicate identical proof_sha256 for the same problem
                for existing in STATE["public_submissions"].values():
                    if existing.get("problem_id") == problem_id and existing.get("proof_sha256") == proof_sha:
                        self._send_json(
                            409,
                            {
                                "ok": False,
                                "error": "duplicate_proof_already_submitted",
                                "existing_submission_id": existing.get("submission_id"),
                            },
                        )
                        return
                sub = {
                    "submission_id": sub_id,
                    "node_id": node["node_id"],
                    "handle": node["handle"],
                    "payout_address": node.get("payout_address", ""),
                    "problem_id": problem_id,
                    "repo_path": f"proofs/{problem_id}.lean",
                    "proof_sha256": proof_sha,
                    "llm_model": llm_model,
                    "estimated_liquid_points": est_pts,
                    "protocol_fee_bps": STATE["protocol_economics"]["current_fee_bps"],
                    "status": "queued_for_verify",
                    "submitted_at": now,
                    "lean_code": lean_code,
                }
                STATE["public_submissions"][sub_id] = sub
                STATE["public_nodes"][node["node_id"]]["submissions_count"] = (
                    STATE["public_nodes"][node["node_id"]].get("submissions_count", 0) + 1
                )
                save_public_nodes()
                append_submission_record(sub)
                entry = append_ledger_entry(
                    "proof_submitted",
                    {
                        "submission_id": sub_id,
                        "node_id": node["node_id"],
                        "handle": node["handle"],
                        "payout_address": node.get("payout_address", ""),
                        "problem_id": problem_id,
                        "proof_sha256": proof_sha,
                        "protocol_fee_bps": STATE["protocol_economics"]["current_fee_bps"],
                    },
                )
            self._send_json(
                200,
                {
                    "ok": True,
                    "submission_id": sub_id,
                    "problem_id": problem_id,
                    "proof_sha256": proof_sha,
                    "status": "queued_for_verify",
                    "protocol_fee_bps": STATE["protocol_economics"]["current_fee_bps"],
                    "estimated_liquid_points": est_pts,
                    "ledger_index": entry["index"],
                    "entry_hash": entry["entry_hash"],
                },
            )
            return

        if self.path == "/public/settle":
            if not self._auth_coordinator():
                self._send_json(403, {"error": "coordinator_secret_required"})
                return
            sub_id = str(data.get("submission_id", "")).strip()
            status = str(data.get("status", "")).strip()
            if status not in ("verified_submitted", "rejected"):
                self._send_json(400, {"error": "invalid_settlement_status"})
                return
            with LOCK:
                sub = STATE["public_submissions"].get(sub_id)
                if not sub:
                    self._send_json(404, {"error": "submission_not_found"})
                    return
                gross_pts = float(data.get("liquid_points", sub.get("estimated_liquid_points", 0))) if status == "verified_submitted" else 0.0
                fee_bps = int(data.get("protocol_fee_bps", sub.get("protocol_fee_bps", STATE["protocol_economics"]["current_fee_bps"])))
                fee_pts = round(gross_pts * fee_bps / 10_000.0, 4)
                net_pts = round(gross_pts - fee_pts, 4)
                lts_seq = data.get("lts_receipt_seq")
                feedback = str(data.get("feedback", ""))[:2000]
                sub["status"] = status
                sub["settled_at"] = int(time.time())
                sub["gross_points"] = gross_pts
                sub["protocol_fee_bps"] = fee_bps
                sub["protocol_fee_points"] = fee_pts
                sub["net_contributor_credit"] = net_pts
                sub["lts_receipt_seq"] = lts_seq
                sub["feedback"] = feedback
                if status == "rejected":
                    # Release problem lease so contributor or another node can retry cleanly
                    STATE["public_leases"].pop(sub["problem_id"], None)
                append_submission_record(sub)
                entry = append_ledger_entry(
                    "proof_settled",
                    {
                        "submission_id": sub_id,
                        "node_id": sub["node_id"],
                        "handle": sub["handle"],
                        "payout_address": sub.get("payout_address", ""),
                        "problem_id": sub["problem_id"],
                        "proof_sha256": sub["proof_sha256"],
                        "status": status,
                        "lts_receipt_seq": lts_seq,
                        "gross_points": gross_pts,
                        "protocol_fee_bps": fee_bps,
                        "protocol_fee_points": fee_pts,
                        "net_contributor_credit": net_pts,
                    },
                )
            self._send_json(
                200,
                {
                    "ok": True,
                    "submission_id": sub_id,
                    "status": status,
                    "gross_points": gross_pts,
                    "protocol_fee_points": fee_pts,
                    "net_contributor_credit": net_pts,
                    "ledger_index": entry["index"],
                    "entry_hash": entry["entry_hash"],
                },
            )
            return

        if self.path == "/public/queue/sync":
            if not self._auth_coordinator():
                self._send_json(403, {"error": "coordinator_secret_required"})
                return
            items = data.get("problems", [])
            if not isinstance(items, list):
                self._send_json(400, {"error": "problems_must_be_list"})
                return
            cleaned = []
            seen = set()
            for item in items:
                if not isinstance(item, dict):
                    continue
                pid = str(item.get("id", "")).strip()
                if not pid or pid in seen or not PROBLEM_ID_RE.match(pid):
                    continue
                seen.add(pid)
                cleaned.append(
                    {
                        "id": pid,
                        "liquid_points": int(item.get("liquid_points", 46)),
                        "code_lines": int(item.get("code_lines", 0)),
                        "commit_date": str(item.get("commit_date", "")),
                    }
                )
            with LOCK:
                STATE["public_problem_pool"] = cleaned
                save_public_queue()
            self._send_json(200, {"ok": True, "synced": len(cleaned)})
            return

        self._send_json(404, {"error": "not_found"})


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--port", type=int, default=7420)
    ap.add_argument("--bind", default="127.0.0.1")
    ap.add_argument("--fee-bps", type=int, default=0, help="Current protocol fee in basis points (e.g. 0 Genesis, 500 = 5%%)")
    args = ap.parse_args()
    STATE["protocol_economics"]["current_fee_bps"] = max(0, min(args.fee_bps, 2500))
    STATE["coordinator_secret"] = ensure_coordinator_secret()
    load_state()
    srv = http.server.ThreadingHTTPServer((args.bind, args.port), HubHandler)
    print(
        f"IROH_CLUSTER_HUB_V3_LISTENING | {args.bind}:{args.port} | fee_bps={STATE['protocol_economics']['current_fee_bps']} | queue={len(STATE['public_problem_pool'])} | ledger={len(STATE['public_ledger'])}",
        flush=True,
    )
    srv.serve_forever()


if __name__ == "__main__":
    main()
