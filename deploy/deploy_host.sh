#!/usr/bin/env bash
# Safe, checksum-verified host deployment for LeftAFewThingsOut (hub | jacob).
#
# Usage:
#   deploy/deploy_host.sh --host <user@host> --role hub|jacob [--dry-run]
#
# Safety defaults:
#   - Requires a clean checkout on branch `main` (override with --allow-dirty / --allow-branch).
#   - Never reads, copies, prints, or overwrites remote secrets, Iroh tickets, tokens, or state.
#   - Verifies SHA-256 checksums remotely BEFORE replacing any binary or systemd unit.
#   - Runs `systemd-analyze --user verify` before rolling `systemctl --user restart` + `/health`.
#   - `--dry-run` works completely offline and executes no build, SSH, or remote mutations.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

HOST=""
ROLE=""
DRY_RUN=0
SKIP_BUILD=0
ALLOW_DIRTY=0
ALLOW_BRANCH=0
INCLUDE_OPTIONAL=0
TARGET_TRIPLE=""
HEALTH_URL="http://127.0.0.1:7420/health"
HEALTH_TIMEOUT_SEC=30

usage() {
    cat <<'EOF'
Usage: deploy/deploy_host.sh --host <user@host> --role <hub|jacob> [options]

Required:
  --host <user@host>    SSH destination (e.g. faddat@onnig or faddat@jacob)
  --role <hub|jacob>    Target host role

Options:
  --dry-run             Print planned build, checksum, upload, verify, and restart steps (offline-safe)
  --target <triple>     Cargo --target triple for cross-compilation (e.g. x86_64-unknown-linux-gnu)
  --skip-build          Skip `cargo build --release --locked` and use existing release artifacts
  --include-optional    For --role jacob, also upload optional accelerator units (sampler/opencl/odd)
  --allow-dirty         Allow deploying with uncommitted local working tree changes
  --allow-branch        Allow deploying from a git branch other than `main`
  --health-timeout <n>  Seconds to wait for /health after restart (default: 30)
  -h, --help            Show this help text

Environment:
  SSH_OPTS              Optional extra whitespace-separated flags passed to ssh/scp
EOF
}

log() {
    printf '[deploy] %s\n' "$*"
}

warn() {
    printf '[deploy][warn] %s\n' "$*" >&2
}

die() {
    printf '[deploy][error] %s\n' "$*" >&2
    exit 1
}

quote_cmd() {
    local out="" arg
    for arg in "$@"; do
        out="${out} $(printf '%q' "$arg")"
    done
    printf '%s' "${out# }"
}

run_cmd() {
    if [[ "$DRY_RUN" -eq 1 ]]; then
        printf '[dry-run] %s\n' "$(quote_cmd "$@")"
    else
        log "exec: $(quote_cmd "$@")"
        "$@"
    fi
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --host)
            [[ $# -ge 2 ]] || die "--host requires a value"
            HOST="$2"
            shift 2
            ;;
        --role)
            [[ $# -ge 2 ]] || die "--role requires hub or jacob"
            ROLE="$2"
            shift 2
            ;;
        --dry-run)
            DRY_RUN=1
            shift
            ;;
        --skip-build)
            SKIP_BUILD=1
            shift
            ;;
        --allow-dirty)
            ALLOW_DIRTY=1
            shift
            ;;
        --allow-branch)
            ALLOW_BRANCH=1
            shift
            ;;
        --include-optional)
            INCLUDE_OPTIONAL=1
            shift
            ;;
        --target)
            [[ $# -ge 2 ]] || die "--target requires a Rust target triple"
            TARGET_TRIPLE="$2"
            shift 2
            ;;
        --health-timeout)
            [[ $# -ge 2 ]] || die "--health-timeout requires a positive integer"
            HEALTH_TIMEOUT_SEC="$2"
            shift 2
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            die "unknown argument: $1 (use --help)"
            ;;
    esac
done

[[ -n "$HOST" ]] || { usage >&2; die "--host is required"; }
[[ "$HOST" != -* ]] || die "invalid --host value: $HOST"
[[ "$ROLE" == "hub" || "$ROLE" == "jacob" ]] || { usage >&2; die "--role must be 'hub' or 'jacob'"; }
[[ "$HEALTH_TIMEOUT_SEC" =~ ^[0-9]+$ && "$HEALTH_TIMEOUT_SEC" -gt 0 ]] || die "--health-timeout must be a positive integer"

# Local SHA-256 command (macOS uses shasum -a 256; Linux uses sha256sum).
sha256_file() {
    local file="$1"
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$file" | awk '{print $1}'
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$file" | awk '{print $1}'
    else
        die "neither sha256sum nor shasum found on local host"
    fi
}

# Verify git repository state (must be clean `main` by default).
verify_git_main() {
    local branch="unknown"
    local commit="unknown"
    if command -v git >/dev/null 2>&1 && git -C "$REPO_ROOT" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
        branch="$(git -C "$REPO_ROOT" rev-parse --abbrev-ref HEAD 2>/dev/null || printf 'DETACHED')"
        commit="$(git -C "$REPO_ROOT" rev-parse --short=12 HEAD 2>/dev/null || printf 'unknown')"
        log "git checkout: branch=${branch} commit=${commit}"

        if [[ "$branch" != "main" && "$ALLOW_BRANCH" -eq 0 ]]; then
            if [[ "$DRY_RUN" -eq 1 ]]; then
                warn "[dry-run] branch is '${branch}' (live deploy requires 'main' unless --allow-branch is passed)"
            else
                die "refusing to deploy from branch '${branch}'; switch to 'main' or pass --allow-branch"
            fi
        fi

        if [[ -n "$(git -C "$REPO_ROOT" status --porcelain 2>/dev/null)" && "$ALLOW_DIRTY" -eq 0 ]]; then
            if [[ "$DRY_RUN" -eq 1 ]]; then
                warn "[dry-run] working tree has uncommitted changes (live deploy requires a clean tree unless --allow-dirty is passed)"
            else
                die "refusing to deploy a dirty working tree; commit/stash changes or pass --allow-dirty"
            fi
        fi
    else
        if [[ "$DRY_RUN" -eq 1 ]]; then
            warn "[dry-run] git metadata unavailable at ${REPO_ROOT}"
        else
            die "repository at ${REPO_ROOT} is not a git checkout; cannot verify 'main'"
        fi
    fi
}

# Role-specific artifact and systemd unit plan.
# Binary specs use format: "<local-relative-path>:<remote-binary-name>"
BIN_SPECS=()
UNIT_PATHS=()
RESTART_UNITS=()
OPTIONAL_RESTART_UNITS=()
REMOTE_BIN_DIR=""
REMOTE_SYSTEMD_DIR='$HOME/.config/systemd/user'

TARGET_SUBDIR="release"
CARGO_TARGET_ARGS=()
if [[ -n "$TARGET_TRIPLE" ]]; then
    TARGET_SUBDIR="${TARGET_TRIPLE}/release"
    CARGO_TARGET_ARGS=(--target "$TARGET_TRIPLE")
fi

configure_role() {
    if [[ "$ROLE" == "hub" ]]; then
        REMOTE_BIN_DIR='$HOME/.local/bin'
        BIN_SPECS=(
            "target/${TARGET_SUBDIR}/iroh-cluster-hub:lafto-hub"
            "public-iroh-rs/target/${TARGET_SUBDIR}/public-iroh:lafto-public"
        )
        UNIT_PATHS=(
            "deploy/hub/lafto-hub.service"
            "deploy/hub/lafto-private.service"
            "public-iroh-rs/lafto-public.service"
        )
        # Hub restarts first (checked via /health), then transport gateways if installed/active.
        RESTART_UNITS=(
            "lafto-hub.service"
        )
        OPTIONAL_RESTART_UNITS=(
            "lafto-private.service"
            "lafto-public.service"
        )
    else
        REMOTE_BIN_DIR='$HOME/.local/share/lts-jacob/bin'
        BIN_SPECS=(
            "target/${TARGET_SUBDIR}/lts-worker:lts-worker"
            "target/${TARGET_SUBDIR}/lts-fleet:lts-fleet"
            "target/${TARGET_SUBDIR}/lts-worker-control:lts-worker-control"
            "target/${TARGET_SUBDIR}/lts-gpu:lts-gpu"
        )
        UNIT_PATHS=(
            "deploy/jacob/lts-jacob-hub.service"
            "deploy/jacob/lts-jacob-worker.service"
            "deploy/jacob/lts-jacob-control.service"
            "deploy/jacob/lts-jacob-iroh.service"
        )
        if [[ "$INCLUDE_OPTIONAL" -eq 1 ]]; then
            UNIT_PATHS+=(
                "deploy/jacob/lts-jacob-sampler.service"
                "deploy/jacob/lts-jacob-opencl.service"
                "deploy/jacob/lts-jacob-odd.service"
            )
        fi
        # Rolling dependency order: hub tunnel -> local control -> Iroh control -> CPU worker.
        RESTART_UNITS=(
            "lts-jacob-hub.service"
            "lts-jacob-control.service"
            "lts-jacob-iroh.service"
            "lts-jacob-worker.service"
        )
        OPTIONAL_RESTART_UNITS=(
            "lts-jacob-sampler.service"
            "lts-jacob-opencl.service"
            "lts-jacob-odd.service"
        )
    fi
}

build_binaries() {
    if [[ "$SKIP_BUILD" -eq 1 ]]; then
        log "skipping cargo build (--skip-build)"
        return 0
    fi

    if [[ "$ROLE" == "hub" ]]; then
        run_cmd cargo build --release --locked \
            --manifest-path "${REPO_ROOT}/Cargo.toml" \
            -p iroh-cluster-hub \
            ${CARGO_TARGET_ARGS[@]+"${CARGO_TARGET_ARGS[@]}"}
        run_cmd cargo build --release --locked \
            --manifest-path "${REPO_ROOT}/public-iroh-rs/Cargo.toml" \
            ${CARGO_TARGET_ARGS[@]+"${CARGO_TARGET_ARGS[@]}"}
    else
        run_cmd cargo build --release --locked \
            --manifest-path "${REPO_ROOT}/Cargo.toml" \
            -p lts-worker -p lts-fleet -p lts-worker-control -p lts-gpu \
            ${CARGO_TARGET_ARGS[@]+"${CARGO_TARGET_ARGS[@]}"}
    fi
}

SSH_ARGS=(-o BatchMode=yes -o ConnectTimeout=10 -o ServerAliveInterval=15)
if [[ -n "${SSH_OPTS:-}" ]]; then
    # Intentional word splitting for caller-supplied SSH_OPTS.
    # shellcheck disable=SC2206
    EXTRA_SSH_OPTS=($SSH_OPTS)
    SSH_ARGS+=("${EXTRA_SSH_OPTS[@]}")
fi

LOCAL_STAGE=""
cleanup() {
    if [[ -n "$LOCAL_STAGE" && -d "$LOCAL_STAGE" ]]; then
        rm -rf "$LOCAL_STAGE"
    fi
}
trap cleanup EXIT

stage_and_checksum() {
    local spec rel_src dst_name unit_rel unit_base digest
    if [[ "$DRY_RUN" -eq 1 ]]; then
        log "[dry-run] would create temporary local staging dir with bin/, units/, and SHA256SUMS:"
        for spec in "${BIN_SPECS[@]}"; do
            rel_src="${spec%%:*}"
            dst_name="${spec##*:}"
            printf '  bin/%s  <-  %s\n' "$dst_name" "$rel_src"
        done
        for unit_rel in "${UNIT_PATHS[@]}"; do
            [[ -f "${REPO_ROOT}/${unit_rel}" ]] || die "missing systemd unit template: ${unit_rel}"
            unit_base="$(basename "$unit_rel")"
            digest="$(sha256_file "${REPO_ROOT}/${unit_rel}")"
            printf '  units/%s  sha256=%s\n' "$unit_base" "$digest"
        done
        return 0
    fi

    LOCAL_STAGE="$(mktemp -d "${TMPDIR:-/tmp}/lafto-deploy.XXXXXX")"
    chmod 0700 "$LOCAL_STAGE"
    mkdir -p "${LOCAL_STAGE}/bin" "${LOCAL_STAGE}/units"
    : > "${LOCAL_STAGE}/SHA256SUMS"

    for spec in "${BIN_SPECS[@]}"; do
        rel_src="${spec%%:*}"
        dst_name="${spec##*:}"
        [[ -f "${REPO_ROOT}/${rel_src}" ]] || die "built binary not found: ${REPO_ROOT}/${rel_src}"
        cp "${REPO_ROOT}/${rel_src}" "${LOCAL_STAGE}/bin/${dst_name}"
        chmod 0755 "${LOCAL_STAGE}/bin/${dst_name}"
        digest="$(sha256_file "${LOCAL_STAGE}/bin/${dst_name}")"
        printf '%s  bin/%s\n' "$digest" "$dst_name" >> "${LOCAL_STAGE}/SHA256SUMS"
    done

    for unit_rel in "${UNIT_PATHS[@]}"; do
        [[ -f "${REPO_ROOT}/${unit_rel}" ]] || die "missing systemd unit template: ${REPO_ROOT}/${unit_rel}"
        unit_base="$(basename "$unit_rel")"
        cp "${REPO_ROOT}/${unit_rel}" "${LOCAL_STAGE}/units/${unit_base}"
        chmod 0644 "${LOCAL_STAGE}/units/${unit_base}"
        digest="$(sha256_file "${LOCAL_STAGE}/units/${unit_base}")"
        printf '%s  units/%s\n' "$digest" "$unit_base" >> "${LOCAL_STAGE}/SHA256SUMS"
    done

    log "generated SHA256SUMS:"
    cat "${LOCAL_STAGE}/SHA256SUMS"
}

deploy_remote() {
    local unit_names=()
    local unit_rel
    for unit_rel in "${UNIT_PATHS[@]}"; do
        unit_names+=("$(basename "$unit_rel")")
    done

    local unit_list restart_list optional_list
    unit_list="$(printf '%s ' "${unit_names[@]}")"
    restart_list="$(printf '%s ' "${RESTART_UNITS[@]}")"
    optional_list="$(printf '%s ' "${OPTIONAL_RESTART_UNITS[@]}")"

    if [[ "$DRY_RUN" -eq 1 ]]; then
        log "[dry-run] remote staging & upload to ${HOST}:"
        printf '[dry-run] ssh %s %q "umask 077 && mktemp -d \"\${XDG_RUNTIME_DIR:-/tmp}/lafto-deploy.XXXXXX\""\n' \
            "$(quote_cmd "${SSH_ARGS[@]}")" "$HOST"
        printf '[dry-run] scp %s -r <local_stage>/bin <local_stage>/units <local_stage>/SHA256SUMS %q:<remote_stage>/\n' \
            "$(quote_cmd "${SSH_ARGS[@]}")" "$HOST"
        log "[dry-run] remote SHA-256 verification:"
        printf '[dry-run]   (cd "<remote_stage>" && sha256sum -c SHA256SUMS)\n'
        log "[dry-run] remote atomic install (preserving all secrets, tickets, tokens, and state):"
        printf '[dry-run]   binaries -> %s (mode 0755 via .new + mv)\n' "$REMOTE_BIN_DIR"
        printf '[dry-run]   units    -> %s (mode 0644): %s\n' "$REMOTE_SYSTEMD_DIR" "$unit_list"
        log "[dry-run] remote systemd verification:"
        printf '[dry-run]   systemctl --user daemon-reload\n'
        printf '[dry-run]   systemd-analyze --user verify <installed unit paths>\n'
        log "[dry-run] remote rolling restart order: ${restart_list% }"
        log "[dry-run] optional units restarted only if already active: ${optional_list% }"
        log "[dry-run] remote health check: curl --fail --silent --show-error --max-time 5 ${HEALTH_URL} (timeout ${HEALTH_TIMEOUT_SEC}s)"
        return 0
    fi

    local remote_stage
    remote_stage="$(ssh "${SSH_ARGS[@]}" "$HOST" 'umask 077 && mktemp -d "${XDG_RUNTIME_DIR:-/tmp}/lafto-deploy.XXXXXX"')"
    [[ -n "$remote_stage" ]] || die "failed to allocate remote staging directory on ${HOST}"
    log "remote staging dir: ${HOST}:${remote_stage}"

    scp "${SSH_ARGS[@]}" -r \
        "${LOCAL_STAGE}/bin" \
        "${LOCAL_STAGE}/units" \
        "${LOCAL_STAGE}/SHA256SUMS" \
        "${HOST}:${remote_stage}/"

    # Execute remote verification, atomic installation, systemd-analyze verify, rolling restart, and /health check.
    ssh "${SSH_ARGS[@]}" "$HOST" bash -s -- \
        "$remote_stage" \
        "$ROLE" \
        "$HEALTH_URL" \
        "$HEALTH_TIMEOUT_SEC" \
        "$unit_list" \
        "$restart_list" \
        "$optional_list" <<'REMOTE_EOF'
set -euo pipefail

REMOTE_STAGE="$1"
ROLE="$2"
HEALTH_URL="$3"
HEALTH_TIMEOUT="$4"
UNIT_LIST="$5"
RESTART_LIST="$6"
OPTIONAL_LIST="$7"

cleanup_remote() {
    if [[ -n "${REMOTE_STAGE:-}" && -d "$REMOTE_STAGE" ]]; then
        rm -rf "$REMOTE_STAGE"
    fi
}
trap cleanup_remote EXIT

echo "[remote] verifying SHA-256 checksums..."
(cd "$REMOTE_STAGE" && sha256sum -c SHA256SUMS)

if [[ "$ROLE" == "hub" ]]; then
    BIN_DIR="$HOME/.local/bin"
else
    BIN_DIR="$HOME/.local/share/lts-jacob/bin"
fi
SYSTEMD_DIR="$HOME/.config/systemd/user"

mkdir -p "$BIN_DIR" "$SYSTEMD_DIR"

echo "[remote] installing binaries atomically into ${BIN_DIR}..."
for bin_path in "$REMOTE_STAGE"/bin/*; do
    bin_name="$(basename "$bin_path")"
    install -m 0755 "$bin_path" "${BIN_DIR}/${bin_name}.new"
    mv -f "${BIN_DIR}/${bin_name}.new" "${BIN_DIR}/${bin_name}"
done

echo "[remote] installing systemd user units into ${SYSTEMD_DIR}..."
VERIFY_PATHS=()
for unit_name in $UNIT_LIST; do
    install -m 0644 "${REMOTE_STAGE}/units/${unit_name}" "${SYSTEMD_DIR}/${unit_name}"
    VERIFY_PATHS+=("${SYSTEMD_DIR}/${unit_name}")
done

echo "[remote] reloading user systemd manager..."
systemctl --user daemon-reload

echo "[remote] running systemd-analyze --user verify..."
systemd-analyze --user verify "${VERIFY_PATHS[@]}"

wait_health() {
    local deadline=$(( $(date +%s) + HEALTH_TIMEOUT ))
    local body=""
    while [[ "$(date +%s)" -le "$deadline" ]]; do
        if body="$(curl --fail --silent --show-error --max-time 5 "$HEALTH_URL" 2>/dev/null)"; then
            if printf '%s' "$body" | grep -Eq '"ok"[[:space:]]*:[[:space:]]*true'; then
                echo "[remote] /health OK (${HEALTH_URL})"
                return 0
            fi
        fi
        sleep 1
    done
    echo "[remote][error] /health check failed after ${HEALTH_TIMEOUT}s (${HEALTH_URL})" >&2
    return 1
}

echo "[remote] performing rolling systemctl --user restart..."
for unit_name in $RESTART_LIST; do
    echo "[remote] restarting ${unit_name}..."
    systemctl --user restart "$unit_name"
    systemctl --user is-active --quiet "$unit_name"
    if [[ "$unit_name" == "lafto-hub.service" || "$unit_name" == "lts-jacob-hub.service" ]]; then
        wait_health
    fi
done

for unit_name in $OPTIONAL_LIST; do
    if systemctl --user is-active --quiet "$unit_name" 2>/dev/null; then
        echo "[remote] restarting active optional unit ${unit_name}..."
        systemctl --user restart "$unit_name"
        systemctl --user is-active --quiet "$unit_name"
    fi
done

wait_health
echo "[remote] deployment verified cleanly for role=${ROLE}"
REMOTE_EOF
}

main() {
    log "starting deploy: host=${HOST} role=${ROLE} dry_run=${DRY_RUN}"
    verify_git_main
    configure_role
    build_binaries
    stage_and_checksum
    deploy_remote
    log "done"
}

main
