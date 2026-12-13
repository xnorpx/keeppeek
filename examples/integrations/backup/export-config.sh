#!/usr/bin/env sh
# SPDX-License-Identifier: AGPL-3.0-only
# Export KeepPeek's two-file configuration ZIP (config.toml and secrets.toml) safely.
# The exported archive contains unencrypted secrets. Store it in a private location only.
#
# Environment variables:
#   KEEPPEEK_SERVER            Target KeepPeek server URL (default: http://127.0.0.1:8081)
#   KEEPPEEK_BACKUP_DIR        Destination directory (default: ./keeppeek-backups)
#   KEEPPEEK_ACCESS_KEY_FILE   Optional owner-only file holding an Administrator access key
#   KEEPPEEK_BACKUP_KEEP_COUNT Optional count of recent ZIP archives to keep (default: 0, keep all)
#   KEEPPEEK_BIN               Path to the keeppeek binary (default: keeppeek)

set -eu

# Enforce owner-only permissions on every directory and file this script creates.
umask 077

KEEPPEEK_BIN=${KEEPPEEK_BIN:-keeppeek}
KEEPPEEK_SERVER=${KEEPPEEK_SERVER:-http://127.0.0.1:8081}
KEEPPEEK_BACKUP_DIR=${KEEPPEEK_BACKUP_DIR:-./keeppeek-backups}
KEEPPEEK_BACKUP_KEEP_COUNT=${KEEPPEEK_BACKUP_KEEP_COUNT:-0}

if ! command -v "$KEEPPEEK_BIN" >/dev/null 2>&1; then
    printf 'Error: keeppeek binary not found: %s\n' "$KEEPPEEK_BIN" >&2
    exit 1
fi

case "$KEEPPEEK_BACKUP_KEEP_COUNT" in
    ''|*[!0-9]*)
        printf 'Error: KEEPPEEK_BACKUP_KEEP_COUNT must be a non-negative integer.\n' >&2
        exit 2
        ;;
esac

# Load the remote Administrator key from a private file without putting it in command arguments.
if [ -n "${KEEPPEEK_ACCESS_KEY_FILE:-}" ]; then
    if [ ! -f "$KEEPPEEK_ACCESS_KEY_FILE" ] || [ ! -r "$KEEPPEEK_ACCESS_KEY_FILE" ]; then
        printf 'Error: access key file is missing or unreadable: %s\n' "$KEEPPEEK_ACCESS_KEY_FILE" >&2
        exit 1
    fi
    KEEPPEEK_ACCESS_KEY=$(tr -d '\r\n' < "$KEEPPEEK_ACCESS_KEY_FILE")
    if [ -z "$KEEPPEEK_ACCESS_KEY" ]; then
        printf 'Error: access key file is empty: %s\n' "$KEEPPEEK_ACCESS_KEY_FILE" >&2
        exit 1
    fi
    export KEEPPEEK_ACCESS_KEY
fi

mkdir -p "$KEEPPEEK_BACKUP_DIR"
chmod 700 "$KEEPPEEK_BACKUP_DIR"

timestamp=$(date -u +%Y%m%dT%H%M%SZ)
output_file="${KEEPPEEK_BACKUP_DIR}/keeppeek-config-${timestamp}.zip"

if [ -e "$output_file" ]; then
    printf 'Error: destination archive already exists: %s\n' "$output_file" >&2
    exit 1
fi

"$KEEPPEEK_BIN" config --server "$KEEPPEEK_SERVER" export --output "$output_file"
chmod 600 "$output_file"
printf 'Exported KeepPeek configuration archive to %s\n' "$output_file" >&2

# Prune older timestamped archives only when KEEPPEEK_BACKUP_KEEP_COUNT is greater than zero.
# UTC timestamps sort chronologically in ascending lexical order without parsing ls output.
if [ "$KEEPPEEK_BACKUP_KEEP_COUNT" -gt 0 ]; then
    set -- "${KEEPPEEK_BACKUP_DIR}"/keeppeek-config-*.zip
    if [ -e "$1" ] && [ "$#" -gt "$KEEPPEEK_BACKUP_KEEP_COUNT" ]; then
        remove_count=$(($# - KEEPPEEK_BACKUP_KEEP_COUNT))
        while [ "$remove_count" -gt 0 ]; do
            rm -f -- "$1"
            shift
            remove_count=$((remove_count - 1))
        done
    fi
fi
