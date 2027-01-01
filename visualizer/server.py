#!/usr/bin/env python3
"""
Live Telemetry Server for the 60FPS LeftAFewThingsOut Swarm Visualizer.
Binds strictly to 127.0.0.1:7430 and serves:
  - GET /                : 60FPS HTML5 Canvas Network, Problem & Capacity Visualizer
  - GET /api/telemetry   : Live aggregated telemetry from:
      * Iroh Cluster Hub (http://127.0.0.1:7420/health over encrypted Iroh QUIC!)
      * MacBook M2 Max local CPU/RAM/SSD + Metal GPU / NVMe / RAM MITM / PARI/GP logs
      * Live Left-to-Solve receipts (lts_receipts/receipts.tsv)
      * Active LLM Prover Fleet & current Pareto stats (runs/agy_v2_live_c2/arms_manifest.json)
      * Public Contributor Node Protocol v3 (BYO-LLM nodes + SHA-256 Proof-of-Useful-Math Ledger)
  - GET /api/state       : Same JSON payload as /api/telemetry (includes public_protocol)
"""
import argparse
if __package__:
    from . import progress
else:
    import progress
import http.server
import json
import os
import pathlib
import re
import shutil
import subprocess
import time
import urllib.request

VIS_DIR = pathlib.Path(__file__).resolve().parent
HARNESS_DIR = VIS_DIR.parent
LAST_MATH = HARNESS_DIR.parent
RECEIPTS_PATH = LAST_MATH / "lts_receipts" / "receipts.tsv"
MANIFEST_PATH = HARNESS_DIR / "runs" / "agy_v2_live_c2" / "arms_manifest.json"
RUNS_DIR = HARNESS_DIR / "runs"
BRAIN_DIR = pathlib.Path.home() / ".gemini" / "antigravity-cli" / "brain"

_CACHE = {"ts": 0.0, "data": None}


def tail_line(path: pathlib.Path) -> str:
    if not path.exists():
        return ""
    try:
        with path.open("rb") as f:
            f.seek(0, os.SEEK_END)
            sz = f.tell()
            f.seek(max(0, sz - 4096))
            lines = f.read().decode("utf-8", errors="ignore").splitlines()
            return lines[-1] if lines else ""
    except Exception:
        return ""


def get_mac_stats():
    load = list(os.getloadavg()) if hasattr(os, "getloadavg") else [0, 0, 0]
    cpu_cores = os.cpu_count() or 12
    load_per_core_pct = min(99.9, round((load[0] / cpu_cores) * 100.0, 1))
    disk = shutil.disk_usage("/")
    free_gb = round(disk.free / (1024 ** 3), 1)
    total_gb = round(disk.total / (1024 ** 3), 1)

    mem_free_pct = 85.0
    try:
        mp = subprocess.check_output(["memory_pressure"], text=True, timeout=2, stderr=subprocess.DEVNULL)
        m = re.search(r"System-wide memory free percentage:\s*(\d+)%", mp)
        if m:
            mem_free_pct = float(m.group(1))
    except Exception:
        pass

    metal_line = tail_line(RUNS_DIR / "mac_metal_hits.log")
    ram_line = tail_line(RUNS_DIR / "mac_ram_hits.log")
    nvme_line = tail_line(RUNS_DIR / "mac_nvme_hits.log")
    pari_line = tail_line(RUNS_DIR / "mac_pari_z3.log")

    # Parse concrete progress metrics
    metal_a215 = 0
    metal_a085 = 0
    m1 = re.search(r"gpu_a000215<=(\d+)", metal_line)
    m2 = re.search(r"gpu_a085053<=(\d+)", metal_line)
    if m1:
        metal_a215 = int(m1.group(1))
    if m2:
        metal_a085 = int(m2.group(1))

    nvme_cur = 0
    nvme_max = 274877906943
    mn = re.search(r"verified<=(\d+)\s*/\s*(\d+)", nvme_line)
    if mn:
        nvme_cur, nvme_max = int(mn.group(1)), int(mn.group(2))
    else:
        ms = re.search(r"\((\d+\.\d+)\s*GiB\)", nvme_line)
        if ms:
            nvme_cur = int(float(ms.group(1)) / 16.0 * nvme_max)

    mitm_f = 0
    mf = re.search(r"f=(\d+)", ram_line)
    if mf:
        mitm_f = int(mf.group(1))

    return {
        "host": "macbook-m2-max",
        "cpu_cores": cpu_cores,
        "loadavg": [round(x, 2) for x in load],
        "load_per_core_pct": load_per_core_pct,
        "ram_total_gib": 64.0,
        "ram_used_pct": round(max(10.0, 100.0 - mem_free_pct), 1),
        "gpu_name": "Apple M2 Max Metal GPU",
        "gpu_pct": None,
        "gpu_active": bool(metal_line),
        "disk_free_gib": free_gb,
        "disk_total_gib": total_gb,
        "metal_a000215": metal_a215,
        "metal_a085053": metal_a085,
        "nvme_cur": nvme_cur,
        "nvme_max": nvme_max,
        "mitm_f": mitm_f,
        "engines": {
            "metal": metal_line,
            "ram_mitm": ram_line,
            "nvme_prime": nvme_line,
            "pari_gp": pari_line,
        },
    }


_LAST_HB = 0.0


def get_iroh_hub(mac_stats=None):
    global _LAST_HB
    now = time.time()
    if mac_stats and (now - _LAST_HB) >= 12.0:
        _LAST_HB = now
        try:
            body = json.dumps({
                "peer": "macbook-m2-max",
                "os": "macos",
                "cpu_cores": mac_stats.get("cpu_cores", 12),
                "ram_gib": 64,
                "gpu": "Apple M2 Max Metal",
                "load_1m": (mac_stats.get("loadavg") or [0])[0],
                "load_per_core_pct": mac_stats.get("load_per_core_pct", 0),
                "ram_used_pct": mac_stats.get("ram_used_pct"),
                "gpu_pct": mac_stats.get("gpu_pct"),
                "nvme_cur": mac_stats.get("nvme_cur", 0),
                "mitm_f": mac_stats.get("mitm_f", 0),
                "status": "full_afterburner",
            }).encode("utf-8")
            req = urllib.request.Request(
                "http://127.0.0.1:7420/heartbeat",
                data=body,
                headers={"Content-Type": "application/json"},
                method="POST",
            )
            urllib.request.urlopen(req, timeout=1.5).read()
        except Exception:
            pass
    t0 = time.perf_counter()
    try:
        with urllib.request.urlopen("http://127.0.0.1:7420/health", timeout=2) as r:
            d = json.loads(r.read().decode("utf-8"))
            d["rtt_ms"] = round((time.perf_counter() - t0) * 1000.0, 1)
            return d
    except Exception as e:
        return {"ok": False, "error": str(e), "rtt_ms": -1, "hub": {}, "peers": {}}


def get_public_leaderboard():
    """Fast public leaderboard fetch; fail closed to [] so telemetry never stalls."""
    try:
        with urllib.request.urlopen("http://127.0.0.1:7420/public/leaderboard", timeout=1.5) as r:
            d = json.loads(r.read().decode("utf-8"))
            lb = d.get("leaderboard", [])
            return lb if isinstance(lb, list) else []
    except Exception:
        return []


def build_public_protocol(iroh, leaderboard):
    nodes = iroh.get("public_nodes") or []
    if not isinstance(nodes, list):
        nodes = []
    econ = iroh.get("protocol_economics") or {}
    if not isinstance(econ, dict):
        econ = {}
    return {
        "public_nodes": nodes,
        "public_nodes_online": int(iroh.get("public_nodes_online") or len(nodes) or 0),
        "public_nodes_registered": int(iroh.get("public_nodes_registered") or 0),
        "public_queue_depth": int(iroh.get("public_queue_depth") or 0),
        "public_pending_verifications": int(iroh.get("public_pending_verifications") or 0),
        "protocol_economics": econ,
        "ledger_length": int(iroh.get("ledger_length") or 0),
        "ledger_head_sha256": str(iroh.get("ledger_head_sha256") or ""),
        "leaderboard": leaderboard if isinstance(leaderboard, list) else [],
    }


def get_active_llm_workers():
    workers = []
    if not MANIFEST_PATH.exists():
        return workers
    try:
        mf = json.loads(MANIFEST_PATH.read_text())
        for w in mf.get("workers", []):
            arm_name = w.get("arm", "")
            role = w.get("role", arm_name)
            model = w.get("model", "")
            wid = w.get("conversation_id", "")
            tr = BRAIN_DIR / wid / ".system_generated" / "logs" / "transcript.jsonl"
            current_prob = "screening"
            last_ts = 0
            recent_status = "active"
            if tr.exists():
                try:
                    st = tr.stat()
                    last_ts = int(st.st_mtime)
                    age = time.time() - st.st_mtime
                    recent_status = "working" if age < 240 else "idle"
                    with tr.open("rb") as f:
                        f.seek(0, os.SEEK_END)
                        f.seek(max(0, f.tell() - 24576))
                        chunk = f.read().decode("utf-8", errors="ignore")
                        probs = re.findall(r"(?:mo|mse|oeis|arxiv)-[a-z0-9.\-]+", chunk)
                        if probs:
                            current_prob = probs[-1]
                except Exception:
                    pass
            workers.append({
                "id": role.split()[0] if role else wid[:8],
                "arm": arm_name,
                "model": model,
                "problem": current_prob,
                "status": recent_status,
                "last_ts": last_ts,
            })
    except Exception:
        pass
    return workers


def audit_snapshot():
    notes = (HARNESS_DIR / "LAB_NOTES.md").read_text().rsplit("### Local Receipt Audit Refresh", 1)[-1].split("###", 1)[0]
    arms = []
    summary = {}
    for line in notes.splitlines():
        if not line.startswith("|"):
            continue
        cells = [c.strip().replace("*", "") for c in line.strip("|").split("|")]
        if len(cells) != 5 or not cells[1].isdigit():
            continue
        name, roots, points, tokens, rate = cells
        row = dict(roots=int(roots), pts=int(points.replace(",", "")), pts_per_1m_nc=float(rate))
        if name.startswith("Combined"):
            summary = dict(roots=row["roots"], liquid_pts=row["pts"], rate=row["pts_per_1m_nc"])
        elif name.startswith("V2-"):
            arms.append(dict(row, arm=name[5:], color=["#38bdf8", "#34d399", "#fbbf24"][len(arms) % 3]))
    return arms, summary


def build_telemetry():
    now = time.time()
    if _CACHE["data"] is not None and (now - _CACHE["ts"]) < 1.2:
        return _CACHE["data"]

    mac = get_mac_stats()
    iroh = get_iroh_hub(mac)
    leaderboard = get_public_leaderboard() if iroh.get("ok") else []
    public_protocol = build_public_protocol(iroh, leaderboard)
    total_receipts, recent_receipts, activity = progress.receipts(RECEIPTS_PATH, 24)
    workers = get_active_llm_workers()
    pareto, summary = audit_snapshot()

    # Extract Linux .214 metrics cleanly
    hub = iroh.get("hub", {})
    load214 = hub.get("loadavg", [0, 0, 0])
    mem214 = hub.get("mem_gib", {})
    tot214 = float(mem214.get("MemTotal", 62.55))
    avail214 = float(mem214.get("MemAvailable", 36.0))
    cached214 = float(mem214.get("Cached", 35.0))
    used214 = round(max(0.0, tot214 - avail214), 2)
    eng214 = hub.get("engines", {})

    gpu214_a215 = 0
    gpu214_a085 = 0
    mg1 = re.search(r"gpu_a000215<=(\d+)", eng214.get("gpu_cl", ""))
    mg2 = re.search(r"gpu_a085053<=(\d+)", eng214.get("gpu_cl", ""))
    if mg1:
        gpu214_a215 = int(mg1.group(1))
    if mg2:
        gpu214_a085 = int(mg2.group(1))

    mitm214_f = 0
    mf2 = re.search(r"f=(\d+)", eng214.get("ram_mitm", ""))
    if mf2:
        mitm214_f = int(mf2.group(1))

    data = {
        "ts": int(now),
        "iroh_ok": bool(iroh.get("ok")),
        "iroh_rtt_ms": iroh.get("rtt_ms", -1),
        "iroh_version": iroh.get("version", "2.0"),
        "leases_issued": iroh.get("leases_issued", 0),
        "hits_count": iroh.get("hits_count", 0),
        "peers": iroh.get("peers", {}),
        "linux214": {
            "host": hub.get("host", "onnig-z690mitxax"),
            "cpu_cores": 16,
            "loadavg": [round(float(x), 2) for x in load214],
            "load_per_core_pct": min(99.9, round((float(load214[0]) / 16.0) * 100.0, 1)) if load214 else 0.0,
            "ram_total_gib": tot214,
            "ram_used_gib": used214,
            "ram_available_gib": avail214,
            "ram_cached_gib": cached214,
            "ram_used_pct": min(99.9, round((used214 / max(1.0, tot214)) * 100.0, 1)),
            "gpu_name": "Intel UHD Graphics 770 (OpenCL)",
            "gpu_pct": hub.get("gpu_pct"),
            "gpu_active": gpu214_a215 > 0,
            "gpu_a000215": gpu214_a215,
            "gpu_a085053": gpu214_a085,
            "mitm_f": mitm214_f,
            "engines": eng214,
        },
        "macbook": mac,
        "total_receipts": total_receipts,
        "recent_receipts": recent_receipts,
        "workers": workers,
        "pareto": pareto,
        "v2_summary": summary,
        "activity": activity,
        "feeds": progress.feeds.copy(),
        "public_protocol": public_protocol,
    }
    _CACHE["ts"] = now
    _CACHE["data"] = data
    return data


class VisHandler(http.server.BaseHTTPRequestHandler):
    def log_message(self, fmt, *args):
        return

    def do_GET(self):
        if self.path in ("/api/telemetry", "/api/state"):
            body = json.dumps(build_telemetry()).encode("utf-8")
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Cache-Control", "no-store")
            self.send_header("Access-Control-Allow-Origin", "*")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
        elif self.path in ("/", "/index.html"):
            html = (VIS_DIR / "index.html").read_bytes()
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Content-Length", str(len(html)))
            self.end_headers()
            self.wfile.write(html)
        else:
            self.send_response(404)
            self.end_headers()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--port", type=int, default=7430)
    args = ap.parse_args()
    srv = http.server.ThreadingHTTPServer(("127.0.0.1", args.port), VisHandler)
    print(f"SWARM_VISUALIZER_LIVE | http://127.0.0.1:{args.port}", flush=True)
    progress.start()
    srv.serve_forever()


if __name__ == "__main__":
    main()
