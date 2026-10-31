#!/usr/bin/env bash
# ============================================================================
# setup.sh — Install all dependencies and compile every project in the ZMBC
#            Video Platform monorepo.
#
# Usage:
#   bash scripts/dev/setup.sh            # full setup (build everything)
#   bash scripts/dev/setup.sh --check    # dry-run: report what would be done
#   bash scripts/dev/setup.sh --rust     # Rust workspace only
#   bash scripts/dev/setup.sh --wasm     # WASM packages only
#   bash scripts/dev/setup.sh --web      # Frontend (npm + Vite build) only
#   bash scripts/dev/setup.sh --python   # Python backends (venv + deps) only
#   bash scripts/dev/setup.sh --release  # build Rust crates with --release
#
# Idempotent — safe to run repeatedly.  Skips steps that are already
# up-to-date when possible.
# ============================================================================
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
PROJECT_ROOT="$SCRIPT_DIR"
cd "$PROJECT_ROOT"

# ── Colour helpers ──────────────────────────────────────────────────────────
RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
CYAN='\033[0;36m'
BOLD='\033[1m'
NC='\033[0m' # No Color

info()   { echo -e "${CYAN}[info]${NC}  $*"; }
ok()     { echo -e "${GREEN}[ok]${NC}    $*"; }
warn()   { echo -e "${YELLOW}[warn]${NC}  $*"; }
err()    { echo -e "${RED}[err]${NC}   $*" >&2; }
header() { echo -e "\n${BOLD}${GREEN}═══ $* ═══${NC}\n"; }

# ── Parse flags ─────────────────────────────────────────────────────────────
MODE_FULL=true
MODE_RUST=false
MODE_WASM=false
MODE_WEB=false
MODE_PYTHON=false
MODE_CHECK=false
CARGO_PROFILE=""
WASM_RELEASE_FLAG="--dev"  # wasm-pack default; overridden by --release

while [[ $# -gt 0 ]]; do
    case "$1" in
        --check)     MODE_CHECK=true; MODE_FULL=false ;;
        --rust)      MODE_RUST=true; MODE_FULL=false ;;
        --wasm)      MODE_WASM=true; MODE_FULL=false ;;
        --web)       MODE_WEB=true; MODE_FULL=false ;;
        --python)    MODE_PYTHON=true; MODE_FULL=false ;;
        --release)   CARGO_PROFILE="--release"; WASM_RELEASE_FLAG="--release" ;;
        -h|--help)
            echo "Usage: bash scripts/dev/setup.sh [FLAGS]"
            echo ""
            echo "Flags:"
            echo "  --check      Dry-run: report what would be installed/built"
            echo "  --rust       Rust workspace only (cargo build)"
            echo "  --wasm       WASM packages only (wasm-pack build)"
            echo "  --web        Frontend only (npm install + vite build)"
            echo "  --python     Python backends only (venv + pip install)"
            echo "  --release    Build Rust crates with --release profile"
            echo ""
            echo "With no flags, runs the full setup (all four scopes)."
            exit 0
            ;;
        *) err "Unknown flag: $1"; exit 1 ;;
    esac
    shift
done

if $MODE_CHECK; then
    info "Dry-run mode — nothing will be installed or built."
fi

# ── Helper: run a step, or echo it in --check mode ──────────────────────────
run() {
    if $MODE_CHECK; then
        echo -e "  ${YELLOW}[check]${NC} would run: ${CYAN}$*${NC}"
    else
        "$@"
    fi
}

# ════════════════════════════════════════════════════════════════════════════
# 1. System dependencies
# ════════════════════════════════════════════════════════════════════════════
install_system_deps() {
    header "1/5 — System dependencies"

    local os_name
    os_name="$(uname -s)"

    if [[ "$os_name" != "Linux" ]]; then
        warn "Not Linux (detected: $os_name)."
        warn "System package installation only supported on Debian/Ubuntu."
        warn "Skipping system-dependency step — install equivalents manually."
        warn "See docs/DEPS.md §F for the required packages."
        echo ""
        return
    fi

    # Check for apt-get
    if ! command -v apt-get &>/dev/null; then
        warn "apt-get not found — not a Debian/Ubuntu system?"
        warn "Install the equivalent packages listed in docs/DEPS.md §F."
        echo ""
        return
    fi

    # Packages required for the desktop player (eframe/egui + cpal) + ffmpeg
    local PACKAGES=(
        libx11-dev
        libxkbcommon-dev
        libwayland-dev
        libfontconfig1-dev
        libfreetype-dev
        libssl-dev
        libgtk-3-dev
        libasound2-dev
        ffmpeg
    )

    local missing=()
    for pkg in "${PACKAGES[@]}"; do
        # ffmpeg may be installed outside apt (snap, manual compile) —
        # use command -v to detect it regardless of packaging method.
        if [[ "$pkg" == "ffmpeg" ]]; then
            if command -v ffmpeg &>/dev/null; then
                ok "Found: ffmpeg ($(ffmpeg -version 2>&1 | head -1))"
            else
                warn "Missing: ffmpeg"
                missing+=("$pkg")
            fi
        elif dpkg -s "$pkg" &>/dev/null; then
            ok "Found: $pkg"
        else
            warn "Missing: $pkg"
            missing+=("$pkg")
        fi
    done

    if [[ ${#missing[@]} -eq 0 ]]; then
        ok "All system packages present."
        echo ""
        return
    fi

    if $MODE_CHECK; then
        info "Would install ${#missing[@]} system packages: ${missing[*]}"
        echo ""
        return
    fi

    info "Installing ${#missing[@]} missing system packages (may need sudo)…"
    info "  Packages: ${missing[*]}"
    sudo apt-get update -qq
    sudo apt-get install -y -qq "${missing[@]}"
    ok "System packages installed."
    echo ""
}

# ════════════════════════════════════════════════════════════════════════════
# 2. Rust toolchain + cargo build
# ════════════════════════════════════════════════════════════════════════════
install_rust() {
    header "2/5 — Rust workspace"

    # ── 2a. rustup ────────────────────────────────────────────────────────
    if ! command -v rustup &>/dev/null; then
        err "rustup not found. Install it from https://rustup.rs"
        err "  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh"
        exit 1
    fi
    local rust_ver
    rust_ver="$(rustc --version 2>/dev/null || echo "none")"
    info "Rust: $rust_ver"

    # The pinned toolchain from rust-toolchain.toml (1.97.0)
    info "Ensuring pinned toolchain is installed…"
    run rustup show active-toolchain
    if ! $MODE_CHECK; then
        rustup component add rustfmt clippy 2>/dev/null || true
    fi
    ok "Rust toolchain ready."

    # ── 2b. wasm32 target ─────────────────────────────────────────────────
    info "Checking wasm32-unknown-unknown target…"
    if ! $MODE_CHECK; then
        if rustup target list --installed | grep -q wasm32-unknown-unknown; then
            ok "wasm32-unknown-unknown target installed."
        else
            info "Adding wasm32-unknown-unknown target…"
            run rustup target add wasm32-unknown-unknown
            ok "wasm32-unknown-unknown target added."
        fi
    fi

    # ── 2c. Cargo build (workspace) ──────────────────────────────────────
    info "Building Rust workspace (cargo build $CARGO_PROFILE --workspace --all-targets)…"
    if $MODE_CHECK; then
        info "Would run: cargo build $CARGO_PROFILE --workspace --all-targets"
    else
        run cargo build $CARGO_PROFILE --workspace --all-targets
        ok "Rust workspace built."
    fi

    # ── 2d. sccache hint (optional, not installed) ──────────────────────
    if ! command -v sccache &>/dev/null; then
        warn "sccache not found.  Consider installing for faster CI rebuilds:"
        warn "  cargo install sccache --locked"
    fi

    echo ""
}

# ════════════════════════════════════════════════════════════════════════════
# 3. wasm-pack + WASM builds
# ════════════════════════════════════════════════════════════════════════════
install_wasm() {
    header "3/5 — WASM packages"

    # ── 3a. wasm-pack ──────────────────────────────────────────────────────
    if command -v wasm-pack &>/dev/null; then
        ok "wasm-pack found: $(wasm-pack --version 2>&1)"
    else
        if $MODE_CHECK; then
            warn "wasm-pack not found — would install via cargo."
        else
            info "Installing wasm-pack via cargo…"
            # Ensure ~/.cargo/bin is on PATH so the post-install check works
            export PATH="$HOME/.cargo/bin:$PATH"
            run cargo install wasm-pack --locked
            ok "wasm-pack installed: $(wasm-pack --version 2>&1)"
        fi
    fi

    # ── 3b. zmbc-decoder-wasm ──────────────────────────────────────────────
    local decoder_out="$PROJECT_ROOT/frontend/zmbc-web-platform/pkg"
    local dev_decoder_out="$PROJECT_ROOT/frontend/zmbc-web-platform/pkg-dev"
    # ── 3b. zmbc-decoder-wasm ──────────────────────────────────────────────
    # Build release variant only when --release is active; otherwise dev.
    # wasm-pack's default profile is --dev, so we always pass a profile flag.
    info "Building zmbc-decoder-wasm ($WASM_RELEASE_FLAG) → $decoder_out"
    if $MODE_CHECK; then
        info "Would run: wasm-pack build crates/zmbc-decoder-wasm $WASM_RELEASE_FLAG --no-opt --target web --out-dir $decoder_out"
    else
        run wasm-pack build crates/zmbc-decoder-wasm \
            $WASM_RELEASE_FLAG --no-opt \
            --target web --out-dir "$decoder_out"
        ok "zmbc-decoder-wasm built (pkg/)."
    fi

    info "Building zmbc-decoder-wasm (--dev) → $dev_decoder_out"
    if $MODE_CHECK; then
        info "Would run: wasm-pack build crates/zmbc-decoder-wasm --dev --target web --out-dir $dev_decoder_out"
    else
        run wasm-pack build crates/zmbc-decoder-wasm \
            --dev --target web --out-dir "$dev_decoder_out"
        ok "zmbc-decoder-wasm built (pkg-dev/)."
    fi

    # ── 3c. zmbc-encoder-wasm (not in workspace — wasm32-only) ────────────
    local encoder_out="$PROJECT_ROOT/frontend/zmbc-web-platform/pkg-encoder"
    local dev_encoder_out="$PROJECT_ROOT/frontend/zmbc-web-platform/pkg-encoder-dev"
    info "Building zmbc-encoder-wasm ($WASM_RELEASE_FLAG) → $encoder_out"
    if $MODE_CHECK; then
        info "Would run: wasm-pack build crates/zmbc-encoder-wasm $WASM_RELEASE_FLAG --no-opt --target web --out-dir $encoder_out"
    else
        run wasm-pack build crates/zmbc-encoder-wasm \
            $WASM_RELEASE_FLAG --no-opt \
            --target web --out-dir "$encoder_out"
        ok "zmbc-encoder-wasm built (pkg-encoder/)."
    fi

    info "Building zmbc-encoder-wasm (--dev) → $dev_encoder_out"
    if $MODE_CHECK; then
        info "Would run: wasm-pack build crates/zmbc-encoder-wasm --dev --target web --out-dir $dev_encoder_out"
    else
        run wasm-pack build crates/zmbc-encoder-wasm \
            --dev --target web --out-dir "$dev_encoder_out"
        ok "zmbc-encoder-wasm built (pkg-encoder-dev/)."
    fi

    echo ""
}

# ════════════════════════════════════════════════════════════════════════════
# 4. Python backends (venv + pip install)
# ════════════════════════════════════════════════════════════════════════════
install_python() {
    header "4/5 — Python backends"

    if ! command -v python3 &>/dev/null; then
        err "python3 not found. Install Python >= 3.9."
        exit 1
    fi
    info "Python: $(python3 --version 2>&1)"

    local VENV_DIR="$PROJECT_ROOT/backend/.venv"

    if [ ! -d "$VENV_DIR" ]; then
        info "Creating Python venv at $VENV_DIR…"
        if $MODE_CHECK; then
            info "Would run: python3 -m venv $VENV_DIR"
        else
            run python3 -m venv "$VENV_DIR"
            ok "Venv created."
        fi
    else
        ok "Venv already exists at $VENV_DIR"
    fi

    # Farm deps
    info "Installing farm dependencies (zmbc-encode-farm)…"
    if $MODE_CHECK; then
        info "Would run: $VENV_DIR/bin/pip install -r backend/zmbc-encode-farm/requirements.txt"
    else
        run "$VENV_DIR/bin/pip" install -r "$PROJECT_ROOT/backend/zmbc-encode-farm/requirements.txt"
        ok "Farm deps installed."
    fi

    # Presign relay deps
    info "Installing presign relay dependencies (zmbc-s3-presign)…"
    if $MODE_CHECK; then
        info "Would run: $VENV_DIR/bin/pip install -r backend/zmbc-s3-presign/requirements.txt"
    else
        run "$VENV_DIR/bin/pip" install -r "$PROJECT_ROOT/backend/zmbc-s3-presign/requirements.txt"
        ok "Presign deps installed."
    fi

    echo ""
}

# ════════════════════════════════════════════════════════════════════════════
# 5. Frontend (Node + npm + build)
# ════════════════════════════════════════════════════════════════════════════
install_web() {
    header "5/5 — Frontend"

    if ! command -v node &>/dev/null; then
        err "node not found. Install Node >= 18."
        exit 1
    fi
    info "Node: $(node --version 2>&1)"
    info "npm:  $(npm --version 2>&1)"

    if ! command -v npm &>/dev/null; then
        err "npm not found. Install Node >= 18 (npm ships with it)."
        exit 1
    fi
    info "Package manager: npm ($(npm --version 2>&1))"

    # npm 10.9.8 — the version bundled with Node 22 — cannot re-resolve these
    # trees: arborist throws "Cannot read properties of null (reading
    # 'edgesOut')" in #loadPeerSet while handling jsdom's optional `canvas`
    # peer. `npm ci` survives it, but `npm install` does not, so an older npm
    # is routed through npm 11 via npx instead of dying on an unreadable stack
    # trace. Keep in sync with scripts/dev/up.sh setup_web_deps.
    local -a npm_cmd=(npm)
    local npm_major
    npm_major="$(npm --version 2>/dev/null | cut -d. -f1)"
    if [ "${npm_major:-0}" -lt 11 ]; then
        npm_cmd=(npx --yes npm@11)
        info "npm ${npm_major:-?} cannot resolve these trees — using npm 11 via npx"
    fi

    # ── 5a. zmbc-web-player-shared ─────────────────────────────────────────
    info "Installing zmbc-web-player-shared deps…"
    if $MODE_CHECK; then
        info "Would run: cd frontend/zmbc-web-player-shared && ${npm_cmd[*]} install"
    else
        (cd "$PROJECT_ROOT/frontend/zmbc-web-player-shared" && run "${npm_cmd[@]}" install)
        ok "zmbc-web-player-shared deps installed."
    fi

    # ── 5b. zmbc-web-platform (the main Vite SPA) ───────────────────────────
    info "Installing zmbc-web-platform deps…"
    if $MODE_CHECK; then
        info "Would run: cd frontend/zmbc-web-platform && ${npm_cmd[*]} install"
    else
        (cd "$PROJECT_ROOT/frontend/zmbc-web-platform" && run "${npm_cmd[@]}" install)
        ok "zmbc-web-platform deps installed."
    fi

    # ── 5c. Vite production build ──────────────────────────────────────────
    info "Building frontend (tsc + vite build)…"
    if $MODE_CHECK; then
        info "Would run: cd frontend/zmbc-web-platform && ${npm_cmd[*]} run build"
    else
        (cd "$PROJECT_ROOT/frontend/zmbc-web-platform" && run "${npm_cmd[@]}" run build)
        ok "Frontend built → frontend/zmbc-web-platform/dist/"
    fi

    echo ""
}

# ════════════════════════════════════════════════════════════════════════════
# Main
# ════════════════════════════════════════════════════════════════════════════
echo ""
echo -e "${GREEN}${BOLD}╔═════════════════════════════════════════════════════╗${NC}"
echo -e "${GREEN}${BOLD}║     ZMBC Video Platform — Dependency & Build Setup ║${NC}"
echo -e "${GREEN}${BOLD}╚═════════════════════════════════════════════════════╝${NC}"
echo ""

if $MODE_CHECK; then
    warn "DRY-RUN MODE — nothing will be installed or built."
    echo ""
fi

# Determine what to run.  In --check mode without explicit scopes, preview
# the full pipeline so the user sees every step that would execute.
RUN_SYSTEM=false
RUN_RUST=false
RUN_WASM=false
RUN_PYTHON=false
RUN_WEB=false

if $MODE_FULL || ($MODE_CHECK && ! $MODE_RUST && ! $MODE_WASM && ! $MODE_WEB && ! $MODE_PYTHON); then
    RUN_SYSTEM=true; RUN_RUST=true; RUN_WASM=true; RUN_PYTHON=true; RUN_WEB=true
fi
$MODE_RUST   && RUN_RUST=true
$MODE_WASM   && RUN_WASM=true
$MODE_WEB    && RUN_WEB=true
$MODE_PYTHON && RUN_PYTHON=true

# Order matters: system → Rust → WASM → Python → Web
if $RUN_SYSTEM; then install_system_deps; fi
if $RUN_RUST;   then install_rust;       fi
if $RUN_WASM;   then install_wasm;       fi
if $RUN_PYTHON; then install_python;     fi
if $RUN_WEB;    then install_web;        fi

# ── Summary ─────────────────────────────────────────────────────────────────
echo -e "${BOLD}${GREEN}━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━${NC}"
echo -e "${BOLD}${GREEN}  Setup complete!${NC}"
echo -e "${BOLD}${GREEN}━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━${NC}"
echo ""
echo "  Quick verification commands:"
echo ""
echo "    cargo test --workspace          # Rust tests"
echo "    cargo clippy --workspace --all-targets -- -D warnings"
echo "    zmbc-encoder --help"
echo "    zmbc-player --help"
echo ""
echo "    # Frontend:"
echo "    cd frontend/zmbc-web-platform && npm run dev"
echo ""
echo "    # Python backends:"
echo "    source backend/.venv/bin/activate"
echo "    cd backend/zmbc-encode-farm && python3 app.py"
echo ""
echo "  Launch full dev stack:"
echo "    bash scripts/dev/up.sh"
echo ""
