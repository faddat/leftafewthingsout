#!/usr/bin/env python3
"""
Iroh Cluster Mesh Hub v2 (HTTP over Encrypted Iroh dumbpipe QUIC)
Binds strictly to 127.0.0.1:7420 and is exposed exclusively over an encrypted,
NAT-traversing Iroh QUIC tunnel (`dumbpipe listen-tcp --host 127.0.0.1:7420`)
using a persistent `IROH_SECRET` identity so node tickets survive restarts!

Security Boundary:
  - Worker nodes NEVER hold LLM API keys or Left-to-Solve SSH submission signing keys.
  - Only the sole coordinator MacBook signs & POSTs accepted proofs to lefttosolve.com/api/submit.

Endpoints:
  - GET  /health         : Live host CPU/RAM/NVMe/GPU telemetry + active peers (prunes stale >5m)
  - POST /heartbeat      : Peers (MacBook, Windows, Linux, Android, iOS) report hardware stats
  - POST /work/lease     : Dynamically leases non-overlapping numerical search blocks across peers
  - POST /hit            : Peers report verified `HIT_CONFIRMED` witnesses or drafted Lean 4 proofs
  - GET  /hits           : Lists all cluster-wide verified hits & submitted mobile LLM drafts

Attribution Note: Shared mesh submissions currently credit @faddat on Left to Solve (for now).
"""
import argparse
import http.server
import json
import os
import pathlib
import platform
import socket
import threading
import time

LOCK = threading.Lock()
LEASE_FILE = pathlib.Path.home() / "oma_work/iroh_work_leases.json"

STATE = {
    "started_at": int(time.time()),
    "host": socket.gethostname(),
    "arch": platform.machine(),
    "peers": {},
    "hits": [],
    # Monotonic non-overlapping dynamic search cursors for any newly joined Windows/Linux/Mobile peer
    "cursors": {
        "oeis-a000215": 60_000_000_001,
        "oeis-a085053": 60_000_000_000,
        "euler-sextic-f": 30_000,
    },
    "leases_issued": 0,
}


def load_cursors():
    if LEASE_FILE.exists():
        try:
            saved = json.loads(LEASE_FILE.read_text())
            if isinstance(saved.get("cursors"), dict):
                STATE["cursors"].update(saved["cursors"])
            STATE["leases_issued"] = int(saved.get("leases_issued", 0))
        except Exception:
            pass


def save_cursors():
    try:
        LEASE_FILE.parent.mkdir(parents=True, exist_ok=True)
        LEASE_FILE.write_text(json.dumps({"cursors": STATE["cursors"], "leases_issued": STATE["leases_issued"]}))
    except Exception:
        pass


def active_peers(max_age_sec=300):
    now = int(time.time())
    with LOCK:
        live = {k: v for k, v in STATE["peers"].items() if now - int(v.get("last_seen", 0)) <= max_age_sec}
        stale_count = len(STATE["peers"]) - len(live)
    return live, stale_count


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
        self.send_header("Access-Control-Allow-Headers", "Content-Type")
        self.end_headers()

    def log_message(self, fmt, *args):
        return

    def do_GET(self):
        if self.path == "/health":
            live, stale = active_peers()
            self._send_json(
                200,
                {
                    "ok": True,
                    "version": "2.0",
                    "transport": "iroh-quic-dumbpipe",
                    "security_boundary": "Zero-credential worker hub; all API keys & SSH submission keys live strictly on the coordinator MacBook.",
                    "credit_note": "Shared mesh submissions currently credit @faddat on Left to Solve (for now).",
                    "hub": local_telemetry(),
                    "peers": live,
                    "peers_online": len(live),
                    "stale_peers_pruned": stale,
                    "cursors": STATE["cursors"],
                    "leases_issued": STATE["leases_issued"],
                    "hits_count": len(STATE["hits"]),
                },
            )
        elif self.path == "/hits":
            with LOCK:
                hits_copy = list(STATE["hits"])
            self._send_json(200, {"hits": hits_copy})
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
            with LOCK:
                STATE["peers"][peer] = data
            live, _ = active_peers()
            self._send_json(200, {"ok": True, "peer": peer, "peers_online": len(live)})
        elif self.path == "/work/lease":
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
        elif self.path == "/hit":
            data["received_at"] = int(time.time())
            with LOCK:
                STATE["hits"].append(data)
                total = len(STATE["hits"])
            hit_log = pathlib.Path.home() / "oma_work/iroh_cluster_hits.jsonl"
            hit_log.parent.mkdir(parents=True, exist_ok=True)
            with hit_log.open("a") as f:
                f.write(json.dumps(data) + "\n")
            self._send_json(200, {"ok": True, "recorded": total})
        else:
            self._send_json(404, {"error": "not_found"})


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--port", type=int, default=7420)
    args = ap.parse_args()
    load_cursors()
    srv = http.server.ThreadingHTTPServer(("127.0.0.1", args.port), HubHandler)
    print(f"IROH_CLUSTER_HUB_V2_LISTENING | 127.0.0.1:{args.port}", flush=True)
    srv.serve_forever()


if __name__ == "__main__":
    main()
