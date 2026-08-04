#!/usr/bin/env bash
# ============================================================================
# clear.sh — Remove local development junk
#
# Deletes regenerable dev artifacts so the next build cycle starts clean:
#   • node_modules                    (npm/pnpm dependencies)
#   • .venv                           (Python virtualenvs)
#   • target/                         (Rust build artifacts, incl. stray dirs)
#   • pkg*, dist/, .vite              (wasm-pack + Vite build outputs)
#   • test-results/, playwright-report/, coverage/
#   • __pycache__ / *.pyc / .pytest_cache / .mypy_cache / .ruff_cache
#   • dev.log, *.tsbuildinfo
#
# With --data it additionally removes gitignored runtime data:
#   • data/, incoming/                (farm runtime dirs)
#   • backend/zmbc-encode-farm/data*/ (farm logs, outputs, report.json)
#   • benchmark/, benchmark-output/, reports/, pouet/dump/, scratch_pal8/
#
# It NEVER touches tracked source, the avi/avi-raw/avi-zmbc fixtures, or the
# avi-zmbc/ archive. Run down.sh first if dev services are still up.
#
# Usage:
#   bash scripts/clear.sh             # Interactive (asks for confirmation)
#   bash scripts/clear.sh -f          # Force: skip confirmation
#   bash scripts/clear.sh -d          # Dry run: list what would be removed
#   bash scripts/clear.sh --data      # Also remove farm data + benchmark junk
#   bash scripts/clear.sh -h          # Show help
# ============================================================================
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
cd "$PROJECT_ROOT"

FORCE=false
DRY_RUN=false
CLEAN_DATA=false

usage() {
    echo "Usage: bash scripts/clear.sh [options]"
    echo ""
    echo "Removes regenerable local dev junk (deps, build artifacts, caches)."
    echo ""
    echo "Options:"
    echo "  -f, --force    Skip confirmation prompt"
    echo "  -d, --dry-run  List what would be removed without deleting"
    echo "  --data         Also remove farm runtime data, benchmarks, reports,"
    echo "                 pouet dumps, and scratch dirs (all gitignored)"
    echo "  -h, --help     Show this help"
}

for arg in "$@"; do
    case "$arg" in
        -f|--force)   FORCE=true ;;
        -d|--dry-run) DRY_RUN=true ;;
        --data)       CLEAN_DATA=true ;;
        -h|--help)    usage; exit 0 ;;
        *) echo "Unknown option: $arg (use -h for help)" >&2; exit 1 ;;
    esac
done

# ── Colors / logging (same style as backend/deploy/dev/down.sh) ─────────────
RED=$'\033[0;31m'
GREEN=$'\033[0;32m'
YELLOW=$'\033[1;33m'
CYAN=$'\033[0;36m'
NC=$'\033[0m'

info() { echo -e "${CYAN}[info]${NC}  $*"; }
ok()   { echo -e "${GREEN}[ok]${NC}    $*"; }
warn() { echo -e "${YELLOW}[warn]${NC}  $*"; }
err()  { echo -e "${RED}[err]${NC}   $*" >&2; }

# ── Collect targets ─────────────────────────────────────────────────────────
# One find pass over the whole tree. `\( ... \) -prune -o ... -print` is the
# classic "find everything EXCEPT inside these dirs" idiom:
#   - `\( -type d -name .git \) -prune`  → never descend into .git
#   - `-o ... -print -prune`             → OR-branch: print matches AND stop
#     descending into them (node_modules/.venv/target are deleted wholesale,
#     so their contents never need walking)
# The searched names are deliberately NOT in the prune set: `-prune`
# short-circuits the `-o` branch, so a name in both would never print.
# NOTE: `-path` uses fnmatch where `*` crosses `/`, so the pkg* glob could
# match nested paths — safe here only because `-print -prune` stops descent
# into the matched parent. Don't "simplify" it into `-name pkg*`.
DIRS=()   # "label|path" entries — deleted with rm -rf

add_dir() {
    local label="$1" path="$2"
    if [ -e "$path" ]; then
        DIRS+=("$label|$path")
    fi
}

label_for() {
    case "$1" in
        */node_modules)  echo "node_modules" ;;
        */.venv)         echo "venv" ;;
        */target)        echo "rust target" ;;
        */__pycache__)   echo "pycache" ;;
        */test-results)  echo "test results" ;;
        */pkg*|*/dist)   echo "web build" ;;
        *)               echo "cache" ;;
    esac
}

while IFS= read -r p; do
    [ -n "$p" ] && DIRS+=("$(label_for "$p")|$p")
done < <(find . \( -type d -name .git \) -prune \
             -o -type d \( -name node_modules -o -name .venv -o -name target \
                          -o -name __pycache__ -o -name test-results \
                          -o -name .pytest_cache -o -name .mypy_cache \
                          -o -name .ruff_cache -o -name .vite \
                          -o -name playwright-report -o -name coverage \
                          -o -path './frontend/zmbc-web-platform/pkg*' \
                          -o -path './frontend/zmbc-web-platform/dist' \
                          -o -path './frontend/zmbc-web-player-shared/dist' \) \
             -print -prune 2>/dev/null)

# dev.log is a file — the pass above matches dirs only
add_dir "dev.log" "frontend/zmbc-web-platform/dev.log"

# ── --data: farm runtime data, benchmarks, reports (all gitignored) ────────
if [ "$CLEAN_DATA" = true ]; then
    add_dir "farm data"   "data"
    add_dir "farm data"   "incoming"
    add_dir "farm data"   "backend/zmbc-encode-farm/data"
    add_dir "farm data"   "backend/zmbc-encode-farm/data-test"
    add_dir "benchmark"   "benchmark"
    add_dir "benchmark"   "benchmark-output"
    add_dir "benchmark"   "benchmark-report.md"
    add_dir "reports"     "reports"
    add_dir "pouet dump"  "pouet/dump"
    add_dir "scratch"     "scratch_pal8"
fi

# ── Show plan ───────────────────────────────────────────────────────────────
echo ""
if [ "${#DIRS[@]}" -eq 0 ]; then
    ok "No dev junk found — nothing to clean."
    exit 0
fi

info "Found ${#DIRS[@]} junk item(s) to remove:"
for entry in "${DIRS[@]}"; do
    info "  - ${entry#*|}"
done
if [ "$CLEAN_DATA" = true ]; then
    warn "Including farm runtime data, benchmarks, and reports (--data)"
fi

if [ "$DRY_RUN" = true ]; then
    echo ""
    ok "Dry run — nothing deleted."
    exit 0
fi

# ── Confirmation ────────────────────────────────────────────────────────────
if [ "$FORCE" != true ]; then
    echo ""
    warn "This deletes dependencies and build artifacts (all reinstallable)."
    read -rp "Continue? [y/N] " reply || reply="n"
    case "$reply" in
        [yY]|[yY][eE][sS]) ;;
        *) echo "Aborted."; exit 0 ;;
    esac
fi

# ── Delete ──────────────────────────────────────────────────────────────────
echo ""
removed=0
for entry in "${DIRS[@]}"; do
    label="${entry%%|*}"
    path="${entry#*|}"
    size=""
    size=$(du -sk -- "$path" 2>/dev/null | awk '{print $1}') || true
    rm -rf -- "$path" 2>/dev/null || true
    if [ -n "$size" ]; then
        ok "removed [$label] $path (${size} KiB)"
    else
        ok "removed [$label] $path"
    fi
    removed=$((removed + 1))
done

# Stray *.pyc / *.tsbuildinfo files. The big junk dirs were deleted above;
# keeping them in the prune set is cheap insurance in case a bulk rm -rf
# failed partway (permission), so we never walk a leftover huge dir.
# NOTE: use `-exec rm` rather than `-delete`: combined with -prune in an
# `-o` expression, GNU find's -delete returns exit 1 and removes nothing.
stray_count=$(find . \( -type d -name node_modules -o -type d -name .venv \
                          -o -type d -name .git -o -type d -name target \) -prune \
    -o -type f \( -name '*.pyc' -o -name '*.tsbuildinfo' \) -print 2>/dev/null | wc -l) || true
if [ "$stray_count" -gt 0 ]; then
    find . \( -type d -name node_modules -o -type d -name .venv \
                          -o -type d -name .git -o -type d -name target \) -prune \
        -o -type f \( -name '*.pyc' -o -name '*.tsbuildinfo' \) -exec rm -f -- {} + 2>/dev/null || true
    ok "deleted $stray_count stray cache file(s) (*.pyc / *.tsbuildinfo)"
fi

echo ""
ok "Cleared $removed item(s). Fresh build cycle ready:"
info "  cargo build --workspace && (cd frontend/zmbc-web-platform && npm install)"
echo ""
