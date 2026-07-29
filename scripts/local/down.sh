#!/usr/bin/env bash
# ============================================================================
# down.sh — Teardown local zmbc.stream development infrastructure
#
# Stops all services started by up.sh:
#   1. Farm  (kill Python process)
#   2. RustFS (stop podman container)
#   3. Web   (find and kill Vite dev server)
#   4. Clean up temp data
#
# Usage:
#   bash scripts/local/down.sh          # Interactive (asks for confirmation)
#   bash scripts/local/down.sh -f       # Force: skip confirmation
#   bash scripts/local/down.sh --clean  # Force + delete RustFS temp data
# ============================================================================
set -euo pipefail

# ── Config ──────────────────────────────────────────────────────────────────
RUSTFS_CONTAINER_NAME="${RUSTFS_CONTAINER_NAME:-zmbv-rustfs}"
RUSTFS_DATA_DIR="${RUSTFS_DATA_DIR:-/tmp/zmbv-rustfs-data}"
RUSTFS_LOGS_DIR="${RUSTFS_LOGS_DIR:-/tmp/zmbv-rustfs-logs}"
FARM_DIR="zmbc-encode-farm"
WEB_DIR="zmbc-web-player"

# ── Flags ───────────────────────────────────────────────────────────────────
FORCE=false
CLEAN=false
for arg in "$@"; do
    case "$arg" in
        -f|--force) FORCE=true ;;
        --clean)    FORCE=true; CLEAN=true ;;
        -h|--help)
            echo "Usage: bash scripts/local/down.sh [-f] [--clean]"
            echo ""
            echo "  -f, --force   Skip confirmation"
            echo "  --clean       Force + delete RustFS data and logs directories"
            exit 0
            ;;
    esac
done

# ── Colors ──────────────────────────────────────────────────────────────────
RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
CYAN='\033[0;36m'
NC='\033[0m'

info()  { echo -e "${CYAN}[info]${NC}  $*"; }
ok()    { echo -e "${GREEN}[ok]${NC}    $*"; }
warn()  { echo -e "${YELLOW}[warn]${NC}  $*"; }
err()   { echo -e "${RED}[err]${NC}   $*" >&2; }

# ── Confirmation ────────────────────────────────────────────────────────────
if [ "$FORCE" != true ]; then
    echo ""
    warn "This will stop all local zmbc.stream services and optionally clean data."
    echo ""
    read -rp "Continue? [y/N] " reply
    case "$reply" in
        [yY]|[yY][eE][sS]) ;;
        *) echo "Aborted."; exit 0 ;;
    esac
fi

echo ""
info "Tearing down local development infrastructure…"

# ── Stop Web (Vite) ─────────────────────────────────────────────────────────
WEB_PORTS=(5173 5174 5175)
for port in "${WEB_PORTS[@]}"; do
    local_pid=""
    # Try lsof first, fall back to ss+fuser on minimal systems
    if command -v lsof &>/dev/null; then
        local_pid=$(lsof -ti "tcp:$port" 2>/dev/null || true)
    elif command -v fuser &>/dev/null; then
        local_pid=$(fuser "$port/tcp" 2>/dev/null || true)
    elif command -v ss &>/dev/null; then
        # ss doesn't give PIDs easily without -p and root
        ppid=$(ss -tlnp "sport = :$port" 2>/dev/null | grep -oP 'pid=\K[0-9]+' || true)
        local_pid="$ppid"
    fi
    if [ -n "$local_pid" ]; then
        kill "$local_pid" 2>/dev/null || true
        # Wait briefly, then force-kill if still alive
        sleep 1 2>/dev/null || true
        if kill -0 "$local_pid" 2>/dev/null; then
            kill -9 "$local_pid" 2>/dev/null || true
        fi
        ok "Vite dev server stopped (PID $local_pid, port $port)"
    fi
done

# Kill any node/vite processes from the web-player directory
pkill -f "vite.*$WEB_DIR" 2>/dev/null || true

# ── Stop Farm ───────────────────────────────────────────────────────────────
farm_pid=""
farm_pid=$(pgrep -f "python.*$FARM_DIR" 2>/dev/null || true)
if [ -n "$farm_pid" ]; then
    for pid in $farm_pid; do
        kill "$pid" 2>/dev/null || true
    done
    sleep 1 2>/dev/null || true
    # Force-kill any remaining farm processes
    surviving=$(pgrep -f "python.*$FARM_DIR" 2>/dev/null || true)
    if [ -n "$surviving" ]; then
        for pid in $surviving; do
            kill -9 "$pid" 2>/dev/null || true
        done
    fi
    ok "Farm stopped"
else
    info "No farm process found"
fi

# ── Stop RustFS ─────────────────────────────────────────────────────────────
container_stopped=false
if command -v podman &>/dev/null; then
    if podman ps --format "{{.Names}}" 2>/dev/null | grep -q "^$RUSTFS_CONTAINER_NAME$"; then
        podman stop "$RUSTFS_CONTAINER_NAME" > /dev/null 2>&1
        podman rm "$RUSTFS_CONTAINER_NAME" > /dev/null 2>&1
        ok "RustFS container stopped and removed (podman)"
        container_stopped=true
    fi
elif command -v docker &>/dev/null; then
    if docker ps --format "{{.Names}}" 2>/dev/null | grep -q "^$RUSTFS_CONTAINER_NAME$"; then
        docker stop "$RUSTFS_CONTAINER_NAME" > /dev/null 2>&1
        docker rm "$RUSTFS_CONTAINER_NAME" > /dev/null 2>&1
        ok "RustFS container stopped and removed (docker)"
        container_stopped=true
    fi
fi

if [ "$container_stopped" != true ]; then
    info "No running RustFS container found (expected if already stopped)"
fi

# ── Clean temp data ────────────────────────────────────────────────────────
# Safety: only delete if under /tmp to avoid accidental destruction
clean_dir() {
    local dir="$1"
    local label="$2"
    if [[ "$CLEAN" != true ]]; then
        return
    fi
    if [[ "$dir" != /tmp/* ]]; then
        warn "Skipping '$label' data dir — not under /tmp ($dir)"
        return
    fi
    if [ -d "$dir" ]; then
        rm -rf "$dir" 2>/dev/null || true
        ok "Deleted: $dir"
    else
        info "Directory does not exist: $dir"
    fi
}

if [ "$CLEAN" = true ]; then
    clean_dir "$RUSTFS_DATA_DIR" "RustFS data"
    clean_dir "$RUSTFS_LOGS_DIR" "RustFS logs"
elif [ "$FORCE" = true ]; then
    info "Skipping data directory cleanup (use --clean to delete temp data)"
fi

# ── Summary ─────────────────────────────────────────────────────────────────
echo ""
ok "All services stopped. Goodbye!"
echo ""
