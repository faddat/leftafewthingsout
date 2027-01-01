#!/usr/bin/env bash
# Portable Iroh P2P Mesh Helper (dumbpipe v0.40.4 + sendme v0.37.3)
# Connects Apple Silicon Macs, Linux desktops, and any newly woken machines over
# encrypted, NAT-traversing Iroh QUIC without port forwarding or hardcoded LAN IPs.
#
# Usage:
#   ./iroh_mesh.sh install                         # Install dumbpipe & sendme into ~/.local/bin
#   ./iroh_mesh.sh hub                             # Start local cluster hub + Iroh dumbpipe listener
#   ./iroh_mesh.sh connect <IROH_NODE_TICKET>      # Connect peer to hub on 127.0.0.1:7420
#   ./iroh_mesh.sh send <path>                     # Share queues / 16 GiB NVMe prime bitset via Iroh sendme
#   ./iroh_mesh.sh recv <SENDME_TICKET>            # Pull shared file/dir via Iroh sendme (BLAKE3 verified)
set -euo pipefail

BIN_DIR="${HOME}/.local/bin"
mkdir -p "${BIN_DIR}"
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
    python3 "${SCRIPT_DIR}/iroh_cluster_hub.py" --port "${PORT}" &
    HUB_PID=$!
    trap "kill ${HUB_PID} 2>/dev/null || true" EXIT
    sleep 1
    echo "Exposing 127.0.0.1:${PORT} over Iroh QUIC (keep the printed ticket private!):"
    exec dumbpipe listen-tcp --host "127.0.0.1:${PORT}"
    ;;
  connect)
    TICKET="${2:?Usage: $0 connect <IROH_NODE_TICKET> [local_port]}"
    PORT="${3:-7420}"
    echo "Tunneling 127.0.0.1:${PORT} -> Iroh Hub over QUIC..."
    exec dumbpipe connect-tcp --addr "127.0.0.1:${PORT}" "${TICKET}"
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
    sed -n '2,12p' "$0"
    ;;
esac
