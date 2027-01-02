#!/usr/bin/env bash
# Cross-machine A085053 benchmark runner (Bash 3.2+ compatible).
# Runs lts-worker bench --json (1-thread and all-threads) and lts-gpu bench
# (when a GPU backend is available) on the exact same A085053 workload and
# aggregates host metadata + results into a single JSON document.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

START="100000000001"
COUNT="65536"
K_MAX="512"
OUT_FILE=""
DRY_RUN=0
SKIP_GPU=0
WORKER_BIN="${LTS_WORKER_BIN:-}"
GPU_BIN="${LTS_GPU_BIN:-}"

usage() {
  cat <<'EOF'
Usage: benchmarks/run_bench.sh [OPTIONS]

Run the shared OEIS A085053 benchmark across CPU (1-thread, all-threads) and
GPU (when available) and emit a unified cross-machine JSON report.

Options:
  --start <N>        Range start integer (default: 100000000001)
  --count <N>        Number of integers to screen (default: 65536)
  --k-max <N>        Maximum odd k bound (default: 512)
  --out <PATH>       Write JSON report to PATH instead of stdout
  --dry-run          Print planned JSON report and commands without running
  --no-gpu           Skip GPU benchmark even if a GPU binary/device is present
  --worker-bin <P>   Explicit path to lts-worker binary (or LTS_WORKER_BIN)
  --gpu-bin <P>      Explicit path to lts-gpu binary (or LTS_GPU_BIN)
  -h, --help         Show this help message
EOF
}

is_uint() {
  case "$1" in
    ""|*[!0-9]*) return 1 ;;
    *) return 0 ;;
  esac
}

require_value() {
  if [ "$#" -lt 2 ] || [ -z "$2" ]; then
    printf 'error: %s requires a value\n' "$1" >&2
    exit 2
  fi
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --start)
      require_value "$@"
      START="$2"
      shift 2
      ;;
    --start=*)
      START="${1#*=}"
      shift
      ;;
    --count)
      require_value "$@"
      COUNT="$2"
      shift 2
      ;;
    --count=*)
      COUNT="${1#*=}"
      shift
      ;;
    --k-max|--k_max)
      require_value "$@"
      K_MAX="$2"
      shift 2
      ;;
    --k-max=*|--k_max=*)
      K_MAX="${1#*=}"
      shift
      ;;
    --out)
      require_value "$@"
      OUT_FILE="$2"
      shift 2
      ;;
    --out=*)
      OUT_FILE="${1#*=}"
      shift
      ;;
    --worker-bin)
      require_value "$@"
      WORKER_BIN="$2"
      shift 2
      ;;
    --worker-bin=*)
      WORKER_BIN="${1#*=}"
      shift
      ;;
    --gpu-bin)
      require_value "$@"
      GPU_BIN="$2"
      shift 2
      ;;
    --gpu-bin=*)
      GPU_BIN="${1#*=}"
      shift
      ;;
    --dry-run)
      DRY_RUN=1
      shift
      ;;
    --no-gpu)
      SKIP_GPU=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      printf 'error: unknown argument: %s\n' "$1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

if ! is_uint "$START"; then
  printf 'error: --start must be a non-negative integer (got: %s)\n' "$START" >&2
  exit 2
fi
if ! is_uint "$COUNT"; then
  printf 'error: --count must be a non-negative integer (got: %s)\n' "$COUNT" >&2
  exit 2
fi
if ! is_uint "$K_MAX"; then
  printf 'error: --k-max must be a non-negative integer (got: %s)\n' "$K_MAX" >&2
  exit 2
fi

detect_os() {
  uname -s 2>/dev/null | tr '[:upper:]' '[:lower:]' || printf 'unknown\n'
}

detect_arch() {
  uname -m 2>/dev/null || printf 'unknown\n'
}

detect_cpus() {
  local n=""
  if command -v nproc >/dev/null 2>&1; then
    n="$(nproc 2>/dev/null || true)"
  elif command -v sysctl >/dev/null 2>&1; then
    n="$(sysctl -n hw.ncpu 2>/dev/null || true)"
  elif command -v getconf >/dev/null 2>&1; then
    n="$(getconf _NPROCESSORS_ONLN 2>/dev/null || true)"
  fi
  if is_uint "$n" && [ "$n" -gt 0 ]; then
    printf '%s\n' "$n"
  else
    printf '1\n'
  fi
}

detect_git_sha() {
  if command -v git >/dev/null 2>&1 && git -C "$REPO_ROOT" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
    git -C "$REPO_ROOT" rev-parse HEAD 2>/dev/null || printf 'unknown\n'
  else
    printf 'unknown\n'
  fi
}

detect_timestamp_utc() {
  date -u +"%Y-%m-%dT%H:%M:%SZ"
}

display_path() {
  local p="$1"
  case "$p" in
    "${REPO_ROOT}/"*)
      printf './%s' "${p#${REPO_ROOT}/}"
      ;;
    *)
      printf '%s' "$p"
      ;;
  esac
}

# Resolve binary mode: prints "bin:<path>", "cargo:<package>", or "missing"
resolve_tool() {
  local explicit="$1"
  local bin_name="$2"
  local pkg_name="$3"

  if [ -n "$explicit" ]; then
    if [ -x "$explicit" ]; then
      printf 'bin:%s\n' "$explicit"
      return 0
    fi
    printf 'error: specified binary is not executable: %s\n' "$explicit" >&2
    exit 2
  fi

  if [ -x "${REPO_ROOT}/target/release/${bin_name}" ]; then
    printf 'bin:%s\n' "${REPO_ROOT}/target/release/${bin_name}"
    return 0
  fi

  local on_path=""
  on_path="$(command -v "$bin_name" 2>/dev/null || true)"
  if [ -n "$on_path" ] && [ -x "$on_path" ]; then
    printf 'bin:%s\n' "$on_path"
    return 0
  fi

  if [ -x "${REPO_ROOT}/target/debug/${bin_name}" ]; then
    printf 'bin:%s\n' "${REPO_ROOT}/target/debug/${bin_name}"
    return 0
  fi

  if command -v cargo >/dev/null 2>&1; then
    printf 'cargo:%s\n' "$pkg_name"
    return 0
  fi

  printf 'missing\n'
}

format_tool_cmd() {
  local resolved="$1"
  shift
  case "$resolved" in
    bin:*)
      local p="${resolved#bin:}"
      printf '%s %s' "$(display_path "$p")" "$*"
      ;;
    cargo:*)
      local pkg="${resolved#cargo:}"
      printf 'cargo run --release --quiet -p %s -- %s' "$pkg" "$*"
      ;;
    *)
      printf ''
      ;;
  esac
}

run_resolved_tool() {
  local resolved="$1"
  shift
  case "$resolved" in
    bin:*)
      local p="${resolved#bin:}"
      "$p" "$@"
      ;;
    cargo:*)
      local pkg="${resolved#cargo:}"
      cargo run --release --quiet --manifest-path "${REPO_ROOT}/Cargo.toml" -p "$pkg" -- "$@"
      ;;
    *)
      return 127
      ;;
  esac
}

HOST_OS="$(detect_os)"
HOST_ARCH="$(detect_arch)"
HOST_CPUS="$(detect_cpus)"
HOST_GIT_SHA="$(detect_git_sha)"
TIMESTAMP_UTC="$(detect_timestamp_utc)"

WORKER_RESOLVED="$(resolve_tool "$WORKER_BIN" "lts-worker" "lts-worker")"
GPU_RESOLVED="$(resolve_tool "$GPU_BIN" "lts-gpu" "lts-gpu")"

CMD_CPU_1T="$(format_tool_cmd "$WORKER_RESOLVED" "bench --json --threads 1 --start ${START} --count ${COUNT} --k-max ${K_MAX}")"
CMD_CPU_ALL="$(format_tool_cmd "$WORKER_RESOLVED" "bench --json --threads ${HOST_CPUS} --start ${START} --count ${COUNT} --k-max ${K_MAX}")"
if [ "$SKIP_GPU" -eq 1 ]; then
  CMD_GPU=""
else
  CMD_GPU="$(format_tool_cmd "$GPU_RESOLVED" "bench ${START} ${COUNT} ${K_MAX}")"
fi

TMP_DIR=""
cleanup() {
  if [ -n "$TMP_DIR" ] && [ -d "$TMP_DIR" ]; then
    rm -rf "$TMP_DIR"
  fi
}
trap cleanup EXIT

TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/lafto-bench.XXXXXX")"
CPU_1T_OUT="${TMP_DIR}/cpu_1t.json"
CPU_1T_ERR="${TMP_DIR}/cpu_1t.err"
CPU_ALL_OUT="${TMP_DIR}/cpu_all.json"
CPU_ALL_ERR="${TMP_DIR}/cpu_all.err"
GPU_OUT="${TMP_DIR}/gpu.json"
GPU_ERR="${TMP_DIR}/gpu.err"

CPU_1T_STATUS="dry_run"
CPU_ALL_STATUS="dry_run"
GPU_STATUS="dry_run"
GPU_REASON=""

if [ "$SKIP_GPU" -eq 1 ]; then
  GPU_STATUS="skipped"
  GPU_REASON="disabled via --no-gpu"
fi

if [ "$DRY_RUN" -eq 0 ]; then
  if [ "$WORKER_RESOLVED" = "missing" ]; then
    printf 'error: lts-worker binary not found and cargo is unavailable\n' >&2
    exit 1
  fi

  printf '[bench] running CPU 1-thread: %s\n' "$CMD_CPU_1T" >&2
  if run_resolved_tool "$WORKER_RESOLVED" bench --json --threads 1 --start "$START" --count "$COUNT" --k-max "$K_MAX" >"$CPU_1T_OUT" 2>"$CPU_1T_ERR"; then
    CPU_1T_STATUS="ok"
  else
    printf 'error: CPU 1-thread benchmark failed:\n' >&2
    cat "$CPU_1T_ERR" >&2
    exit 1
  fi

  printf '[bench] running CPU %s-thread: %s\n' "$HOST_CPUS" "$CMD_CPU_ALL" >&2
  if run_resolved_tool "$WORKER_RESOLVED" bench --json --threads "$HOST_CPUS" --start "$START" --count "$COUNT" --k-max "$K_MAX" >"$CPU_ALL_OUT" 2>"$CPU_ALL_ERR"; then
    CPU_ALL_STATUS="ok"
  else
    printf 'error: CPU all-threads benchmark failed:\n' >&2
    cat "$CPU_ALL_ERR" >&2
    exit 1
  fi

  if [ "$SKIP_GPU" -eq 0 ]; then
    if [ "$GPU_RESOLVED" = "missing" ]; then
      GPU_STATUS="unavailable"
      GPU_REASON="lts-gpu binary not found and cargo is unavailable"
      printf '[bench] skipping GPU: %s\n' "$GPU_REASON" >&2
    else
      printf '[bench] running GPU: %s\n' "$CMD_GPU" >&2
      if run_resolved_tool "$GPU_RESOLVED" bench "$START" "$COUNT" "$K_MAX" >"$GPU_OUT" 2>"$GPU_ERR"; then
        GPU_STATUS="ok"
      else
        GPU_STATUS="unavailable"
        GPU_REASON="$(tr '\r\n' '  ' <"$GPU_ERR" | sed 's/  */ /g; s/^ //; s/ $//' | cut -c1-240)"
        if [ -z "$GPU_REASON" ]; then
          GPU_REASON="lts-gpu bench exited with non-zero status"
        fi
        printf '[bench] GPU benchmark unavailable: %s\n' "$GPU_REASON" >&2
      fi
    fi
  fi
fi

json_escape() {
  local s="$1"
  s="${s//\\/\\\\}"
  s="${s//\"/\\\"}"
  s="${s//$'\t'/\\t}"
  s="${s//$'\r'/\\r}"
  s="${s//$'\n'/\\n}"
  printf '%s' "$s"
}

emit_json_python() {
  HOST_OS="$HOST_OS" \
  HOST_ARCH="$HOST_ARCH" \
  HOST_CPUS="$HOST_CPUS" \
  HOST_GIT_SHA="$HOST_GIT_SHA" \
  TIMESTAMP_UTC="$TIMESTAMP_UTC" \
  START="$START" \
  COUNT="$COUNT" \
  K_MAX="$K_MAX" \
  DRY_RUN="$DRY_RUN" \
  CMD_CPU_1T="$CMD_CPU_1T" \
  CMD_CPU_ALL="$CMD_CPU_ALL" \
  CMD_GPU="$CMD_GPU" \
  CPU_1T_STATUS="$CPU_1T_STATUS" \
  CPU_ALL_STATUS="$CPU_ALL_STATUS" \
  GPU_STATUS="$GPU_STATUS" \
  GPU_REASON="$GPU_REASON" \
  CPU_1T_OUT="$CPU_1T_OUT" \
  CPU_ALL_OUT="$CPU_ALL_OUT" \
  GPU_OUT="$GPU_OUT" \
  python3 - <<'PY'
import json
import os
import sys

def load_result(status, path, reason=""):
    if status == "ok":
        with open(path, "r", encoding="utf-8") as fh:
            data = json.load(fh)
        if not isinstance(data, dict):
            raise ValueError(f"Expected JSON object in {path}")
        out = {"status": "ok"}
        out.update(data)
        return out
    out = {"status": status}
    if reason:
        out["reason"] = reason
    return out

dry_run = os.environ["DRY_RUN"] == "1"
cpu_1t = load_result(os.environ["CPU_1T_STATUS"], os.environ["CPU_1T_OUT"])
cpu_all = load_result(os.environ["CPU_ALL_STATUS"], os.environ["CPU_ALL_OUT"])
gpu = load_result(os.environ["GPU_STATUS"], os.environ["GPU_OUT"], os.environ["GPU_REASON"])

cpu_1t_rate = cpu_1t.get("ints_per_sec") if cpu_1t.get("status") == "ok" else None
cpu_all_rate = cpu_all.get("ints_per_sec") if cpu_all.get("status") == "ok" else None
gpu_rate = gpu.get("ints_per_sec") if gpu.get("status") == "ok" else None

cpu_mt_speedup = None
if isinstance(cpu_1t_rate, (int, float)) and isinstance(cpu_all_rate, (int, float)) and cpu_1t_rate > 0:
    cpu_mt_speedup = round(cpu_all_rate / cpu_1t_rate, 4)

gpu_speedup = None
if isinstance(cpu_1t_rate, (int, float)) and isinstance(gpu_rate, (int, float)) and cpu_1t_rate > 0:
    gpu_speedup = round(gpu_rate / cpu_1t_rate, 4)

candidate_counts_match = None
if cpu_1t.get("status") == "ok" and cpu_all.get("status") == "ok":
    c1 = cpu_1t.get("candidates", [])
    cm = cpu_all.get("candidates", [])
    matched = (c1 == cm)
    if gpu.get("status") == "ok":
        gpu_cands = gpu.get("candidates")
        if isinstance(gpu_cands, list):
            matched = matched and (len(c1) == len(gpu_cands))
        elif isinstance(gpu_cands, int):
            matched = matched and (len(c1) == gpu_cands)
        else:
            matched = False
    candidate_counts_match = matched

doc = {
    "schema_version": 1,
    "benchmark": "a085053",
    "dry_run": dry_run,
    "host": {
        "os": os.environ["HOST_OS"],
        "arch": os.environ["HOST_ARCH"],
        "cpus": int(os.environ["HOST_CPUS"]),
        "git_sha": os.environ["HOST_GIT_SHA"],
        "timestamp_utc": os.environ["TIMESTAMP_UTC"],
    },
    "workload": {
        "sequence": "A085053",
        "start": int(os.environ["START"]),
        "count": int(os.environ["COUNT"]),
        "k_max": int(os.environ["K_MAX"]),
    },
    "commands": {
        "cpu_single_thread": os.environ["CMD_CPU_1T"] or None,
        "cpu_all_threads": os.environ["CMD_CPU_ALL"] or None,
        "gpu": os.environ["CMD_GPU"] or None,
    },
    "results": {
        "cpu_single_thread": cpu_1t,
        "cpu_all_threads": cpu_all,
        "gpu": gpu,
    },
    "summary": {
        "cpu_1t_ints_per_sec": cpu_1t_rate,
        "cpu_all_ints_per_sec": cpu_all_rate,
        "gpu_ints_per_sec": gpu_rate,
        "cpu_mt_speedup_vs_1t": cpu_mt_speedup,
        "gpu_speedup_vs_1t": gpu_speedup,
        "candidate_counts_match": candidate_counts_match,
    },
}

json.dump(doc, sys.stdout, indent=2)
sys.stdout.write("\n")
PY
}

emit_json_jq() {
  local dry_json="false"
  if [ "$DRY_RUN" -eq 1 ]; then
    dry_json="true"
  fi

  local cpu1_json='{"status":"dry_run"}'
  local cpum_json='{"status":"dry_run"}'
  local gpu_json

  if [ "$CPU_1T_STATUS" = "ok" ]; then
    cpu1_json="$(jq -c '. + {status: "ok"}' "$CPU_1T_OUT")"
  fi
  if [ "$CPU_ALL_STATUS" = "ok" ]; then
    cpum_json="$(jq -c '. + {status: "ok"}' "$CPU_ALL_OUT")"
  fi
  if [ "$GPU_STATUS" = "ok" ]; then
    gpu_json="$(jq -c '. + {status: "ok"}' "$GPU_OUT")"
  else
    gpu_json="$(jq -nc --arg status "$GPU_STATUS" --arg reason "$GPU_REASON" \
      'if $reason == "" then {status: $status} else {status: $status, reason: $reason} end')"
  fi

  jq -n \
    --argjson dry_run "$dry_json" \
    --arg os "$HOST_OS" \
    --arg arch "$HOST_ARCH" \
    --argjson cpus "$HOST_CPUS" \
    --arg git_sha "$HOST_GIT_SHA" \
    --arg timestamp_utc "$TIMESTAMP_UTC" \
    --argjson start "$START" \
    --argjson count "$COUNT" \
    --argjson k_max "$K_MAX" \
    --arg cmd_cpu_1t "$CMD_CPU_1T" \
    --arg cmd_cpu_all "$CMD_CPU_ALL" \
    --arg cmd_gpu "$CMD_GPU" \
    --argjson cpu_1t "$cpu1_json" \
    --argjson cpu_all "$cpum_json" \
    --argjson gpu "$gpu_json" \
    '
    ($cpu_1t.ints_per_sec // null) as $r1 |
    ($cpu_all.ints_per_sec // null) as $rm |
    ($gpu.ints_per_sec // null) as $rg |
    {
      schema_version: 1,
      benchmark: "a085053",
      dry_run: $dry_run,
      host: {
        os: $os,
        arch: $arch,
        cpus: $cpus,
        git_sha: $git_sha,
        timestamp_utc: $timestamp_utc
      },
      workload: {
        sequence: "A085053",
        start: $start,
        count: $count,
        k_max: $k_max
      },
      commands: {
        cpu_single_thread: (if $cmd_cpu_1t == "" then null else $cmd_cpu_1t end),
        cpu_all_threads: (if $cmd_cpu_all == "" then null else $cmd_cpu_all end),
        gpu: (if $cmd_gpu == "" then null else $cmd_gpu end)
      },
      results: {
        cpu_single_thread: $cpu_1t,
        cpu_all_threads: $cpu_all,
        gpu: $gpu
      },
      summary: {
        cpu_1t_ints_per_sec: $r1,
        cpu_all_ints_per_sec: $rm,
        gpu_ints_per_sec: $rg,
        cpu_mt_speedup_vs_1t: (if ($r1 != null and $rm != null and $r1 > 0) then (($rm / $r1 * 10000 | round) / 10000) else null end),
        gpu_speedup_vs_1t: (if ($r1 != null and $rg != null and $r1 > 0) then (($rg / $r1 * 10000 | round) / 10000) else null end),
        candidate_counts_match: (
          if ($cpu_1t.status == "ok" and $cpu_all.status == "ok") then
            (($cpu_1t.candidates == $cpu_all.candidates) and
              (if $gpu.status == "ok" then
                (if ($gpu.candidates | type) == "array" then (($cpu_1t.candidates | length) == ($gpu.candidates | length))
                 elif ($gpu.candidates | type) == "number" then (($cpu_1t.candidates | length) == $gpu.candidates)
                 else false end)
               else true end))
          else null end
        )
      }
    }'
}

emit_json_fallback() {
  local dry_json="false"
  if [ "$DRY_RUN" -eq 1 ]; then
    dry_json="true"
  fi

  local cmd1_json="null"
  local cmdm_json="null"
  local cmdg_json="null"
  if [ -n "$CMD_CPU_1T" ]; then cmd1_json="\"$(json_escape "$CMD_CPU_1T")\""; fi
  if [ -n "$CMD_CPU_ALL" ]; then cmdm_json="\"$(json_escape "$CMD_CPU_ALL")\""; fi
  if [ -n "$CMD_GPU" ]; then cmdg_json="\"$(json_escape "$CMD_GPU")\""; fi

  local cpu1_json="{\"status\": \"$(json_escape "$CPU_1T_STATUS")\"}"
  local cpum_json="{\"status\": \"$(json_escape "$CPU_ALL_STATUS")\"}"
  local gpu_json
  if [ "$CPU_1T_STATUS" = "ok" ]; then
    cpu1_json="$(cat "$CPU_1T_OUT")"
  fi
  if [ "$CPU_ALL_STATUS" = "ok" ]; then
    cpum_json="$(cat "$CPU_ALL_OUT")"
  fi
  if [ "$GPU_STATUS" = "ok" ]; then
    gpu_json="$(cat "$GPU_OUT")"
  elif [ -n "$GPU_REASON" ]; then
    gpu_json="{\"status\": \"$(json_escape "$GPU_STATUS")\", \"reason\": \"$(json_escape "$GPU_REASON")\"}"
  else
    gpu_json="{\"status\": \"$(json_escape "$GPU_STATUS")\"}"
  fi

  cat <<EOF
{
  "schema_version": 1,
  "benchmark": "a085053",
  "dry_run": ${dry_json},
  "host": {
    "os": "$(json_escape "$HOST_OS")",
    "arch": "$(json_escape "$HOST_ARCH")",
    "cpus": ${HOST_CPUS},
    "git_sha": "$(json_escape "$HOST_GIT_SHA")",
    "timestamp_utc": "$(json_escape "$TIMESTAMP_UTC")"
  },
  "workload": {
    "sequence": "A085053",
    "start": ${START},
    "count": ${COUNT},
    "k_max": ${K_MAX}
  },
  "commands": {
    "cpu_single_thread": ${cmd1_json},
    "cpu_all_threads": ${cmdm_json},
    "gpu": ${cmdg_json}
  },
  "results": {
    "cpu_single_thread": ${cpu1_json},
    "cpu_all_threads": ${cpum_json},
    "gpu": ${gpu_json}
  },
  "summary": {
    "cpu_1t_ints_per_sec": null,
    "cpu_all_ints_per_sec": null,
    "gpu_ints_per_sec": null,
    "cpu_mt_speedup_vs_1t": null,
    "gpu_speedup_vs_1t": null,
    "candidate_counts_match": null
  }
}
EOF
}

emit_json() {
  if command -v python3 >/dev/null 2>&1; then
    emit_json_python
  elif command -v jq >/dev/null 2>&1; then
    emit_json_jq
  else
    emit_json_fallback
  fi
}

if [ -n "$OUT_FILE" ]; then
  OUT_DIR="$(dirname "$OUT_FILE")"
  if [ -n "$OUT_DIR" ] && [ ! -d "$OUT_DIR" ]; then
    mkdir -p "$OUT_DIR"
  fi
  emit_json >"$OUT_FILE"
  printf '[bench] wrote JSON report to %s\n' "$OUT_FILE" >&2
else
  emit_json
fi
