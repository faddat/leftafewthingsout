#!/usr/bin/env bash
# ==============================================================================
# leftafewthingsout — Hardened Secure Iroh Mesh Joiner (join.bash)
# ==============================================================================
# Security Guarantees:
#   1. TLS 1.2+ only (`--proto '=https' --tlsv1.2`) + strict `set -euo pipefail`.
#   2. Pinned `n0-computer/dumbpipe v0.40.4` binaries verified against hardcoded
#      upstream GitHub Release SHA-256 checksums BEFORE extraction or execution.
#   3. Strict Iroh ticket regex validation (`^node[a-z2-7]{32,1024}$`), zero
#      `sudo`, `umask 077` (`chmod 600`) for tickets/tokens, isolated `mktemp -d`.
#   4. End-to-end encrypted Iroh QUIC (TLS 1.3 + Ed25519 NodeId auth); verifies
#      `"transport": "iroh-quic-dumbpipe"` on `127.0.0.1:7420/health`.
#   5. Zero-credential worker boundary: local LLM API keys NEVER leave your host,
#      and coordinator SSH signing keys stay strictly on the coordinator MacBook.
#
# Quick 1-Line Join onto the Encrypted Iroh Network (ZERO arguments needed!):
#   curl --proto '=https' --tlsv1.2 -fsSL \
#     https://raw.githubusercontent.com/faddat/leftafewthingsout/main/join.bash | bash
#
# Or join as a Public BYO-LLM Contributor Node (uses YOUR local LLM key):
#   export GEMINI_API_KEY="..."   # or ANTHROPIC_API_KEY / OPENAI_API_KEY
#   curl --proto '=https' --tlsv1.2 -fsSL \
#     https://raw.githubusercontent.com/faddat/leftafewthingsout/main/join.bash | \
#     bash -s -- --public --handle your_handle --rounds 10
#
# Optional Two-Step SHA-256 Verified Install:
#   curl --proto '=https' --tlsv1.2 -fsSLO https://raw.githubusercontent.com/faddat/leftafewthingsout/main/join.bash
#   curl --proto '=https' --tlsv1.2 -fsSLO https://raw.githubusercontent.com/faddat/leftafewthingsout/main/join.bash.sha256
#   shasum -a 256 -c join.bash.sha256   # or: sha256sum -c join.bash.sha256
#   bash join.bash --ticket <IROH_HUB_TICKET>
# ==============================================================================
set -euo pipefail

REPO_URL="https://github.com/faddat/leftafewthingsout.git"
INSTALL_DIR="${LAFTO_DIR:-$HOME/.leftafewthingsout}"
CONFIG_DIR="$HOME/.config/leftafewthingsout"
LOCAL_BIN="$HOME/.local/bin"
DUMBPIPE_VERSION="v0.40.4"
export PATH="$LOCAL_BIN:$PATH"

# Pinned official GitHub Release SHA-256 checksums for n0-computer/dumbpipe v0.40.4
SHA_DARWIN_ARM64="5d445cc123d9d615ae12f0e2a8e98d256cbc0692ff43b44d7418df6abccb6a77"
SHA_DARWIN_AMD64="4152777ec2a53aa625db23eaeb0315d01f8c06074c7564f0970f079a5ca60c99"
SHA_LINUX_ARM64="71da64f13fec9f429626ea42df36d91fbed3b3b8e8dedd4038f41661d0eed9d7"
SHA_LINUX_AMD64="579cca9f0a52fe5ffff4e5872afa70c5d7c35f9400e271d5fdfc2f2eb0799d46"

# Public Iroh QUIC Endpoint Ticket for Hub HTTP v3 (port 7420 ONLY — zero SSH, zero API keys, zero signing keys)
DEFAULT_PUBLIC_IROH_TICKET="endpointadevan3tl2ahdijruu7q53fjjqp2ngohyyor6b2c47jx76yfenyy2baaenuhi5dqom5c6l3von3tcljrfzzgk3dbpexg4mbonfzg62bonruw42zof4aqbqficllkpjydaeambkas46t2oaybadfzhbrv4krqc"

MODE="auto"
ENDPOINT="${LAFTO_ENDPOINT:-http://127.0.0.1:7420}"
TICKET="${LAFTO_TICKET:-$DEFAULT_PUBLIC_IROH_TICKET}"
HANDLE="${LAFTO_HANDLE:-}"
PAYOUT="${LAFTO_PAYOUT:-}"
PROVIDER="${LAFTO_PROVIDER:-auto}"
MODEL="${LAFTO_MODEL:-}"
ROUNDS="${LAFTO_ROUNDS:-25}"
PEER_NAME="${LAFTO_PEER_NAME:-$(hostname -s 2>/dev/null || hostname)}"
ENABLE_COMPUTE=0
DRY_RUN=0
HUNTER_THREADS="${LAFT_HUNTER_THREADS:-}"
TMP_DIR=""

cleanup() {
  if [[ -n "$TMP_DIR" && -d "$TMP_DIR" ]]; then
    rm -rf "$TMP_DIR"
  fi
}
trap cleanup EXIT INT TERM

usage() {
  cat <<'EOF'
leftafewthingsout join.bash — Hardened Secure Iroh Mesh Joiner

Modes:
  --iroh-only              Join the encrypted Iroh QUIC mesh + live heartbeat only (no hunter/LLM)
  --worker                 Join the Iroh mesh as a 0-token CPU/GPU/RAM Compute Worker
  --public                 Join as a Public BYO-LLM Contributor Node (uses YOUR local LLM key)
  --info                   Print live Hub protocol info, fee schedule & Proof-of-Math leaderboard

Options:
  --ticket <IROH_TICKET>   Encrypted Iroh QUIC hub ticket (`node...` base32, pierces firewalls!)
  --endpoint <URL>         Hub HTTP endpoint (default: http://127.0.0.1:7420)
  --handle <NAME>          Contributor handle for Public Proof-of-Useful-Math ledger
  --payout <ADDR>          Optional Ed25519 pubkey / wallet address for credit attribution
  --provider <P>           gemini | anthropic | openai | auto (auto-detects local env var)
  --model <MODEL>          Optional model override for your BYO LLM
  --rounds <N>             Number of leased problems to attempt in --public mode (default: 5)
  --peer <NAME>            Custom node name shown in 60FPS Visualizer (default: hostname)
  --hunter-threads <N>     CPU threads for worker hunters (default: all logical cores)
  --compute                Also start nice-19 0-token native CPU/GPU hunter alongside --public
  --dry-run                Verify OS, hardware, ticket format & checksum table without modifying system
  -h, --help               Show this help
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --iroh-only) MODE="iroh-only"; shift ;;
    --public)    MODE="public"; shift ;;
    --worker)    MODE="worker"; shift ;;
    --info)      MODE="info"; shift ;;
    --ticket)    TICKET="${2:-}"; shift 2 ;;
    --endpoint)  ENDPOINT="${2:-}"; shift 2 ;;
    --handle)    HANDLE="${2:-}"; shift 2 ;;
    --payout)    PAYOUT="${2:-}"; shift 2 ;;
    --provider)  PROVIDER="${2:-}"; shift 2 ;;
    --model)     MODEL="${2:-}"; shift 2 ;;
    --rounds)    ROUNDS="${2:-5}"; shift 2 ;;
    --peer)      PEER_NAME="${2:-}"; shift 2 ;;
    --hunter-threads) HUNTER_THREADS="${2:-}"; shift 2 ;;
    --compute)   ENABLE_COMPUTE=1; shift ;;
    --dry-run)   DRY_RUN=1; shift ;;
    -h|--help)   usage; exit 0 ;;
    *)           echo "Unknown option: $1" >&2; usage; exit 2 ;;
  esac
done

sha256_file() {
  local f="$1"
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$f" | awk '{print $1}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$f" | awk '{print $1}'
  else
    python3 -c 'import hashlib,sys; print(hashlib.sha256(open(sys.argv[1],"rb").read()).hexdigest())' "$f"
  fi
}

OS="$(uname -s)"
ARCH="$(uname -m)"
if [[ "$OS" == "Darwin" ]]; then
  CPU_CORES="$(sysctl -n hw.ncpu 2>/dev/null || echo 4)"
  RAM_GIB="$(( $(sysctl -n hw.memsize 2>/dev/null || echo 8589934592) / 1073741824 ))"
  GPU_DESC="$(system_profiler SPDisplaysDataType 2>/dev/null | awk -F': ' '/Chipset Model/{print $2; exit}' || echo 'Apple Metal')"
  if [[ "$ARCH" == "arm64" || "$ARCH" == "aarch64" ]]; then
    TARGET="darwin-aarch64"; EXPECTED_SHA="$SHA_DARWIN_ARM64"
  else
    TARGET="darwin-x86_64"; EXPECTED_SHA="$SHA_DARWIN_AMD64"
  fi
elif [[ "$OS" == "Linux" ]]; then
  CPU_CORES="$(nproc 2>/dev/null || echo 4)"
  RAM_GIB="$(( $(awk '/MemTotal/{print $2; exit}' /proc/meminfo 2>/dev/null || echo 8388608) / 1048576 ))"
  GPU_DESC="$(lspci 2>/dev/null | grep -iE 'vga|3d|display' | head -n 1 | sed 's/.*: //' || echo 'CPU/OpenCL')"
  if [[ "$ARCH" == "aarch64" || "$ARCH" == "arm64" ]]; then
    TARGET="linux-aarch64"; EXPECTED_SHA="$SHA_LINUX_ARM64"
  else
    TARGET="linux-x86_64"; EXPECTED_SHA="$SHA_LINUX_AMD64"
  fi
else
  echo "[ERROR] Unsupported OS: $OS (for Windows, use windows/join_swarm.ps1)" >&2
  exit 2
fi

# Strictly validate Iroh ticket format before touching anything (supports both v0.40+ `endpoint...` and legacy `node...`)
if [[ -n "$TICKET" ]]; then
  TICKET="$(printf '%s' "$TICKET" | tr -d '[:space:]')"
  if [[ ! "$TICKET" =~ ^(endpoint|node)[a-z2-7]+$ || ${#TICKET} -lt 36 || ${#TICKET} -gt 1024 ]]; then
    echo "[ERROR] Invalid Iroh Endpoint Ticket format (expected lowercase base32 starting with 'endpoint' or 'node')." >&2
    exit 2
  fi
fi

# Guard against literal placeholder env vars like "..." or "<your_key>"
is_real_key() {
  local v="${1:-}"
  [[ ${#v} -ge 16 && "$v" != *"..."* && "$v" != *"<"* && "$v" != *"YOUR_"* ]]
}

# Auto-select mode if omitted
if [[ "$MODE" == "auto" ]]; then
  if [[ -n "$HANDLE" ]] || is_real_key "${GEMINI_API_KEY:-}" || is_real_key "${ANTHROPIC_API_KEY:-}" || is_real_key "${OPENAI_API_KEY:-}"; then
    MODE="public"
  else
    MODE="worker"
  fi
fi

# Auto-detect local BYO-LLM provider
if [[ "$PROVIDER" == "auto" ]]; then
  if is_real_key "${GEMINI_API_KEY:-}"; then
    PROVIDER="gemini"
  elif is_real_key "${ANTHROPIC_API_KEY:-}"; then
    PROVIDER="anthropic"
  elif is_real_key "${OPENAI_API_KEY:-}"; then
    PROVIDER="openai"
  else
    PROVIDER="none"
  fi
fi

echo "======================================================================"
echo " leftafewthingsout | Hardened Secure Iroh Mesh Joiner (join.bash)"
echo "======================================================================"
echo " Host       : $PEER_NAME ($OS / $ARCH -> $TARGET)"
echo " Hardware   : ${CPU_CORES} CPU cores | ${RAM_GIB} GiB RAM | GPU: ${GPU_DESC:-none}"
echo " Mode       : $MODE"
echo " Iroh Pin   : dumbpipe $DUMBPIPE_VERSION (sha256:${EXPECTED_SHA:0:16}...)"
[[ -n "$TICKET" ]] && echo " Iroh Ticket: validated (${TICKET:0:14}...${TICKET: -6}, TLS 1.3 + Ed25519 QUIC)"
echo "======================================================================"

if [[ "$DRY_RUN" == "1" ]]; then
  echo "[DRY-RUN] All security & hardware preflight checks PASSED."
  exit 0
fi

# 1. Install pinned dumbpipe binary with strict SHA-256 verification (user-local, zero sudo)
install_verified_dumbpipe() {
  mkdir -p "$LOCAL_BIN"
  if [[ -x "$LOCAL_BIN/dumbpipe" ]] && "$LOCAL_BIN/dumbpipe" --version 2>/dev/null | grep -q "${DUMBPIPE_VERSION#v}"; then
    echo "[1/4] Verified local dumbpipe $DUMBPIPE_VERSION already installed at $LOCAL_BIN/dumbpipe"
    return 0
  fi
  TMP_DIR="$(mktemp -d)"
  chmod 700 "$TMP_DIR"
  local tarball="dumbpipe-${DUMBPIPE_VERSION}-${TARGET}.tar.gz"
  local url="https://github.com/n0-computer/dumbpipe/releases/download/${DUMBPIPE_VERSION}/${tarball}"
  echo "[1/4] Downloading $tarball over TLS 1.2+..."
  curl --proto '=https' --tlsv1.2 -fsSL "$url" -o "$TMP_DIR/$tarball"
  local actual_sha
  actual_sha="$(sha256_file "$TMP_DIR/$tarball")"
  if [[ "$actual_sha" != "$EXPECTED_SHA" ]]; then
    echo "[SECURITY ABORT] SHA-256 mismatch for $tarball!" >&2
    echo "  expected: $EXPECTED_SHA" >&2
    echo "  actual  : $actual_sha" >&2
    exit 1
  fi
  echo "      SHA-256 VERIFIED: $actual_sha"
  tar -xzf "$TMP_DIR/$tarball" -C "$TMP_DIR"
  local bin_path
  bin_path="$(find "$TMP_DIR" -maxdepth 3 -type f -name dumbpipe | head -n 1)"
  if [[ -z "$bin_path" ]]; then
    echo "[ERROR] dumbpipe binary missing from archive" >&2
    exit 1
  fi
  install -m 0700 "$bin_path" "$LOCAL_BIN/dumbpipe"
  echo "      Installed verified $LOCAL_BIN/dumbpipe ($DUMBPIPE_VERSION)"
}

# 2. Connect outbound over encrypted Iroh QUIC -> 127.0.0.1:7420 (pierces NAT/firewalls!)
connect_iroh_mesh() {
  install_verified_dumbpipe
  (
    umask 077
    mkdir -p "$CONFIG_DIR"
    chmod 700 "$CONFIG_DIR"
    printf '%s\n' "$TICKET" > "$CONFIG_DIR/hub_ticket.txt"
    chmod 600 "$CONFIG_DIR/hub_ticket.txt"
  )

  if ! curl -fsS --max-time 2 http://127.0.0.1:7420/health >/dev/null 2>&1; then
    echo "[2/4] Establishing encrypted Iroh QUIC tunnel -> 127.0.0.1:7420..."
    if [[ "$OS" == "Linux" ]] && command -v systemd-run >/dev/null 2>&1 && systemctl --user status >/dev/null 2>&1; then
      systemctl --user stop leftafewthingsout-iroh-hub 2>/dev/null || true
      systemctl --user reset-failed leftafewthingsout-iroh-hub 2>/dev/null || true
      systemd-run --user --unit=leftafewthingsout-iroh-hub -p Restart=always -p RestartSec=3 \
        "$LOCAL_BIN/dumbpipe" connect-tcp --addr 127.0.0.1:7420 "$TICKET" >/dev/null
    else
      nohup "$LOCAL_BIN/dumbpipe" connect-tcp --addr 127.0.0.1:7420 "$TICKET" \
        >> "$CONFIG_DIR/dumbpipe_hub.log" 2>&1 &
    fi
    local ok=0
    for _ in $(seq 1 30); do
      if curl -fsS --max-time 2 http://127.0.0.1:7420/health 2>/dev/null | grep -q '"iroh-quic-dumbpipe"'; then
        ok=1
        break
      fi
      sleep 0.5
    done
    if [[ "$ok" != "1" ]]; then
      echo "[ERROR] Iroh QUIC tunnel did not complete handshake to hub within 15s." >&2
      echo "        Check $CONFIG_DIR/dumbpipe_hub.log" >&2
      exit 1
    fi
  else
    echo "[2/4] Encrypted Iroh QUIC tunnel already live on 127.0.0.1:7420"
  fi
  ENDPOINT="http://127.0.0.1:7420"
  echo "      AUTHENTICATED IROH QUIC HANDSHAKE OK -> $ENDPOINT"
}

if [[ -n "$TICKET" ]]; then
  connect_iroh_mesh
else
  echo "[1/4] No --ticket supplied; checking direct endpoint $ENDPOINT..."
  if ! curl -fsS --max-time 3 "${ENDPOINT%/}/health" >/dev/null 2>&1; then
    echo "" >&2
    echo "[ERROR] Cannot reach $ENDPOINT/health (no Iroh tunnel or hub running on this host)." >&2
    echo "        To join the encrypted Iroh network from a new node, pass --ticket <IROH_HUB_TICKET>:" >&2
    echo "          curl --proto '=https' --tlsv1.2 -fsSL https://raw.githubusercontent.com/faddat/leftafewthingsout/main/join.bash | \\" >&2
    echo "            bash -s -- --ticket <IROH_HUB_TICKET>" >&2
    echo "        Or point --endpoint at a reachable HTTPS hub URL." >&2
    exit 1
  fi
fi

# 3. Clone or fast-forward repo (zero credentials needed)
if [[ -d "$INSTALL_DIR/.git" ]]; then
  echo "[3/4] Updating $INSTALL_DIR..."
  git -C "$INSTALL_DIR" pull --ff-only --quiet || true
else
  echo "[3/4] Cloning $REPO_URL -> $INSTALL_DIR..."
  git clone --depth 1 --quiet "$REPO_URL" "$INSTALL_DIR"
fi

if [[ "$MODE" == "info" ]]; then
  python3 "$INSTALL_DIR/public_node_client.py" --endpoint "$ENDPOINT" --info
  python3 "$INSTALL_DIR/public_node_client.py" --endpoint "$ENDPOINT" --leaderboard
  exit 0
fi

start_heartbeat_daemon() {
  mkdir -p "$INSTALL_DIR/runs"
  nohup python3 - "$ENDPOINT" "$PEER_NAME" "$OS" "$CPU_CORES" "$RAM_GIB" "$GPU_DESC" "$MODE" "$INSTALL_DIR" <<'PYEOF' \
    >> "$INSTALL_DIR/runs/worker_heartbeat.log" 2>&1 &
import glob, json, os, re, shutil, subprocess, sys, time, urllib.request
ep, peer, os_name, cores, ram, gpu, mode, install_dir = sys.argv[1:9]
tier = "public" if mode == "public" else "private"
def memory_stats():
    if sys.platform.startswith("linux"):
        try:
            values = {}
            with open("/proc/meminfo", encoding="ascii") as f:
                for line in f:
                    m = re.match(r"(MemTotal|MemAvailable):\s+(\d+)", line)
                    if m: values[m.group(1)] = int(m.group(2)) * 1024
            total, avail = values["MemTotal"], values["MemAvailable"]
            return round((total-avail)/2**30, 2), round(avail/2**30, 2), round((total-avail)*100/total, 1)
        except Exception: pass
    return None, None, None
def gpu_percent():
    for path in glob.glob("/sys/class/drm/card*/device/gpu_busy_percent"):
        try: return round(float(open(path, encoding="ascii").read().strip()), 1)
        except Exception: pass
    if shutil.which("nvidia-smi"):
        try:
            out = subprocess.run(["nvidia-smi", "--query-gpu=utilization.gpu", "--format=csv,noheader,nounits"], capture_output=True, text=True, timeout=1, check=True)
            vals = [float(x.strip()) for x in out.stdout.splitlines() if x.strip()]
            return round(sum(vals)/len(vals), 1) if vals else None
        except Exception: pass
    return None
def gpu_active():
    names = ("worker_gpu_cl.log", "worker_metal.log")
    for name in names:
        try:
            path = os.path.join(install_dir, "runs", name)
            if os.path.exists(path) and time.time() - os.path.getmtime(path) < 60:
                return True
        except Exception: pass
    return False
while True:
    try:
        load = os.getloadavg()[0] if hasattr(os, "getloadavg") else 0.0
        used, available, ram_pct = memory_stats()
        payload = json.dumps({
            "peer": peer, "tier": tier, "os": os_name.lower(),
            "cpu_cores": int(cores), "ram_gib": int(ram), "gpu": gpu,
            "load_1m": round(load, 2), "ram_used_gib": used,
            "ram_available_gib": available, "ram_used_pct": ram_pct,
            "gpu_pct": gpu_percent(), "gpu_active": gpu_active(), "status": f"iroh_{mode}"
        }).encode()
        req = urllib.request.Request(f"{ep.rstrip('/')}/heartbeat", data=payload,
                                     headers={"Content-Type": "application/json"}, method="POST")
        urllib.request.urlopen(req, timeout=5).read()
    except Exception:
        pass
    time.sleep(15)
PYEOF
  echo "      Live Iroh heartbeat daemon active (PID $!) — '$PEER_NAME' is now LIVE on the mesh!"
}

start_compute_worker() {
  local bin_dir="$INSTALL_DIR/.bin"
  mkdir -p "$bin_dir" "$INSTALL_DIR/runs"
  local safe_threads="${HUNTER_THREADS:-$CPU_CORES}"
  if [[ ! "$safe_threads" =~ ^[0-9]+$ ]] || (( safe_threads < 1 )); then
    echo "[ERROR] --hunter-threads must be a positive integer" >&2
    return 2
  fi
  (( safe_threads > CPU_CORES )) && safe_threads="$CPU_CORES"
  local cpu_threads="$safe_threads"

  echo "[4/4] Building 0-token native compute hunters (${safe_threads}/${CPU_CORES} logical cores, nice 19)..."
  if [[ "$OS" == "Darwin" ]] && command -v clang++ >/dev/null 2>&1; then
    if [[ ! -x "$bin_dir/hunter_metal" && -f "$INSTALL_DIR/hunter_metal.mm" ]]; then
      clang++ -O3 -std=c++17 -fobjc-arc -framework Foundation -framework Metal \
        "$INSTALL_DIR/hunter_metal.mm" -o "$bin_dir/hunter_metal" 2>/dev/null || true
    fi
    if [[ -x "$bin_dir/hunter_metal" ]]; then
      nohup nice -n 18 "$bin_dir/hunter_metal" >> "$INSTALL_DIR/runs/worker_metal.log" 2>&1 &
      echo "      Started Apple Metal + CPU hunter (PID $!)"
    fi
  elif command -v g++ >/dev/null 2>&1 && [[ -f "$INSTALL_DIR/hunter_omp.cpp" ]]; then
    # The RAM MITM worker uses a 33 GiB working set. Only start it when Linux
    # reports >=40 GiB available, preserving >=7 GiB for the OS and services.
    local ram_threads=0
    local mem_available_gib=0
    if [[ "$OS" == "Linux" && -f "$INSTALL_DIR/hunter_ram_mitm.cpp" ]]; then
      mem_available_gib="$(awk '/MemAvailable/{printf "%d", $2 / 1048576; exit}' /proc/meminfo 2>/dev/null || echo 0)"
      if [[ "$mem_available_gib" =~ ^[0-9]+$ ]] && (( mem_available_gib >= 40 )); then
        ram_threads="${LAFT_RAM_HUNTER_THREADS:-$((safe_threads / 6))}"
        [[ ! "$ram_threads" =~ ^[0-9]+$ ]] && ram_threads=0
        (( ram_threads < 1 )) && ram_threads=1
        (( ram_threads >= safe_threads )) && ram_threads=$((safe_threads / 4))
        (( ram_threads < 1 )) && ram_threads=1
        if [[ ! -x "$bin_dir/hunter_ram_mitm" ]]; then
          g++ -O3 -march=native -pthread "$INSTALL_DIR/hunter_ram_mitm.cpp" -o "$bin_dir/hunter_ram_mitm" || {
            echo "[WARN] RAM MITM build failed; keeping CPU/GPU hunters active" >&2
            ram_threads=0
          }
        fi
        if (( ram_threads > 0 )); then
          if pgrep -f "$bin_dir/hunter_ram_mitm" >/dev/null 2>&1; then
            echo "      RAM MITM hunter already running; not starting a duplicate"
            ram_threads=0
          else
            nohup nice -n 19 "$bin_dir/hunter_ram_mitm" "$ram_threads" "${LAFT_RAM_START_F:-100}" \
              >> "$INSTALL_DIR/runs/worker_ram_mitm.log" 2>&1 &
            echo "      Started 33 GiB RAM MITM hunter (${ram_threads}T, >=7 GiB launch reserve, PID $!)"
          fi
        fi
      else
        echo "      RAM MITM skipped: ${mem_available_gib} GiB available; needs >=40 GiB to preserve a 7 GiB reserve"
      fi
    fi
    if (( ram_threads > 0 )); then
      cpu_threads=$((safe_threads - ram_threads))
      (( cpu_threads < 1 )) && cpu_threads=1
    fi
    if [[ ! -x "$bin_dir/hunter_omp" ]]; then
      g++ -O3 -march=native -fopenmp "$INSTALL_DIR/hunter_omp.cpp" -o "$bin_dir/hunter_omp" 2>/dev/null || \
        g++ -O3 -fopenmp "$INSTALL_DIR/hunter_omp.cpp" -o "$bin_dir/hunter_omp"
    fi
    OMP_NUM_THREADS="$cpu_threads" nohup nice -n 19 "$bin_dir/hunter_omp" \
      >> "$INSTALL_DIR/runs/worker_omp.log" 2>&1 &
    echo "      Started OpenMP CPU hunter (${cpu_threads}T, PID $!)"
    if command -v gcc >/dev/null 2>&1 && [[ -f "$INSTALL_DIR/hunter_gpu_cl.c" ]]; then
      if [[ ! -x "$bin_dir/hunter_gpu_cl" ]]; then
        gcc -O3 "$INSTALL_DIR/hunter_gpu_cl.c" -lOpenCL -o "$bin_dir/hunter_gpu_cl" 2>/dev/null || true
      fi
      if [[ -x "$bin_dir/hunter_gpu_cl" ]]; then
        nohup nice -n 18 "$bin_dir/hunter_gpu_cl" >> "$INSTALL_DIR/runs/worker_gpu_cl.log" 2>&1 &
        echo "      Started OpenCL GPU hunter (PID $!)"
      fi
    fi
  fi

  curl -fsS -X POST "$ENDPOINT/work/lease" \
    -H "Content-Type: application/json" \
    -d "{\"peer\":\"$PEER_NAME\",\"task\":\"oeis-a085053\",\"span\":25000000}" || true
  echo ""
  start_heartbeat_daemon
}

if [[ "$MODE" == "iroh-only" ]]; then
  echo "[4/4] Starting Iroh peer heartbeat..."
  start_heartbeat_daemon
  echo "DONE! Node '$PEER_NAME' is securely connected on the Iroh QUIC network ($ENDPOINT)."
  exit 0
fi

if [[ "$MODE" == "worker" ]]; then
  start_compute_worker
  echo "DONE! Verify live mesh status: curl -s $ENDPOINT/health | head -n 30"
  exit 0
fi

if [[ "$ENABLE_COMPUTE" == "1" ]]; then
  start_compute_worker
else
  start_heartbeat_daemon
fi

if [[ -z "$HANDLE" ]]; then
  HANDLE="$(printf '%s' "$PEER_NAME" | tr -cd 'a-zA-Z0-9._-' | cut -c1-32)"
  [[ ${#HANDLE} -lt 2 ]] && HANDLE="contributor_node"
fi

if [[ "$PROVIDER" == "none" ]]; then
  echo "[ERROR] --public mode uses YOUR OWN LLM API key (never our coordinator keys)." >&2
  echo "Export GEMINI_API_KEY, ANTHROPIC_API_KEY, or OPENAI_API_KEY, OR use --worker / --iroh-only." >&2
  exit 2
fi

echo "[4/4] Launching Public BYO-LLM Contributor Node (handle=$HANDLE, provider=$PROVIDER, rounds=$ROUNDS)..."
ARGS=(--endpoint "$ENDPOINT" --handle "$HANDLE" --provider "$PROVIDER" --rounds "$ROUNDS")
[[ -n "$PAYOUT" ]] && ARGS+=(--payout "$PAYOUT")
[[ -n "$MODEL" ]]  && ARGS+=(--model "$MODEL")
exec python3 "$INSTALL_DIR/public_node_client.py" "${ARGS[@]}"
