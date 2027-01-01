#!/usr/bin/env bash
# Portable Iroh P2P Mesh Helper v2 (dumbpipe v0.40.4 + sendme v0.37.3)
# Features persistent IROH_SECRET identity so your Hub Node Ticket NEVER changes across restarts!
#
# Security Boundary:
#   Worker nodes connected via Iroh hold ZERO LLM API keys or Left-to-Solve SSH submission keys.
#   Only the primary coordinator signs & submits proofs to lefttosolve.com/api/submit.
#
# Usage:
#   ./iroh_mesh.sh install                         # Install dumbpipe & sendme into ~/.local/bin
#   ./iroh_mesh.sh hub [port]                      # Start persistent-identity cluster hub + Iroh QUIC listener
#   ./iroh_mesh.sh connect <IROH_NODE_TICKET>      # Connect peer to hub on 127.0.0.1:7420 (auto-reconnect loop)
#   ./iroh_mesh.sh send <path>                     # Share queues / 16 GiB NVMe prime bitset via Iroh sendme
#   ./iroh_mesh.sh recv <SENDME_TICKET>            # Pull shared file/dir via Iroh sendme (BLAKE3 verified)
set -euo pipefail

BIN_DIR="${HOME}/.local/bin"
CFG_DIR="${HOME}/.config/leftafewthingsout"
mkdir -p "${BIN_DIR}" "${CFG_DIR}"
chmod 700 "${CFG_DIR}"
export PATH="${BIN_DIR}:${PATH}"

cmd="${1:-help}"
case "${cmd}" in
  install)
    os="$(uname -s | tr '[:upper:]' '[:lower:]')"
    arch="$(uname -m)"
    case "${arch}" in
      arm64|aarch64) arch="aarch64" ;;
      x86_64|amd64)  arch="x86_64" ;;
      *) echo "Unsupported arch: ${arch}" >&2; exit 1 ;;
    esac
    echo "Installing Iroh dumbpipe v0.40.4 & sendme v0.37.3 for ${os}-${arch}..."
    curl -fsSL "https://github.com/n0-computer/dumbpipe/releases/download/v0.40.4/dumbpipe-v0.40.4-${os}-${arch}.tar.gz" | tar -xz -C "${BIN_DIR}"
    curl -fsSL "https://github.com/n0-computer/sendme/releases/download/v0.37.3/sendme-v0.37.3-${os}-${arch}.tar.gz" | tar -xz -C "${BIN_DIR}"
    dumbpipe --version
    sendme --version
    ;;
  hub)
    PORT="${2:-7420}"
    SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
    KEY_FILE="${CFG_DIR}/hub_iroh_secret.key"
    if [ ! -s "${KEY_FILE}" ]; then
      # Generate persistent 32-byte hex secret for stable Iroh EndpointId across restarts
      python3 -c 'import secrets; print(secrets.token_hex(32))' > "${KEY_FILE}"
      chmod 600 "${KEY_FILE}"
    fi
    export IROH_SECRET="$(cat "${KEY_FILE}")"
    python3 "${SCRIPT_DIR}/iroh_cluster_hub.py" --port "${PORT}" &
    HUB_PID=$!
    trap "kill ${HUB_PID} 2>/dev/null || true" EXIT
    sleep 1
    echo "Exposing 127.0.0.1:${PORT} over persistent-identity Iroh QUIC (keep ticket private!):"
    exec dumbpipe listen-tcp --host "127.0.0.1:${PORT}"
    ;;
  connect)
    TICKET="${2:?Usage: $0 connect <IROH_NODE_TICKET> [local_port]}"
    PORT="${3:-7420}"
    echo "Tunneling 127.0.0.1:${PORT} -> Iroh Hub over QUIC (with automatic reconnect)..."
    while true; do
      dumbpipe connect-tcp --addr "127.0.0.1:${PORT}" "${TICKET}" || true
      echo "[iroh_mesh] Tunnel dropped; reconnecting in 3s..." >&2
      sleep 3
    done
    ;;
  send)
    TARGET="${2:?Usage: $0 send <file_or_dir>}"
    exec sendme send "${TARGET}"
    ;;
  recv)
    TICKET="${2:?Usage: $0 recv <SENDME_TICKET>}"
    exec sendme receive "${TICKET}"
    ;;
  *)
    sed -n '2,15p' "$0"
    ;;
esac
