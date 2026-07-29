#!/usr/bin/env bash
# ============================================================================
# up.sh — Launch local zmbc.stream development infrastructure
#
# Starts three services:
#   1. RustFS (S3-compatible object store) → http://localhost:9000
#      Console:                            → http://localhost:9001
#   2. Farm   (Python FastAPI encode farm) → http://localhost:8000
#   3. Web    (Vite dev server)            → http://localhost:5173
#
# Usage:
#   bash scripts/local/up.sh
#
# Ctrl+C stops everything and cleans up.
# ============================================================================
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
PROJECT_ROOT="$SCRIPT_DIR"
cd "$PROJECT_ROOT"

# ── Config ──────────────────────────────────────────────────────────────────
RUSTFS_CONTAINER_NAME="zmbv-rustfs"
RUSTFS_PORT_API=9000
RUSTFS_PORT_CONSOLE=9001
RUSTFS_ACCESS_KEY="${RUSTFS_ACCESS_KEY:-rustfsadmin}"
RUSTFS_SECRET_KEY="${RUSTFS_SECRET_KEY:-rustfsadmin}"
RUSTFS_DATA_DIR="${RUSTFS_DATA_DIR:-/tmp/zmbv-rustfs-data}"
RUSTFS_LOGS_DIR="${RUSTFS_LOGS_DIR:-/tmp/zmbv-rustfs-logs}"
MEDIA_BUCKET="${MEDIA_BUCKET:-media.zmbc.stream}"
UPLOAD_BUCKET="${UPLOAD_BUCKET:-upload.zmbc.stream}"

FARM_PORT=8000
FARM_DIR="zmbc-encode-farm"
FARM_CONFIG="${FARM_CONFIG:-${FARM_DIR}/config.yaml}"

WEB_PORT=5173
WEB_DIR="zmbc-web-player"

# ── Colors ──────────────────────────────────────────────────────────────────
RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
CYAN='\033[0;36m'
NC='\033[0m' # No Color

info()  { echo -e "${CYAN}[info]${NC}  $*"; }
ok()    { echo -e "${GREEN}[ok]${NC}    $*"; }
warn()  { echo -e "${YELLOW}[warn]${NC}  $*"; }
err()   { echo -e "${RED}[err]${NC}   $*" >&2; }

# ── Cleanup handler ────────────────────────────────────────────────────────
cleanup() {
    local exit_code=$?
    echo ""
    info "Shutting down local infrastructure…"

    # Stop farm
    if [ -n "${FARM_PID:-}" ]; then
        kill "$FARM_PID" 2>/dev/null || true
        wait "$FARM_PID" 2>/dev/null || true
        ok "Farm stopped (PID $FARM_PID)"
    fi

    # Stop RustFS
    if command -v podman &>/dev/null; then
        podman stop "$RUSTFS_CONTAINER_NAME" 2>/dev/null && ok "RustFS container stopped (podman)" || true
        podman rm "$RUSTFS_CONTAINER_NAME" 2>/dev/null || true
    elif command -v docker &>/dev/null; then
        docker stop "$RUSTFS_CONTAINER_NAME" 2>/dev/null && ok "RustFS container stopped (docker)" || true
        docker rm "$RUSTFS_CONTAINER_NAME" 2>/dev/null || true
    fi

    # Clean up temp dirs (only if they're under /tmp)
    if [[ "$RUSTFS_DATA_DIR" == /tmp/* ]] && [ -d "$RUSTFS_DATA_DIR" ]; then
        rm -rf "$RUSTFS_DATA_DIR" 2>/dev/null || true
    fi
    if [[ "$RUSTFS_LOGS_DIR" == /tmp/* ]] && [ -d "$RUSTFS_LOGS_DIR" ]; then
        rm -rf "$RUSTFS_LOGS_DIR" 2>/dev/null || true
    fi

    if [ $exit_code -eq 0 ] || [ $exit_code -eq 130 ]; then
        echo ""
        ok "All services stopped. Goodbye!"
    fi
}
trap cleanup EXIT INT TERM

# ── Pre-flight checks ──────────────────────────────────────────────────────
check_prereqs() {
    local ok_flag=true

    # Container runtime (only podman — user explicitly requested it)
    if command -v podman &>/dev/null; then
        CONTAINER_CMD="podman"
        info "Container runtime: podman"
    else
        err "podman not found. The user requested podman-based infra."
        err "  Install: https://podman.io/getting-started/installation"
        ok_flag=false
    fi

    # Python + deps
    if command -v python3 &>/dev/null; then
        info "Python: $(python3 --version 2>&1)"
        if ! python3 -c "import uvicorn" 2>/dev/null; then
            warn "uvicorn not found. Install farm deps:"
            warn "  pip install -r ${FARM_DIR}/requirements.txt"
            ok_flag=false
        fi
    else
        err "python3 not found."
        ok_flag=false
    fi

    # Node + npm
    if command -v node &>/dev/null; then
        info "Node: $(node --version 2>&1)"
    else
        err "node not found. Install Node >= 18."
        ok_flag=false
    fi
    if command -v npm &>/dev/null; then
        info "npm: $(npm --version 2>&1)"
    else
        err "npm not found."
        ok_flag=false
    fi

    # curl must support --aws-sigv4 (curl ≥ 7.75) for S3 bucket setup
    # Note: --version doesn't list this feature; check --help all instead.
    if curl --help all | grep -q aws-sigv4; then
        info "curl supports --aws-sigv4 — will auto-configure S3 bucket"
    else
        warn "curl is too old for --aws-sigv4 (need ≥ 7.75). Bucket setup will be manual."
    fi

    # Port collision checks
    local ports=("$RUSTFS_PORT_API" "$RUSTFS_PORT_CONSOLE" "$FARM_PORT" "$WEB_PORT")
    local port_names=("RustFS API" "RustFS Console" "Farm" "Webplayer")
    for i in "${!ports[@]}"; do
        local port="${ports[$i]}"
        local name="${port_names[$i]}"
        if command -v ss &>/dev/null; then
            if ss -tlnp "sport = :$port" 2>/dev/null | grep -q LISTEN; then
                warn "Port $port ($name) is already in use. Service may fail to start."
            fi
        elif command -v lsof &>/dev/null; then
            if lsof -ti "tcp:$port" &>/dev/null; then
                warn "Port $port ($name) is already in use. Service may fail to start."
            fi
        fi
    done

    if [ "$ok_flag" = false ]; then
        exit 1
    fi
}

# ── Service: RustFS ─────────────────────────────────────────────────────────
start_rustfs() {
    info "Starting RustFS S3-compatible object store…"

    # Create data + logs directories
    mkdir -p "$RUSTFS_DATA_DIR"
    mkdir -p "$RUSTFS_LOGS_DIR"

    # Set ownership to RustFS container user (UID:GID 10001:10001)
    # podman's :Z flag handles SELinux relabeling automatically.
    if command -v podman &>/dev/null && podman info 2>/dev/null | grep -q rootless; then
        # Rootless podman: allow the container user to write
        chmod -R 755 "$RUSTFS_DATA_DIR" "$RUSTFS_LOGS_DIR" 2>/dev/null || true
    fi

    # Remove any existing container with the same name
    $CONTAINER_CMD rm -f "$RUSTFS_CONTAINER_NAME" 2>/dev/null || true

    # Run RustFS via podman
    # NOTE: Single-volume mode (no RUSTFS_VOLUMES) for local dev — RustFS's
    # erasure-coded multi-volume mode requires distinct physical disks.
    $CONTAINER_CMD run -d --name "$RUSTFS_CONTAINER_NAME" \
        -p "$RUSTFS_PORT_API:9000" \
        -p "$RUSTFS_PORT_CONSOLE:9001" \
        -e "RUSTFS_ACCESS_KEY=$RUSTFS_ACCESS_KEY" \
        -e "RUSTFS_SECRET_KEY=$RUSTFS_SECRET_KEY" \
        -v "$RUSTFS_DATA_DIR:/data:Z,U" \
        -v "$RUSTFS_LOGS_DIR:/app/logs:Z,U" \
        docker.io/rustfs/rustfs:latest \
        > /dev/null

    ok "RustFS starting on http://localhost:${RUSTFS_PORT_API} (console: http://localhost:${RUSTFS_PORT_CONSOLE})"

    # Wait for RustFS to be ready
    # RustFS returns 503 "Service not ready" during IAM initialization;
    # we first wait for ANY HTTP response (not connection refused),
    # then wait for a non-503 response to confirm full readiness.
    info "Waiting for RustFS to be ready…"
    info "  This may take 30-90s on first start (VFS storage driver)."
    local retries=120
    local i=0
    local alive=false
    while [ $i -lt $retries ]; do
        local code
        code=$(curl -s -o /dev/null -w "%{http_code}" "http://localhost:${RUSTFS_PORT_API}/" 2>/dev/null) || code="000"
        if [ "$code" != "000" ]; then
            if [ "$alive" = false ]; then
                alive=true
                info "  RustFS accepting connections (HTTP $code), waiting for full readiness…"
            fi
            if [ "$code" != "503" ]; then
                ok "RustFS is ready (HTTP $code)"
                break
            fi
        fi
        # Heartbeat every 30s so the user doesn't think it's hung
        if [ $((i % 30)) -eq 0 ] && [ $i -gt 0 ]; then
            info "  still waiting... (${i}s) — RustFS initializing IAM"
        fi
        sleep 1
        i=$((i + 1))
    done
    if [ $i -eq $retries ]; then
        err "RustFS failed to start within ${retries}s"
        err "Check logs: $CONTAINER_CMD logs $RUSTFS_CONTAINER_NAME"
        exit 1
    fi

    # Configure buckets
    setup_buckets
}

setup_buckets() {
    local api_base="http://localhost:${RUSTFS_PORT_API}"
    local auth_args=(--aws-sigv4 "aws:amz:${S3_REGION:-us-east-1}:s3" --user "${RUSTFS_ACCESS_KEY}:${RUSTFS_SECRET_KEY}")

    for bucket_name in "$MEDIA_BUCKET" "$UPLOAD_BUCKET"; do
        info "Setting up S3 bucket '${bucket_name}'…"

        # ── Create bucket ────────────────────────────────────────────
        info "  Creating bucket '${bucket_name}'…"
        if curl -s -X PUT "${auth_args[@]}" "${api_base}/${bucket_name}" > /dev/null 2>&1; then
            ok "  Bucket '${bucket_name}' created"
        else
            warn "  Could not create bucket (may already exist — that's fine)."
        fi

        # ── Set public-read bucket policy ────────────────────────────
        info "  Setting public-read bucket policy…"
        local policy
        policy=$(cat <<POLICY_EOF
{
  "Version": "2012-10-17",
  "Statement": [{
    "Effect": "Allow",
    "Principal": "*",
    "Action": "s3:GetObject",
    "Resource": "arn:aws:s3:::${bucket_name}/*"
  }]
}
POLICY_EOF
)
        if curl -s -X PUT "${auth_args[@]}" \
            -H "Content-Type: application/json" \
            -d "$policy" \
            "${api_base}/${bucket_name}?policy" > /dev/null 2>&1; then
            ok "  Bucket policy set to public-read"
        else
            warn "  Could not set bucket policy (RustFS may use a different mechanism)."
        fi

        # ── Set CORS policy ──────────────────────────────────────────
        info "  Setting CORS policy…"
        local cors_xml
        cors_xml=$(cat <<'CORS_XML'
<?xml version="1.0" encoding="UTF-8"?>
<CORSConfiguration xmlns="http://s3.amazonaws.com/doc/2006-03-01/">
  <CORSRule>
    <AllowedOrigin>*</AllowedOrigin>
    <AllowedMethod>GET</AllowedMethod>
    <AllowedMethod>HEAD</AllowedMethod>
    <AllowedMethod>PUT</AllowedMethod>
    <AllowedMethod>POST</AllowedMethod>
    <AllowedHeader>*</AllowedHeader>
    <ExposeHeader>Accept-Ranges</ExposeHeader>
    <ExposeHeader>Content-Range</ExposeHeader>
    <ExposeHeader>Content-Length</ExposeHeader>
  </CORSRule>
</CORSConfiguration>
CORS_XML
)
        if curl -s -X PUT "${auth_args[@]}" \
            -H "Content-Type: application/xml" \
            -d "$cors_xml" \
            "${api_base}/${bucket_name}?cors" > /dev/null 2>&1; then
            ok "  CORS policy applied"
        else
            warn "  Could not set CORS policy (RustFS may not support this API)."
            warn "  If the upload portal shows CORS errors, configure CORS manually:"
            warn "    https://docs.aws.amazon.com/AmazonS3/latest/userguide/cors.html"
        fi

        # ── Verify ───────────────────────────────────────────────────
        info "  Verifying bucket access…"
        if curl -s -o /dev/null -w "%{http_code}" "${api_base}/${bucket_name}" 2>/dev/null | grep -q "200\|403"; then
            ok "Bucket '${bucket_name}' is accessible"
        else
            warn "  Bucket may not be fully configured yet."
        fi

        echo ""
    done

    ok "S3 bucket setup complete."
}

# ── Service: Farm ───────────────────────────────────────────────────────────
start_farm() {
    info "Starting encode farm…"

    cd "$PROJECT_ROOT/$FARM_DIR"

    # Read farm config for data_dir
    local farm_data_dir
    farm_data_dir=$(python3 -c "
import yaml
with open('$FARM_CONFIG') as f:
    cfg = yaml.safe_load(f) or {}
print(cfg.get('data_dir', './data'))
" 2>/dev/null || echo "./data")

    # Ensure farm data dirs exist
    mkdir -p "$farm_data_dir"/{incoming,working/{mkv,zmbc},done/{mkv,zmbc},failed/{mkv,zmbc},logs,outputs/{youtube-upload,zmbc-tv}}

    # Start farm in background with S3 env vars pointing to local RustFS
    export MEDIA_BASE_URL="http://localhost:${RUSTFS_PORT_API}"
    export MEDIA_BUCKET="${MEDIA_BUCKET}"
    export S3_ACCESS_KEY="${RUSTFS_ACCESS_KEY}"
    export S3_SECRET_KEY="${RUSTFS_SECRET_KEY}"
    export S3_REGION="${S3_REGION:-us-east-1}"

    ZMBC_FARM_CONFIG="$FARM_CONFIG" \
    ZMBC_FARM_MULTI_RES="true" \
    ZMBC_FARM_FORCE_INTEGER_ZOOM="true" \
    ZMBC_FARM_ZSTD_LEVEL="1" \
    python3 app.py &
    FARM_PID=$!
    cd "$PROJECT_ROOT"

    ok "Farm starting on http://localhost:${FARM_PORT} (PID $FARM_PID)"

    # Wait for farm to be ready
    info "Waiting for farm to be ready…"
    local retries=30
    local i=0
    while [ $i -lt $retries ]; do
        if curl -s -o /dev/null -w "%{http_code}" "http://localhost:${FARM_PORT}/" 2>/dev/null | grep -q "200\|302"; then
            ok "Farm is ready"
            break
        fi
        sleep 1
        i=$((i + 1))
    done
    if [ $i -eq $retries ]; then
        warn "Farm may not have started in time. Check logs in $farm_data_dir/logs/"
    fi
}

# ── Service: Webplayer ──────────────────────────────────────────────────────
start_web() {
    info "Starting webplayer dev server…"

    cd "$PROJECT_ROOT/$WEB_DIR"

    # Ensure npm dependencies are installed
    if [ ! -d "node_modules" ]; then
        info "Installing npm dependencies…"
        npm install
    fi

    # Set S3 env vars for the dev server to use
    export MEDIA_BASE_URL="http://localhost:${RUSTFS_PORT_API}"
    export MEDIA_BUCKET="${MEDIA_BUCKET}"
    export UPLOAD_BUCKET="${UPLOAD_BUCKET}"
    export S3_ACCESS_KEY="${RUSTFS_ACCESS_KEY}"
    export S3_SECRET_KEY="${RUSTFS_SECRET_KEY}"
    export S3_REGION="${S3_REGION:-us-east-1}"
    export ZMBC_S3_UPLOAD_URL="http://localhost:${RUSTFS_PORT_API}/${UPLOAD_BUCKET}"
    export ZMBC_CDN_BASE_URL="http://localhost:${RUSTFS_PORT_API}/${MEDIA_BUCKET}"

    # Start Vite in foreground (this blocks until Ctrl+C)
    info "Webplayer starting on http://localhost:${WEB_PORT}"
    echo ""
    echo -e "${GREEN}━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━${NC}"
    echo -e "${GREEN}  All services running!${NC}"
    echo -e "${GREEN}  ───────────────────────────────${NC}"
    echo -e "  RustFS API:  ${CYAN}http://localhost:${RUSTFS_PORT_API}${NC}"
    echo -e "  RustFS Console: ${CYAN}http://localhost:${RUSTFS_PORT_CONSOLE}${NC}"
    echo -e "  Farm:        ${CYAN}http://localhost:${FARM_PORT}${NC}"
    echo -e "  Webplayer:   ${CYAN}http://localhost:${WEB_PORT}${NC}"
    echo -e "${GREEN}━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━${NC}"
    echo ""
    echo -e "  RustFS credentials: ${YELLOW}${RUSTFS_ACCESS_KEY} / ${RUSTFS_SECRET_KEY}${NC}"
    echo -e "  Media bucket:       ${YELLOW}${MEDIA_BUCKET}${NC}"
    echo -e "  Upload bucket:      ${YELLOW}${UPLOAD_BUCKET}${NC}"
    echo ""
    echo -e "  Press ${RED}Ctrl+C${NC} to stop all services."
    echo ""

    npm run dev
}

# ── Main ────────────────────────────────────────────────────────────────────
echo ""
echo -e "${GREEN}╔═══════════════════════════════════════════════════╗${NC}"
echo -e "${GREEN}║    zmbc.stream — Local Dev Infra (RustFS + podman)   ║${NC}"
echo -e "${GREEN}╚═══════════════════════════════════════════════════╝${NC}"
echo ""

check_prereqs
start_rustfs
start_farm
start_web
