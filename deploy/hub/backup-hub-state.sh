#!/usr/bin/env bash
# Atomic snapshot backup for LeftAFewThingsOut hub state files.
# Stages state files into a private temp directory on the backup filesystem,
# writes a SHA-256 manifest, packs tar+gzip, optionally encrypts with age or gpg,
# and atomically renames the finished archive into LAFTO_BACKUP_DIR.
#
# Environment variables (typically supplied via lafto-backup.service and hub.env):
#   IROH_HUB_DATA_DIR           Source state directory (default: "$HOME/oma_work")
#   LAFTO_BACKUP_DIR            Destination directory (default: "$HOME/.local/share/leftafewthingsout/backups")
#   LAFTO_BACKUP_KEEP_COUNT     Number of recent archives to retain; 0 disables pruning (default: 48)
#   LAFTO_BACKUP_ENCRYPT        none | age | gpg (default: none)
#   LAFTO_BACKUP_AGE_RECIPIENT  age public key (age1...) or recipients file path (required when age)
#   LAFTO_BACKUP_GPG_RECIPIENT  GPG recipient key ID / fingerprint / email (required when gpg)

set -euo pipefail
umask 077

DATA_DIR="${IROH_HUB_DATA_DIR:-${HOME}/oma_work}"
BACKUP_DIR="${LAFTO_BACKUP_DIR:-${HOME}/.local/share/leftafewthingsout/backups}"
KEEP_COUNT="${LAFTO_BACKUP_KEEP_COUNT:-48}"
ENCRYPT_MODE="${LAFTO_BACKUP_ENCRYPT:-none}"
AGE_RECIPIENT="${LAFTO_BACKUP_AGE_RECIPIENT:-}"
GPG_RECIPIENT="${LAFTO_BACKUP_GPG_RECIPIENT:-}"

STATE_FILES=(
  "public_ledger.jsonl"
  "public_nodes.json"
  "public_submissions.jsonl"
  "iroh_work_leases.json"
  "public_leases.json"
)

die() {
  printf 'backup-hub-state: error: %s\n' "$*" >&2
  exit 1
}

hash_file() {
  local target="$1"
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum -- "$target"
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 -- "$target"
  else
    die "neither sha256sum nor shasum is installed"
  fi
}

[[ -d "$DATA_DIR" ]] || die "state directory does not exist: $DATA_DIR"
[[ "$KEEP_COUNT" =~ ^[0-9]+$ ]] || die "LAFTO_BACKUP_KEEP_COUNT must be a non-negative integer"

mkdir -p -m 0700 "$BACKUP_DIR"

# Stage inside BACKUP_DIR so the final mv is an atomic same-filesystem rename.
STAGE_DIR="$(mktemp -d "${BACKUP_DIR}/.lafto-backup.XXXXXX")"
cleanup() {
  rm -rf -- "$STAGE_DIR"
}
trap cleanup EXIT

mkdir -p -m 0700 "${STAGE_DIR}/state"

included=()
absent=()
for rel in "${STATE_FILES[@]}"; do
  src="${DATA_DIR}/${rel}"
  if [[ -f "$src" ]]; then
    cp -p -- "$src" "${STAGE_DIR}/state/${rel}"
    included+=("$rel")
  else
    absent+=("$rel")
  fi
done

if (( ${#included[@]} == 0 )); then
  die "none of the expected hub state files were found in $DATA_DIR"
fi

TIMESTAMP="$(date -u +%Y%m%dT%H%M%SZ)"
BASE_NAME="lafto-hub-state-${TIMESTAMP}"

{
  printf 'timestamp_utc=%s\n' "$TIMESTAMP"
  printf 'source_dir=%s\n' "$DATA_DIR"
  printf 'included_count=%d\n' "${#included[@]}"
  printf 'included=%s\n' "${included[*]}"
  printf 'absent=%s\n' "${absent[*]:-none}"
} > "${STAGE_DIR}/backup-meta.txt"

(
  cd "${STAGE_DIR}"
  : > manifest.sha256
  for rel in "${included[@]}"; do
    hash_file "state/${rel}" >> manifest.sha256
  done
)

TAR_TMP="${STAGE_DIR}/${BASE_NAME}.tar.gz"
tar -C "$STAGE_DIR" -czf "$TAR_TMP" state manifest.sha256 backup-meta.txt

FINAL_EXT=".tar.gz"
FINAL_TMP="$TAR_TMP"

case "$ENCRYPT_MODE" in
  none|"")
    ;;
  age)
    command -v age >/dev/null 2>&1 || die "LAFTO_BACKUP_ENCRYPT=age requested, but 'age' is not in PATH"
    [[ -n "$AGE_RECIPIENT" ]] || die "LAFTO_BACKUP_AGE_RECIPIENT must be set when LAFTO_BACKUP_ENCRYPT=age"
    FINAL_EXT=".tar.gz.age"
    FINAL_TMP="${STAGE_DIR}/${BASE_NAME}${FINAL_EXT}"
    if [[ -f "$AGE_RECIPIENT" ]]; then
      age -R "$AGE_RECIPIENT" -o "$FINAL_TMP" "$TAR_TMP"
    else
      age -r "$AGE_RECIPIENT" -o "$FINAL_TMP" "$TAR_TMP"
    fi
    ;;
  gpg)
    command -v gpg >/dev/null 2>&1 || die "LAFTO_BACKUP_ENCRYPT=gpg requested, but 'gpg' is not in PATH"
    [[ -n "$GPG_RECIPIENT" ]] || die "LAFTO_BACKUP_GPG_RECIPIENT must be set when LAFTO_BACKUP_ENCRYPT=gpg"
    FINAL_EXT=".tar.gz.gpg"
    FINAL_TMP="${STAGE_DIR}/${BASE_NAME}${FINAL_EXT}"
    gpg --batch --yes --trust-model always --encrypt \
      --recipient "$GPG_RECIPIENT" \
      --output "$FINAL_TMP" \
      "$TAR_TMP"
    ;;
  *)
    die "unsupported LAFTO_BACKUP_ENCRYPT value '${ENCRYPT_MODE}' (expected: none, age, or gpg)"
    ;;
esac

FINAL_NAME="${BASE_NAME}${FINAL_EXT}"
SHA_TMP="${STAGE_DIR}/${FINAL_NAME}.sha256"
(
  cd "$STAGE_DIR"
  hash_file "$FINAL_NAME" > "${FINAL_NAME}.sha256"
)

chmod 0600 "$FINAL_TMP" "$SHA_TMP"

# Atomic publish into BACKUP_DIR.
mv -f -- "$FINAL_TMP" "${BACKUP_DIR}/${FINAL_NAME}"
mv -f -- "$SHA_TMP" "${BACKUP_DIR}/${FINAL_NAME}.sha256"

# Prune older archives beyond KEEP_COUNT while preserving the newest archives.
if (( KEEP_COUNT > 0 )); then
  shopt -s nullglob
  archives=()
  for candidate in \
    "${BACKUP_DIR}"/lafto-hub-state-*.tar.gz \
    "${BACKUP_DIR}"/lafto-hub-state-*.tar.gz.age \
    "${BACKUP_DIR}"/lafto-hub-state-*.tar.gz.gpg; do
    archives+=("$candidate")
  done
  shopt -u nullglob

  if (( ${#archives[@]} > KEEP_COUNT )); then
    # Filenames embed ISO-8601 UTC timestamps, so reverse lexical order is newest-first.
    sorted=()
    while IFS= read -r line; do
      [[ -n "$line" ]] && sorted+=("$line")
    done < <(printf '%s\n' "${archives[@]}" | LC_ALL=C sort -r)
    for (( idx = KEEP_COUNT; idx < ${#sorted[@]}; idx++ )); do
      old="${sorted[$idx]}"
      rm -f -- "$old" "${old}.sha256"
    done
  fi
fi

BYTES="$(wc -c < "${BACKUP_DIR}/${FINAL_NAME}" | tr -d '[:space:]')"
printf 'backup-hub-state: ok file=%s files=%d bytes=%s encrypt=%s\n' \
  "$FINAL_NAME" "${#included[@]}" "$BYTES" "$ENCRYPT_MODE"
