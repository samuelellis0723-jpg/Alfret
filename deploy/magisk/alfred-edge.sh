#!/system/bin/sh
# Magisk service.d boot script for alfred-edge (Moto G31 / Android 12)
# Stage target on device: /data/adb/service.d/alfred-edge.sh (chmod 0755)
# Secrets MUST live in /data/adb/alfred/keys.env (chmod 0600) — never hardcoded here.

set -eu

BASE_DIR="/data/adb/alfred"
BIN="$BASE_DIR/alfred-edge"
ENV_FILE="$BASE_DIR/keys.env"
LOG_FILE="$BASE_DIR/alfred-edge.log"
PID_FILE="$BASE_DIR/alfred-edge.pid"
MAX_LOG_BYTES=262144

# Wait for Android boot completion.
while [ "$(getprop sys.boot_completed 2>/dev/null || echo 0)" != "1" ]; do
    sleep 2
done

umask 077
mkdir -p "$BASE_DIR"
chmod 0700 "$BASE_DIR"

rotate_log() {
    if [ -f "$LOG_FILE" ]; then
        size="$(wc -c < "$LOG_FILE" 2>/dev/null | tr -d '[:space:]')"
        if [ -n "$size" ] && [ "$size" -gt "$MAX_LOG_BYTES" ]; then
            mv -f "$LOG_FILE" "$LOG_FILE.1"
        fi
    fi
}

log_msg() {
    rotate_log
    printf '%s [alfred-edge.sh] %s\n' "$(date '+%Y-%m-%dT%H:%M:%S')" "$1" >> "$LOG_FILE"
    chmod 0600 "$LOG_FILE" 2>/dev/null || true
}

if [ ! -f "$ENV_FILE" ]; then
    log_msg "missing $ENV_FILE; daemon not started"
    exit 0
fi
chmod 0600 "$ENV_FILE"

if [ ! -x "$BIN" ]; then
    log_msg "missing or non-executable binary $BIN; daemon not started"
    exit 0
fi

# Prevent duplicate daemon instances.
if [ -f "$PID_FILE" ]; then
    old_pid="$(cat "$PID_FILE" 2>/dev/null || true)"
    if [ -n "$old_pid" ] && kill -0 "$old_pid" 2>/dev/null; then
        if grep -q "alfred-edge" "/proc/$old_pid/cmdline" 2>/dev/null; then
            log_msg "already running with pid $old_pid"
            exit 0
        fi
    fi
fi

rotate_log
touch "$LOG_FILE"
chmod 0600 "$LOG_FILE"
export ALFRED_EDGE_ENV_FILE="$ENV_FILE"
export ALFRED_EDGE_LOG_FILE="$LOG_FILE"
export SSL_CERT_DIR="/system/etc/security/cacerts"
nohup "$BIN" > /dev/null 2>&1 < /dev/null &
new_pid=$!
echo "$new_pid" > "$PID_FILE"
chmod 0600 "$PID_FILE" "$LOG_FILE" 2>/dev/null || true
log_msg "started alfred-edge pid=$new_pid"
