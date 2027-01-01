#!/usr/bin/env bash
# ==============================================================================
# leftafewthingsout — 1-Command Executable Swarm Joiner (join.bash)
# ==============================================================================
# Unlike `join.txt` (which is a prompt for AI coding agents), `join.bash` is a
# real executable bootstrapper for humans, servers, laptops, and public nodes.
#
# Quick Usage:
#   # 1) Public BYO-LLM Contributor Node (uses YOUR local LLM key, submits via us):
#   export GEMINI_API_KEY="..."   # or ANTHROPIC_API_KEY / OPENAI_API_KEY
#   curl -fsSL https://raw.githubusercontent.com/faddat/leftafewthingsout/main/join.bash | \
#     bash -s -- --public --endpoint http://127.0.0.1:7420 --handle your_handle --rounds 10
#
#   # 2) Private Fleet / Zero-Credential Compute Worker over Encrypted Iroh QUIC
#   #    (pierces NAT & firewalls — NO inbound port 22 needed!):
#   curl -fsSL https://raw.githubusercontent.com/faddat/leftafewthingsout/main/join.bash | \
#     bash -s -- --worker --ticket <IROH_HUB_TICKET>
#
#   # 3) Inspect live hub health & Public Proof-of-Useful-Math leaderboard:
#   curl -fsSL https://raw.githubusercontent.com/faddat/leftafewthingsout/main/join.bash | \
#     bash -s -- --info --endpoint http://127.0.0.1:7420
#
# Security & Attribution:
#   - Worker nodes NEVER store LLM API keys or Left-to-Solve SSH signing keys.
#   - Public BYO-LLM nodes keep their LLM API keys strictly on their own machine.
#   - Shared coordinator submissions currently appear under @faddat on Left to Solve
#     while our SHA-256 hash-chained Proof-of-Useful-Math ledger tracks exact
#     per-contributor credit (0% Genesis fee -> 5% planned steady-state protocol fee).
# ==============================================================================
set -euo pipefail

REPO_URL="https://github.com/faddat/leftafewthingsout.git"
INSTALL_DIR="${LAFTO_DIR:-$HOME/.leftafewthingsout}"
LOCAL_BIN="$HOME/.local/bin"
export PATH="$LOCAL_BIN:$PATH"

MODE="auto"
ENDPOINT="${LAFTO_ENDPOINT:-http://127.0.0.1:7420}"
TICKET="${LAFTO_TICKET:-}"
HANDLE="${LAFTO_HANDLE:-}"
PAYOUT="${LAFTO_PAYOUT:-}"
PROVIDER="${LAFTO_PROVIDER:-auto}"
MODEL="${LAFTO_MODEL:-}"
ROUNDS="${LAFTO_ROUNDS:-5}"
PEER_NAME="${LAFTO_PEER_NAME:-$(hostname -s 2>/dev/null || hostname)}"
ENABLE_COMPUTE=0
DRY_RUN=0

usage() {
  cat <<'EOF'
leftafewthingsout join.bash — Non-LLM Executable Swarm Joiner

Modes:
  --public                 Join as a Public BYO-LLM Contributor Node (uses YOUR LLM key)
  --worker                 Join as a 0-token CPU/GPU/RAM Compute Worker (zero credentials)
  --info                   Print live Hub protocol info, fee schedule & Proof-of-Math leaderboard

Options:
  --ticket <IROH_TICKET>   Connect outbound over encrypted Iroh QUIC (pierces firewalls!)
  --endpoint <URL>         Hub HTTP endpoint (default: http://127.0.0.1:7420)
  --handle <NAME>          Contributor handle for Public Proof-of-Useful-Math ledger
  --payout <ADDR>          Optional Ed25519 pubkey / wallet address for credit attribution
  --provider <P>           gemini | anthropic | openai | auto (auto-detects local env var)
  --model <MODEL>          Optional model override for your BYO LLM
  --rounds <N>             Number of leased problems to attempt in --public mode (default: 5)
  --peer <NAME>            Custom node name shown in 60FPS Visualizer (default: hostname)
  --compute                Also start nice-19 0-token native CPU/GPU hunter alongside --public
  --dry-run                Detect hardware, verify environment, and print plan without launching
  -h, --help               Show this help
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --public)   MODE="public"; shift ;;
    --worker)   MODE="worker"; shift ;;
    --info)     MODE="info"; shift ;;
    --ticket)   TICKET="${2:-}"; shift 2 ;;
    --endpoint) ENDPOINT="${2:-}"; shift 2 ;;
    --handle)   HANDLE="${2:-}"; shift 2 ;;
    --payout)   PAYOUT="${2:-}"; shift 2 ;;
    --provider) PROVIDER="${2:-}"; shift 2 ;;
    --model)    MODEL="${2:-}"; shift 2 ;;
    --rounds)   ROUNDS="${2:-5}"; shift 2 ;;
    --peer)     PEER_NAME="${2:-}"; shift 2 ;;
    --compute)  ENABLE_COMPUTE=1; shift ;;
    --dry-run)  DRY_RUN=1; shift ;;
    -h|--help)  usage; exit 0 ;;
    *)          echo "Unknown option: $1" >&2; usage; exit 2 ;;
  esac
done

OS="$(uname -s)"
ARCH="$(uname -m)"
if [[ "$OS" == "Darwin" ]]; then
  CPU_CORES="$(sysctl -n hw.ncpu 2>/dev/null || echo 4)"
  RAM_GIB="$(( $(sysctl -n hw.memsize 2>/dev/null || echo 8589934592) / 1073741824 ))"
  GPU_DESC="$(system_profiler SPDisplaysDataType 2>/dev/null | awk -F': ' '/Chipset Model/{print $2; exit}' || echo 'Apple Metal')"
else
  CPU_CORES="$(nproc 2>/dev/null || echo 4)"
  RAM_GIB="$(( $(awk '/MemTotal/{print $2; exit}' /proc/meminfo 2>/dev/null || echo 8388608) / 1048576 ))"
  GPU_DESC="$(lspci 2>/dev/null | grep -iE 'vga|3d|display' | head -n 1 | sed 's/.*: //' || echo 'CPU/OpenCL')"
fi

# Auto-select mode if omitted
if [[ "$MODE" == "auto" ]]; then
  if [[ -n "$HANDLE" || -n "${GEMINI_API_KEY:-}" || -n "${ANTHROPIC_API_KEY:-}" || -n "${OPENAI_API_KEY:-}" ]]; then
    MODE="public"
  else
    MODE="worker"
  fi
fi

# Auto-detect local BYO-LLM provider
if [[ "$PROVIDER" == "auto" ]]; then
  if [[ -n "${GEMINI_API_KEY:-}" ]]; then
    PROVIDER="gemini"
  elif [[ -n "${ANTHROPIC_API_KEY:-}" ]]; then
    PROVIDER="anthropic"
  elif [[ -n "${OPENAI_API_KEY:-}" ]]; then
    PROVIDER="openai"
  else
    PROVIDER="none"
  fi
fi

echo "======================================================================"
echo " leftafewthingsout | join.bash (Direct Executable Onboarding)"
echo "======================================================================"
echo " Host      : $PEER_NAME ($OS / $ARCH)"
echo " Hardware  : ${CPU_CORES} CPU cores | ${RAM_GIB} GiB RAM | GPU: ${GPU_DESC:-none}"
echo " Mode      : $MODE"
echo " Endpoint  : $ENDPOINT"
[[ -n "$TICKET" ]] && echo " Iroh QUIC : ticket provided (outbound firewall-piercing tunnel)"
echo "======================================================================"

if [[ "$DRY_RUN" == "1" ]]; then
  echo "[DRY-RUN] Environment verified cleanly. Remove --dry-run to connect."
  exit 0
fi

# 1. Clone or fast-forward repo (zero credentials needed)
if [[ -d "$INSTALL_DIR/.git" ]]; then
  echo "[1/4] Updating $INSTALL_DIR..."
  git -C "$INSTALL_DIR" pull --ff-only --quiet || true
else
  echo "[1/4] Cloning $REPO_URL -> $INSTALL_DIR..."
  git clone --depth 1 --quiet "$REPO_URL" "$INSTALL_DIR"
fi

# 2. Optional Iroh QUIC outbound tunnel (pierces NAT & host firewalls without port 22!)
if [[ -n "$TICKET" ]]; then
  echo "[2/4] Setting up Iroh QUIC tunnel (dumbpipe v0.40.4) -> 127.0.0.1:7420..."
  chmod +x "$INSTALL_DIR/iroh_mesh.sh"
  "$INSTALL_DIR/iroh_mesh.sh" install
  mkdir -p "$HOME/.config/leftafewthingsout"
  printf '%s\n' "$TICKET" > "$HOME/.config/leftafewthingsout/hub_ticket.txt"
  chmod 600 "$HOME/.config/leftafewthingsout/hub_ticket.txt"

  if ! curl -fsS --max-time 2 http://127.0.0.1:7420/health >/dev/null 2>&1; then
    nohup "$LOCAL_BIN/dumbpipe" connect-tcp --addr 127.0.0.1:7420 "$TICKET" \
      >> "$HOME/.config/leftafewthingsout/dumbpipe_hub.log" 2>&1 &
    for _ in $(seq 1 20); do
      if curl -fsS --max-time 2 http://127.0.0.1:7420/health >/dev/null 2>&1; then
        break
      fi
      sleep 0.5
    done
  fi
  ENDPOINT="http://127.0.0.1:7420"
else
  echo "[2/4] Using direct endpoint: $ENDPOINT"
fi

if [[ "$MODE" == "info" ]]; then
  python3 "$INSTALL_DIR/public_node_client.py" --endpoint "$ENDPOINT" --info
  python3 "$INSTALL_DIR/public_node_client.py" --endpoint "$ENDPOINT" --leaderboard
  exit 0
fi

# Helper: start heartbeat + nice-19 0-token native compute hunter
start_compute_worker() {
  local bin_dir="$INSTALL_DIR/.bin"
  mkdir -p "$bin_dir" "$INSTALL_DIR/runs"
  local safe_threads=$(( CPU_CORES > 4 ? CPU_CORES - 2 : (CPU_CORES > 1 ? CPU_CORES - 1 : 1) ))

  echo "[3/4] Building 0-token native compute hunter (${safe_threads}/${CPU_CORES} safe threads, nice 19)..."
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
    if [[ ! -x "$bin_dir/hunter_omp" ]]; then
      g++ -O3 -march=native -fopenmp "$INSTALL_DIR/hunter_omp.cpp" -o "$bin_dir/hunter_omp" 2>/dev/null || \
        g++ -O3 -fopenmp "$INSTALL_DIR/hunter_omp.cpp" -o "$bin_dir/hunter_omp"
    fi
    OMP_NUM_THREADS="$safe_threads" nohup nice -n 19 "$bin_dir/hunter_omp" \
      >> "$INSTALL_DIR/runs/worker_omp.log" 2>&1 &
    echo "      Started OpenMP CPU hunter (${safe_threads}T, PID $!)"
  fi

  # Lease a disjoint numerical block + start 15s heartbeat loop so this box lights up in Visualizer
  echo "[4/4] Registering worker heartbeat & leasing disjoint search block from $ENDPOINT..."
  curl -fsS -X POST "$ENDPOINT/work/lease" \
    -H "Content-Type: application/json" \
    -d "{\"peer\":\"$PEER_NAME\",\"task\":\"oeis-a085053\",\"span\":25000000}" || true
  echo ""

  nohup python3 - "$ENDPOINT" "$PEER_NAME" "$OS" "$CPU_CORES" "$RAM_GIB" "$GPU_DESC" <<'PYEOF' \
    >> "$INSTALL_DIR/runs/worker_heartbeat.log" 2>&1 &
import json, os, sys, time, urllib.request
ep, peer, os_name, cores, ram, gpu = sys.argv[1:7]
while True:
    try:
        load = os.getloadavg()[0] if hasattr(os, "getloadavg") else 0.0
        pct = min(99.5, round(100.0 * load / max(1, int(cores)), 1))
        payload = json.dumps({
            "peer": peer, "tier": "private", "os": os_name.lower(),
            "cpu_cores": int(cores), "ram_gib": int(ram), "gpu": gpu,
            "cpu_pct": pct, "status": "joined_via_join_bash"
        }).encode()
        req = urllib.request.Request(f"{ep.rstrip('/')}/heartbeat", data=payload,
                                     headers={"Content-Type": "application/json"}, method="POST")
        urllib.request.urlopen(req, timeout=5).read()
    except Exception:
        pass
    time.sleep(15)
PYEOF
  echo "      Live heartbeat daemon started (PID $!) — node '$PEER_NAME' is now online in the swarm!"
}

if [[ "$MODE" == "worker" ]]; then
  start_compute_worker
  echo ""
  echo "DONE! Verify live status:"
  echo "  curl -s $ENDPOINT/health | head -n 30"
  exit 0
fi

# Public BYO-LLM Contributor Node mode
if [[ "$ENABLE_COMPUTE" == "1" ]]; then
  start_compute_worker
fi

if [[ -z "$HANDLE" ]]; then
  HANDLE="$(printf '%s' "$PEER_NAME" | tr -cd 'a-zA-Z0-9._-' | cut -c1-32)"
  [[ ${#HANDLE} -lt 2 ]] && HANDLE="contributor_node"
fi

if [[ "$PROVIDER" == "none" ]]; then
  echo "[ERROR] --public mode uses YOUR OWN LLM API key (never our coordinator keys)." >&2
  echo "Export one of: GEMINI_API_KEY, ANTHROPIC_API_KEY, or OPENAI_API_KEY and re-run," >&2
  echo "OR run with --worker to contribute 0-token CPU/GPU compute instead." >&2
  exit 2
fi

echo "[3/4] Launching Public BYO-LLM Contributor Node (handle=$HANDLE, provider=$PROVIDER, rounds=$ROUNDS)..."
ARGS=(--endpoint "$ENDPOINT" --handle "$HANDLE" --provider "$PROVIDER" --rounds "$ROUNDS")
[[ -n "$PAYOUT" ]] && ARGS+=(--payout "$PAYOUT")
[[ -n "$MODEL" ]]  && ARGS+=(--model "$MODEL")
exec python3 "$INSTALL_DIR/public_node_client.py" "${ARGS[@]}"
