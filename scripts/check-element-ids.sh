#!/usr/bin/env bash
# scripts/check-element-ids.sh — verify DOM element IDs used in getElementById
# calls exist as id="..." attributes in the file's template string.
#
# Motivation: In upload.ts, two getElementById calls referenced element IDs
# that had been removed from the template but not from the code:
#   - #upload-mode-section (removed from template, but doTranscode() still
#     accessed .classList on it)
#   - #upload-content (template used class="upload-content" without the id attr)
# These only crash at runtime when that code path executes — no compile-time
# error. This script catches that class of bug statically.
#
# How it works:
#   1. Scans the file for getElementById("...") calls and extracts the ID string
#   2. Scans the same file for id="..." attributes (from template literal HTML)
#   3. Reports any ID used in getElementById that doesn't have a matching
#      id="..." attribute ANYWHERE in the file
#
# Limitations:
#   - Only checks exact string literal IDs (no dynamic/variable IDs)
#   - Only detects missing IDs, not removed elements whose id still exists
#   - Does not catch querySelector("#id") calls (only getElementById)
#   - Only checks .ts files with `const TEMPLATE =` self-contained templates
#     (files with cross-file references like main.ts, pouet.ts are skipped)
#
# Exit status:
#   0 — all getElementById calls reference existing template IDs
#   1 — one or more mismatches found
#   2 — internal error (missing file, grep failure, etc.)

set -euo pipefail

cd "$(dirname "$0")/.."

# ── Configuration ──────────────────────────────────────────────────────────
SRC_DIRS=(
    "frontend/zmbc-web-platform/src"
    "frontend/zmbc-web-player-shared/src"
)

# ── State ──────────────────────────────────────────────────────────────────
PASS_COUNT=0
FAIL_COUNT=0
FAILED=()

# ── Report helpers ─────────────────────────────────────────────────────────
pass() {
    local file="$1" msg="$2"
    PASS_COUNT=$((PASS_COUNT + 1))
    printf "  PASS  %-40s %s\\n" "$file" "$msg"
}

fail() {
    local file="$1" msg="$2"
    FAIL_COUNT=$((FAIL_COUNT + 1))
    FAILED+=("$file — $msg")
    printf "  FAIL  %-40s %s\\n" "$file" "$msg" >&2
}

# ── Per-file validator ──────────────────────────────────────────────────────
validate_file() {
    local ts_file="$1"
    [[ -f "$ts_file" ]] || { echo "  SKIP  $ts_file (not found)" >&2; return; }

    local basename
    basename=$(basename "$ts_file")

    # 1. Extract all IDs from getElementById("...") calls
    #    Matches: getElementById("foo")  getElementById("foo")!  getElementById("foo") as ...
    #    and also getElementById("foo")?.  and  getElementById("foo");
    local -a code_ids=()
    while IFS= read -r match; do
        [[ -z "$match" ]] && continue
        code_ids+=("$match")
    done < <(grep -oE 'getElementById\("([^"]+)"\)' "$ts_file" | sed 's/getElementById("//;s/")//' | sort -u)

    # 2. Determine if this file has a self-contained inline HTML template.
    #    Only files with `const TEMPLATE = \`...` are checked — these
    #    define their elements in the same file. Other files (main.ts,
    #    simple-player.ts, auth.ts) may use cross-file references where
    #    the template is defined in a different file or index.html —
    #    those require a cross-file linter, not this script.
    if ! grep -qE 'const TEMPLATE[[:space:]]*=' "$ts_file" 2>/dev/null; then
        pass "$ts_file" "no self-contained template (cross-file refs)"
        return
    fi

    # 3. Extract all id="..." attributes from template HTML
    local -a template_ids=()
    while IFS= read -r match; do
        [[ -z "$match" ]] && continue
        template_ids+=("$match")
    done < <(grep -oE 'id="([^"]+)"' "$ts_file" | sed 's/id="//;s/"//' | sort -u)

    # 4. Cross-reference: find code IDs not in template IDs
    local has_mismatch=false
    for cid in "${code_ids[@]}"; do
        local found=false
        for tid in "${template_ids[@]}"; do
            if [[ "$cid" == "$tid" ]]; then
                found=true
                break
            fi
        done
        if ! $found; then
            fail "$ts_file" "getElementById(\"$cid\") — no id=\"$cid\" attribute found in template"
            has_mismatch=true
        fi
    done

    if ! $has_mismatch; then
        pass "$ts_file" "${#code_ids[@]} getElementById IDs all match template ✓"
    fi
}

# ── Main ───────────────────────────────────────────────────────────────────
echo "==== Element ID validation ===="
echo ""

if [[ $# -gt 0 ]]; then
    # Explicit file list
    for f in "$@"; do
        validate_file "$f"
    done
else
    # Default: scan all .ts files in SRC_DIRS
    for src_dir in "${SRC_DIRS[@]}"; do
        while IFS= read -r -d '' ts_file; do
            validate_file "$ts_file"
        done < <(find "$src_dir" -name '*.ts' -print0 2>/dev/null || true)
    done
fi

echo ""
echo "==== SUMMARY ===="
echo "PASS: $PASS_COUNT"
echo "FAIL: $FAIL_COUNT"

if [[ $FAIL_COUNT -gt 0 ]]; then
    echo ""
    echo "Mismatches detected:"
    for f in "${FAILED[@]}"; do
        echo "  - $f"
    done
    echo ""
    echo "Fix the missing id=\"...\" attributes in the file's template string,"
    echo "or remove the orphaned getElementById call(s) from the code."
    echo "Re-run with: scripts/check-element-ids.sh"
    exit 1
fi

echo "all element IDs validated."
exit 0
