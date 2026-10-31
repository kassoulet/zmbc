#!/usr/bin/env bash
# ============================================================================
# up.sh — Launch the zmbc stack for local testing
#
# Starts four services:
#   1. RustFS        (S3-compatible object store) → http://localhost:9000
#      Console:                                   → http://localhost:9001
#   2. Farm          (Python FastAPI encode farm) → http://localhost:8000
#   3. Presign       (S3 upload relay)            → http://localhost:8001
#   4. Web           (Vite dev server)            → http://localhost:5173
#
# Everything this script starts lives inside this repository — RustFS runs
# as a podman container, the farm and presign relay are the Python backends
# under backend/, and the web dev server is the frontend under frontend/.
#
# Before any service starts, the frontend's build outputs are brought up to
# date, because nothing else does it:
#   - npm dependencies, when package-lock.json is newer than the installed tree
#   - crates/zmbc-decoder-wasm → frontend/zmbc-web-platform/pkg/
#   - crates/zmbc-encoder-wasm → frontend/zmbc-web-platform/pkg-encoder/
# Those two pkg dirs are gitignored artifacts that `vite.config.ts` aliases
# `zmbc-decoder-wasm` / `zmbc-encoder-wasm` to. `npm run dev` never regenerates
# them, so without this step a Rust change is simply absent from the running
# app and the dev server serves the previous build with no warning.
#
# Usage:
#   bash scripts/dev/up.sh          # from the repo root (cwd does not matter)
#
# Env:
#   ENV_FILE         Path to a .env with per-machine overrides
#                    (default: scripts/dev/.env, gitignored — copy
#                     scripts/dev/.env.example next to this script)
#   SKIP_WASM_BUILD=1   Skip the wasm rebuild (~3s when nothing changed).
#                       Only for a restart you know needs no Rust change.
#
# Ctrl+C stops everything and cleans up.
# ============================================================================
set -euo pipefail

# SCRIPT_DIR is this file's own directory; PROJECT_ROOT is the repo root two
# levels up (scripts/dev → scripts → root). The assertion below is deliberate:
# a bare relative hop silently resolves *outside* the checkout when the script
# moves, and every `cd "$PROJECT_ROOT/…"` below then targets the wrong tree.
# Fail loudly instead — if this script is relocated, update the `../..` and the
# check catches the mistake on the first run.
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
if [ ! -f "$PROJECT_ROOT/Cargo.toml" ]; then
    echo "up.sh: PROJECT_ROOT=$PROJECT_ROOT is not the repo root (no Cargo.toml)." >&2
    echo "up.sh: this script moved — fix the '../..' hop next to SCRIPT_DIR." >&2
    exit 1
fi
cd "$PROJECT_ROOT"

# ── .env support ────────────────────────────────────────────────────────────
# Load `.env` (gitignored, per-machine overrides) when present. Values there
# are read with the same `${VAR:-default}` fallbacks as the shell env, so an
# unset key simply uses the built-in default below. The canonical template
# lives in `.env.example` next to this script.
ENV_FILE="${ENV_FILE:-$SCRIPT_DIR/.env}"
if [ -f "$ENV_FILE" ]; then
    # shellcheck source=/dev/null
    set -a; . "$ENV_FILE"; set +a
    echo "[env]   Loaded $ENV_FILE"
fi

# ── Config ──────────────────────────────────────────────────────────────────
RUSTFS_CONTAINER_NAME="zmbv-rustfs"
RUSTFS_PORT_API=9000
RUSTFS_PORT_CONSOLE=9001
RUSTFS_ACCESS_KEY="${RUSTFS_ACCESS_KEY:-rustfsadmin}"
RUSTFS_SECRET_KEY="${RUSTFS_SECRET_KEY:-rustfsadmin}"
# Stable default (NOT under /tmp — this environment wipes /tmp, which
# silently empties the object store. Override per-machine as needed.)
RUSTFS_DATA_DIR="${RUSTFS_DATA_DIR:-$HOME/.local/share/zmbv-rustfs}"
RUSTFS_LOGS_DIR="${RUSTFS_LOGS_DIR:-$HOME/.local/state/zmbv-rustfs-logs}"
MEDIA_BUCKET="${MEDIA_BUCKET:-lowres-media-dev}"
UPLOAD_BUCKET="${UPLOAD_BUCKET:-upload.lowres.stream}"

FARM_PORT=8000
FARM_DIR="backend/zmbc-encode-farm"
FARM_CONFIG="${FARM_CONFIG:-${FARM_DIR}/config.yaml}"

PRESIGN_PORT=8001
PRESIGN_DIR="backend/zmbc-s3-presign"

WEB_PORT=5173
WEB_DIR="frontend/zmbc-web-platform"

VENV_DIR="$PROJECT_ROOT/backend/.venv"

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

    # Stop presign service
    if [ -n "${PRESIGN_PID:-}" ]; then
        kill "$PRESIGN_PID" 2>/dev/null || true
        wait "$PRESIGN_PID" 2>/dev/null || true
        ok "Presign service stopped (PID $PRESIGN_PID)"
    fi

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

    # Python
    if command -v python3 &>/dev/null; then
        info "Python: $(python3 --version 2>&1)"
    else
        err "python3 not found."
        ok_flag=false
    fi

    # Cargo — needed for the wasm artifacts the web app is aliased to, and
    # for the zmbc-inspect / zmbc-encoder binaries the presign relay shells out
    # to. Previously only reached deep inside start_presign, so a missing
    # toolchain failed several services in.
    if command -v cargo &>/dev/null; then
        info "Cargo: $(cargo --version 2>&1)"
    else
        err "cargo not found. Needed to build the wasm decoder/encoder and the"
        err "  zmbc-inspect / zmbc-encoder binaries."
        err "  Install: https://rustup.rs"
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
    local ports=("$RUSTFS_PORT_API" "$RUSTFS_PORT_CONSOLE" "$FARM_PORT" "$PRESIGN_PORT" "$WEB_PORT")
    local port_names=("RustFS API" "RustFS Console" "Farm" "Presign" "Webplayer")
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
  }, {
    "Effect": "Deny",
    "Principal": "*",
    "Action": "s3:GetObject",
    "Resource": "arn:aws:s3:::${bucket_name}/lowres-stream/incoming/*"
  }]
}
POLICY_EOF
)
        if curl -s -X PUT "${auth_args[@]}" \
            -H "Content-Type: application/json" \
            -d "$policy" \
            "${api_base}/${bucket_name}?policy" > /dev/null 2>&1; then
            ok "  Bucket policy set to public-read (incoming/ denied)"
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

# ── Venv setup ───────────────────────────────────────────────────────────────
setup_venv() {
    info "Setting up Python virtual environment…"

    if [ ! -d "$VENV_DIR" ]; then
        info "  Creating venv at $VENV_DIR…"
        python3 -m venv "$VENV_DIR"
        ok "  Venv created"
    else
        ok "  Venv already exists at $VENV_DIR"
    fi

    # Install/update deps (use explicit venv pip, no source/deactivate needed)
    info "  Installing farm dependencies…"
    "$VENV_DIR/bin/pip" install -r "$PROJECT_ROOT/$FARM_DIR/requirements.txt"
    ok "  Farm deps installed"

    info "  Installing presign service dependencies…"
    "$VENV_DIR/bin/pip" install -r "$PROJECT_ROOT/$PRESIGN_DIR/requirements.txt"
    ok "  Presign deps installed"
}

# ── Build encoder binaries (for farm & presign) ────────────────────────────────
build_encoder_binaries() {
    info "Building zmbc-encoder (needed for farm and META metadata stamping)…"
    (cd "$PROJECT_ROOT" && cargo build --release -p zmbc-encoder)
    local target_dir
    target_dir="$(cd "$PROJECT_ROOT" && cargo metadata --no-deps --format-version 1 | python3 -c 'import sys,json; print(json.load(sys.stdin)["target_directory"])')"
    export ZMBC_ENCODER_BIN="${target_dir}/release/zmbc-encoder"
    ok "zmbc-encoder built at ${ZMBC_ENCODER_BIN}"
}

# ── Service: Farm ───────────────────────────────────────────────────────────
start_farm() {
    info "Starting encode farm…"

    cd "$PROJECT_ROOT/$FARM_DIR"

    # $FARM_CONFIG defaults to a REPO-ROOT-relative path, but we have just cd'd
    # into $FARM_DIR — so it must be made absolute before anything opens it.
    # Getting this wrong is silent: load_config() falls back to DEFAULT_CONFIG,
    # and the farm runs on defaults while config.yaml is never read.
    local farm_config_abs
    case "$FARM_CONFIG" in
        /*) farm_config_abs="$FARM_CONFIG" ;;
        *)  farm_config_abs="$PROJECT_ROOT/$FARM_CONFIG" ;;
    esac
    if [ ! -f "$farm_config_abs" ]; then
        warn "  Farm config not found at $farm_config_abs — the farm will run on built-in defaults."
    fi

    # Read farm config for data_dir (use venv python3 so pyyaml is available)
    local farm_data_dir
    farm_data_dir=$("$VENV_DIR/bin/python3" -c "
import yaml
with open('$farm_config_abs') as f:
    cfg = yaml.safe_load(f) or {}
print(cfg.get('data_dir', './data'))
" 2>/dev/null || echo "./data")

    # Ensure farm data dirs exist
    mkdir -p "$farm_data_dir"/{incoming,working/{mkv,zmbc,av1},done/{mkv,zmbc,av1},failed/{mkv,zmbc,av1},logs,outputs/{youtube-upload,lowres-stream,av1-stream}}

    # Start farm in background with S3 env vars pointing to local RustFS
    export MEDIA_BASE_URL="http://localhost:${RUSTFS_PORT_API}"
    export MEDIA_BUCKET="${MEDIA_BUCKET}"
    export S3_ACCESS_KEY="${RUSTFS_ACCESS_KEY}"
    export S3_SECRET_KEY="${RUSTFS_SECRET_KEY}"
    export S3_REGION="${S3_REGION:-us-east-1}"
    export ZMBC_ENCODER_BIN="${ZMBC_ENCODER_BIN}"

    ZMBC_FARM_CONFIG="$farm_config_abs" \
    ZMBC_FARM_MULTI_RES="true" \
    ZMBC_FARM_FORCE_INTEGER_ZOOM="auto" \
    ZMBC_FARM_ZSTD_LEVEL="1" \
    "$VENV_DIR/bin/python3" app.py &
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

# ── Service: Presign (S3 upload relay) ──────────────────────────────────────
start_presign() {
    info "Starting S3 presigned POST relay service…"

    cd "$PROJECT_ROOT/$PRESIGN_DIR"

    # Start presign service in background with S3 env vars.
    # For local dev, the presign relay writes directly to the media bucket
    # (same bucket the CDN URL points to). In production these are separate.
    export S3_ACCESS_KEY="${RUSTFS_ACCESS_KEY}"
    export S3_SECRET_KEY="${RUSTFS_SECRET_KEY}"
    export S3_REGION="${S3_REGION:-us-east-1}"
    export S3_ENDPOINT_URL="http://localhost:${RUSTFS_PORT_API}"
    export UPLOAD_BUCKET="${MEDIA_BUCKET}"
    export OBJECT_KEY_PREFIX="lowres-stream/"
    export PORT="${PRESIGN_PORT}"
    # The presign relay's write endpoints are bearer-token gated (see
    # backend/zmbc-s3-presign). Dev uses a fixed local token; override via
    # PRESIGN_API_TOKEN. The web dev server must send the same value as
    # ZMBC_S3_UPLOAD_TOKEN (set in start_web).
    export PRESIGN_API_TOKEN="${PRESIGN_API_TOKEN:-dev-presign-token}"
    # Server-side thumbgrid generated alongside each validated
    # .zmbc — always 8 columns × N rows of 160×120 cells, every GOP
    # rendered (fixed geometry, no cap, no layout.json sidecar).
    export GENERATE_THUMBGRID="${GENERATE_THUMBGRID:-1}"
    export THUMBGRID_TIMEOUT_S="${THUMBGRID_TIMEOUT_S:-120}"
    # Server-side .zmbc validation before put_object — point the
    # relay at the release zmbc-inspect binary. Respect a user-supplied
    # override; otherwise build it (the cargo target dir may be
    # redirected via ~/.cargo/config.toml, so resolve it via cargo
    # metadata rather than assuming $PROJECT_ROOT/target).
    # A user-supplied override is honored only if it actually has the
    # `validate` subcommand; a stale binary (no validate) would reject
    # every valid upload with a misleading 422. Fall back otherwise.
    # Export it so the app.py child definitely inherits it even if the
    # user set a plain shell var rather than exporting.
    if [ -n "${ZMBC_INSPECT_BIN:-}" ] && "$ZMBC_INSPECT_BIN" validate --help >/dev/null 2>&1; then
        export ZMBC_INSPECT_BIN="${ZMBC_INSPECT_BIN}"
    elif command -v zmbc-inspect >/dev/null 2>&1 && zmbc-inspect validate --help >/dev/null 2>&1; then
        export ZMBC_INSPECT_BIN="$(command -v zmbc-inspect)"
    else
        info "  Building zmbc-inspect (needed for upload validation)…"
        # NOTE: start_presign has cd'd into $PRESIGN_DIR (a Python app
        # with no Cargo.toml) — cargo must run from the workspace root.
        (cd "$PROJECT_ROOT" && cargo build --release -p zmbc-inspect)
        local target_dir
        target_dir="$(cd "$PROJECT_ROOT" && cargo metadata --no-deps --format-version 1 | python3 -c 'import sys,json; print(json.load(sys.stdin)["target_directory"])')"
        export ZMBC_INSPECT_BIN="${target_dir}/release/zmbc-inspect"
    fi

    # Metadata stamping into .zmbc META chunks needs the release
    # zmbc-encoder binary (`tags set`). Same resolution logic as the
    # zmbc-inspect block above; a stale binary without `tags set` would
    # silently skip every stamp, so probe for the subcommand.
    if [ -n "${ZMBC_ENCODER_BIN:-}" ] && "$ZMBC_ENCODER_BIN" tags --help >/dev/null 2>&1; then
        export ZMBC_ENCODER_BIN="${ZMBC_ENCODER_BIN}"
    elif command -v zmbc-encoder >/dev/null 2>&1 && zmbc-encoder tags --help >/dev/null 2>&1; then
        export ZMBC_ENCODER_BIN="$(command -v zmbc-encoder)"
    else
        info "  Building zmbc-encoder (needed for META metadata stamping)…"
        (cd "$PROJECT_ROOT" && cargo build --release -p zmbc-encoder)
        local target_dir
        target_dir="$(cd "$PROJECT_ROOT" && cargo metadata --no-deps --format-version 1 | python3 -c 'import sys,json; print(json.load(sys.stdin)["target_directory"])')"
        export ZMBC_ENCODER_BIN="${target_dir}/release/zmbc-encoder"
    fi
    # STAMP_META=0 disables stamping entirely (dev escape hatch).
    export STAMP_META="${STAMP_META:-1}"

    "$VENV_DIR/bin/python3" app.py &
    PRESIGN_PID=$!
    cd "$PROJECT_ROOT"

    ok "Presign service starting on http://localhost:${PRESIGN_PORT} (PID $PRESIGN_PID)"

    # Wait for it to be ready
    info "Waiting for presign service to be ready…"
    local retries=15
    local i=0
    while [ $i -lt $retries ]; do
        if curl -s -o /dev/null -w "%{http_code}" "http://localhost:${PRESIGN_PORT}/health" 2>/dev/null | grep -q "200"; then
            ok "Presign service is ready"
            break
        fi
        sleep 1
        i=$((i + 1))
    done
    if [ $i -eq $retries ]; then
        warn "Presign service may not have started in time."
    fi
}

# ── Web dependencies ────────────────────────────────────────────────────────
# `node_modules` existing is not the same as it being current: pulling a
# commit that adds or bumps a dependency leaves the old tree in place, and a
# presence-only check never notices. npm writes `node_modules/.package-lock.json`
# on every install, so comparing it against `package-lock.json` is the cheap,
# standard staleness test — and avoids a network round trip on every launch.
setup_web_deps() {
    info "Checking webplayer npm dependencies…"
    cd "$PROJECT_ROOT/$WEB_DIR"

    if [ ! -d node_modules ] || [ ! -f node_modules/.package-lock.json ] \
        || [ package-lock.json -nt node_modules/.package-lock.json ]; then
        info "  Installing/updating npm dependencies…"
        # npm 10.9.8 (bundled with Node 22) crashes re-resolving this tree: a
        # "Cannot read properties of null (reading 'edgesOut')" stack from
        # arborist's #loadPeerSet on jsdom's optional `canvas` peer. Use npm 11
        # through npx when the installed one is older. Keep in sync with
        # scripts/dev/setup.sh install_web.
        local -a npm_cmd=(npm)
        local npm_major
        npm_major="$(npm --version 2>/dev/null | cut -d. -f1)"
        if [ "${npm_major:-0}" -lt 11 ]; then
            npm_cmd=(npx --yes npm@11)
            info "  npm ${npm_major:-?} cannot resolve this tree — using npm 11 via npx"
        fi
        "${npm_cmd[@]}" install
        ok "  npm dependencies up to date"
    else
        ok "  npm dependencies already current"
    fi

    cd "$PROJECT_ROOT"
}

# ── Frontend wasm artifacts ─────────────────────────────────────────────────
# The player and the upload portal reach the Rust crates through vite aliases
# (`vite.config.ts`: `zmbc-decoder-wasm` → `pkg/`, `zmbc-encoder-wasm` →
# `pkg-encoder/`). Both directories are gitignored build *outputs*, and
# nothing in `npm run dev` regenerates them — so before this step a Rust
# change stayed invisible to the running app until someone remembered to run
# `npm run build:wasm` by hand, and the dev server quietly served a stale
# decoder. That is not a hypothetical: it is how a decoder rebuilt at 13:21
# came to be serving sources last touched at 13:51.
#
# cargo and wasm-pack already decide what is stale — sources, dependency
# crates, Cargo.lock, feature flags — and a no-op rebuild costs ~1.5s each,
# so this runs unconditionally instead of second-guessing them with mtimes.
# Set SKIP_WASM_BUILD=1 for a fast restart you are certain needs nothing.
build_wasm() {
    if [ "${SKIP_WASM_BUILD:-0}" = "1" ]; then
        warn "SKIP_WASM_BUILD=1 — serving whatever is already in pkg/ and pkg-encoder/"
        warn "  Any Rust change since the last build will NOT be in the running app."
        return
    fi

    info "Building wasm artifacts (this is what makes Rust changes reach the app)…"
    cd "$PROJECT_ROOT/$WEB_DIR"

    info "  zmbc-decoder-wasm → pkg/ …"
    npm run build:wasm
    ok "  Decoder wasm up to date"

    info "  zmbc-encoder-wasm → pkg-encoder/ …"
    npm run build:wasm-encoder
    ok "  Encoder wasm up to date"

    cd "$PROJECT_ROOT"
}

# ── Service: Webplayer ──────────────────────────────────────────────────────
start_web() {
    info "Starting webplayer dev server…"

    cd "$PROJECT_ROOT/$WEB_DIR"

    # Set S3 env vars for the dev server to use
    export MEDIA_BASE_URL="http://localhost:${RUSTFS_PORT_API}"
    export MEDIA_BUCKET="${MEDIA_BUCKET}"
    export UPLOAD_BUCKET="${UPLOAD_BUCKET}"
    export S3_ACCESS_KEY="${RUSTFS_ACCESS_KEY}"
    export S3_SECRET_KEY="${RUSTFS_SECRET_KEY}"
    export S3_REGION="${S3_REGION:-us-east-1}"
    export ZMBC_S3_UPLOAD_URL="http://localhost:${PRESIGN_PORT}/"
    export ZMBC_S3_UPLOAD_TOKEN="${PRESIGN_API_TOKEN:-dev-presign-token}"
    export ZMBC_CDN_BASE_URL="http://localhost:${RUSTFS_PORT_API}/${MEDIA_BUCKET}"

    # Start Vite in foreground (this blocks until Ctrl+C)
    info "Webplayer starting on http://localhost:${WEB_PORT}"
    echo ""
    echo -e "${GREEN}━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━${NC}"
    echo -e "${GREEN}  All services running!${NC}"
    echo -e "${GREEN}  ───────────────────────────────${NC}"
    echo -e "  RustFS API:     ${CYAN}http://localhost:${RUSTFS_PORT_API}${NC}"
    echo -e "  RustFS Console: ${CYAN}http://localhost:${RUSTFS_PORT_CONSOLE}${NC}"
    echo -e "  Farm:           ${CYAN}http://localhost:${FARM_PORT}${NC}"
    echo -e "  Presign relay:  ${CYAN}http://localhost:${PRESIGN_PORT}${NC}"
    echo -e "  Webplayer:      ${CYAN}http://localhost:${WEB_PORT}${NC}"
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
echo -e "${GREEN}║    zmbc — local stack (RustFS + farm + presign + web)  ║${NC}"
echo -e "${GREEN}╚═══════════════════════════════════════════════════╝${NC}"
echo ""

check_prereqs
# Build the frontend's Rust artifacts BEFORE bringing any service up: a
# compile error should surface in seconds, not after a 30-90s wait for RustFS
# to initialise IAM and three more services to come up behind it.
setup_web_deps
build_wasm
setup_venv
build_encoder_binaries
start_rustfs
start_farm
start_presign
start_web
