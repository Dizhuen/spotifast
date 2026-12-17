#!/bin/sh
set -eu

APP_DIR="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"

if [ -n "${LD_LIBRARY_PATH:-}" ]; then
    LD_LIBRARY_PATH="$APP_DIR/lib:$LD_LIBRARY_PATH"
else
    LD_LIBRARY_PATH="$APP_DIR/lib"
fi
export LD_LIBRARY_PATH

export SDL_WEBOS_ACCESS_POLICY_KEYS_BACK=true
export SDL_WEBOS_ACCESS_POLICY_RIBBON=false

DATA_DIR="$APP_DIR/data"
if ! mkdir -p "$DATA_DIR/logs" 2>/dev/null; then
    DATA_DIR="${HOME:-/tmp}/spotifast-data"
    mkdir -p "$DATA_DIR/logs" 2>/dev/null || true
fi

if [ -d "$DATA_DIR/logs" ] && [ -w "$DATA_DIR/logs" ]; then
    LOG_FILE="$DATA_DIR/logs/launch.log"
    if [ -f "$LOG_FILE" ]; then
        LOG_SIZE="$(wc -c < "$LOG_FILE" 2>/dev/null | tr -dc '0-9' || echo 0)"
        if [ "${LOG_SIZE:-0}" -gt 262144 ]; then
            mv -f "$LOG_FILE" "$LOG_FILE.prev" 2>/dev/null || : >"$LOG_FILE" 2>/dev/null || true
        fi
    fi
    {
        printf '=== spotifast launch: %s ===\n' "$(date -u '+%Y-%m-%dT%H:%M:%SZ' 2>/dev/null || echo unknown)"
        printf 'APP_DIR=%s\n' "$APP_DIR"
        printf 'LD_LIBRARY_PATH=%s\n' "$LD_LIBRARY_PATH"
        printf 'HOME=%s\n' "${HOME:-}"
    } >>"$LOG_FILE" 2>/dev/null || true
    exec "$APP_DIR/spotifast" "$@" >>"$LOG_FILE" 2>&1
fi

exec "$APP_DIR/spotifast" "$@"
