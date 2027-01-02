#!/usr/bin/env bash
# Offline catalog schema, parity, and Lean toolchain pin validation.
# Compatible with Bash 3.2+ (macOS default /bin/bash and Linux bash).

set -euo pipefail

usage() {
    cat <<'EOF'
Usage: scripts/validate_catalog.sh [--help]

Runs offline validation across the LeftAFewThingsOut model catalog, harness
configs, and pinned Lean 4 / Mathlib toolchain revisions:
  1. Verifies configs/lean-toolchain.pins exists and parses cleanly.
  2. Runs offline lts-intake catalog schema & parity tests.
  3. Runs offline locked last-math-core catalog unit tests.
EOF
}

if [ "$#" -gt 0 ]; then
    case "$1" in
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "error: unknown argument: $1" >&2
            usage >&2
            exit 2
            ;;
    esac
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
cd "$REPO_ROOT"

validate_lean_toolchain_pins() {
    local pins_file="$REPO_ROOT/configs/lean-toolchain.pins"
    if [ ! -f "$pins_file" ]; then
        echo "error: missing required file: $pins_file" >&2
        return 1
    fi

    local line_no=0
    local entry_count=0
    local seen_keys=" "
    local re_blank='^[[:space:]]*$'
    local re_comment='^[[:space:]]*#'
    local re_kv='^([A-Z][A-Z0-9_]*)=(.+)$'
    local re_sha='^[0-9a-f]{40}$'
    local re_pos_int='^[1-9][0-9]*$'
    local re_whitespace='[[:space:]]'

    local raw_line=""
    local line=""
    local key=""
    local val=""

    while IFS= read -r raw_line || [ -n "$raw_line" ]; do
        line_no=$((line_no + 1))
        line="${raw_line%$'\r'}"

        if [[ "$line" =~ $re_blank ]] || [[ "$line" =~ $re_comment ]]; then
            continue
        fi

        if ! [[ "$line" =~ $re_kv ]]; then
            echo "error: $pins_file:$line_no: malformed entry (expected KEY=VALUE): $line" >&2
            return 1
        fi

        key="${BASH_REMATCH[1]}"
        val="${BASH_REMATCH[2]}"

        if [[ "$val" =~ $re_whitespace ]]; then
            echo "error: $pins_file:$line_no: value for $key must not contain whitespace" >&2
            return 1
        fi

        case "$seen_keys" in
            *" $key "*)
                echo "error: $pins_file:$line_no: duplicate key: $key" >&2
                return 1
                ;;
        esac
        seen_keys="${seen_keys}${key} "
        entry_count=$((entry_count + 1))

        case "$key" in
            LEAN_TOOLCHAIN)
                if [ -z "$val" ]; then
                    echo "error: $pins_file:$line_no: LEAN_TOOLCHAIN must be non-empty" >&2
                    return 1
                fi
                ;;
            MATHLIB_REV|FORMAL_CONJECTURES_REV)
                if ! [[ "$val" =~ $re_sha ]]; then
                    echo "error: $pins_file:$line_no: $key must be a 40-char lowercase hex git SHA (got: $val)" >&2
                    return 1
                fi
                ;;
            MAX_SUBMIT_BATCH)
                if ! [[ "$val" =~ $re_pos_int ]]; then
                    echo "error: $pins_file:$line_no: MAX_SUBMIT_BATCH must be a positive integer (got: $val)" >&2
                    return 1
                fi
                ;;
        esac
    done < "$pins_file"

    if [ "$entry_count" -eq 0 ]; then
        echo "error: $pins_file contains no key=value entries" >&2
        return 1
    fi

    local req_key=""
    for req_key in LEAN_TOOLCHAIN MATHLIB_REV FORMAL_CONJECTURES_REV MAX_SUBMIT_BATCH; do
        case "$seen_keys" in
            *" $req_key "*) ;;
            *)
                echo "error: $pins_file is missing required key: $req_key" >&2
                return 1
                ;;
        esac
    done

    echo "ok: configs/lean-toolchain.pins parsed cleanly ($entry_count keys validated)"
}

echo "[1/3] Verifying configs/lean-toolchain.pins..."
validate_lean_toolchain_pins

echo "[2/3] Running offline lts-intake catalog schema & parity tests..."
cargo test --offline -p lts-intake catalog

echo "[3/3] Running offline locked last-math-core catalog unit tests..."
cargo test --locked --offline --manifest-path tauri/Cargo.toml -p last-math-core --lib catalog

echo "All offline catalog and toolchain pin checks passed."
