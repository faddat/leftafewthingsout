#!/usr/bin/env python3
"""
Iroh Cluster Mesh Hub (HTTP over Iroh dumbpipe QUIC)
Binds strictly to 127.0.0.1:7420 and is exposed exclusively over an encrypted,
NAT-traversing Iroh QUIC tunnel (`dumbpipe listen-tcp --host 127.0.0.1:7420`).

Provides:
  - GET  /health        : Live host CPU/RAM/NVMe/GPU/zero-token-sweeper telemetry + peer heartbeats
  - POST /heartbeat     : Peers (MacBook, woke Macs, Linux nodes) register hardware stats & search ranges
  - POST /hit           : Peers report verified `HIT_CONFIRMED` counterexamples or solved Lean proofs
  - GET  /hits          : List all cluster-wide hits & zero-token proofs

Note on attribution: Proofs submitted through the shared coordinator currently credit @faddat
on Left to Solve (for now). Standalone users running with their own GitHub/SSH key via tools/oma.sh
receive credit directly to their own handle.
"""
import argparse
import http.server
import json
import os
import pathlib
import platform
import socket
import subprocess
import time

STATE = {
    "started_at": int(time.time()),
    "host": socket.gethostname(),
    "arch": platform.machine(),
    "peers": {},
    "hits": [],
}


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
    # Read recent zero-token logs if present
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
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, fmt, *args):
        return  # Keep stdout clean

    def do_GET(self):
        if self.path == "/health":
            self._send_json(
                200,
                {
                    "ok": True,
                    "transport": "iroh-quic-dumbpipe",
                    "credit_note": "Shared mesh submissions currently credit @faddat on Left to Solve (for now).",
                    "hub": local_telemetry(),
                    "peers": STATE["peers"],
                    "hits_count": len(STATE["hits"]),
                },
            )
        elif self.path == "/hits":
            self._send_json(200, {"hits": STATE["hits"]})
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
            peer = data.get("peer", "unknown")
            data["last_seen"] = int(time.time())
            STATE["peers"][peer] = data
            self._send_json(200, {"ok": True, "peer": peer, "peers_online": len(STATE["peers"])})
        elif self.path == "/hit":
            data["received_at"] = int(time.time())
            STATE["hits"].append(data)
            hit_log = pathlib.Path.home() / "oma_work/iroh_cluster_hits.jsonl"
            hit_log.parent.mkdir(parents=True, exist_ok=True)
            with hit_log.open("a") as f:
                f.write(json.dumps(data) + "\n")
            self._send_json(200, {"ok": True, "recorded": len(STATE["hits"])})
        else:
            self._send_json(404, {"error": "not_found"})


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--port", type=int, default=7420)
    args = ap.parse_args()
    srv = http.server.ThreadingHTTPServer(("127.0.0.1", args.port), HubHandler)
    print(f"IROH_CLUSTER_HUB_LISTENING | 127.0.0.1:{args.port}", flush=True)
    srv.serve_forever()


if __name__ == "__main__":
    main()
