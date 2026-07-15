#!/usr/bin/env bash
# scripts/check-mermaid.sh — validate Mermaid diagrams in documentation.
#
# Scans markdown files for ````mermaid ... ```` blocks and checks:
#
# 1. **packet-beta** diagrams: every block's bit range must be contiguous
#    (no gaps, no overlaps). The first block must start at bit 0.
# 2. **Other diagram types** (flowchart, graph, block, etc.): basic
#    structural check — a recognised diagram type keyword must follow
#    the ````mermaid` fence.
#
# Exit status:
#   0 — all diagrams pass validation
#   1 — one or more diagrams failed
#   2 — internal error (missing file, grep failure, etc.)
#
# Catches the specific GitHub Mermaid rendering error:
#   "Packet block X - Y is not contiguous. It should start from Z."
# which occurs when packet-beta blocks have overlapping or gapped ranges.
#
# Edge cases:
#   - Single-bit fields (e.g. `0: "KEYFRAME"`) treated as range 0-0
#   - Blank lines within mermaid blocks are ignored
#   - Nested block diagrams (mermaid `block` type) handled gracefully
#   - Multiple mermaid blocks per file
#   - Non-mermaid fenced code blocks are ignored

set -euo pipefail

cd "$(dirname "$0")/.."

# ── Configuration ──────────────────────────────────────────────────────────
DEFAULT_TARGETS=(docs/*.md)
RECOGNISED_TYPES=(
    block flowchart graph gantt packet-beta pie
    sequenceDiagram stateDiagram-v2 classDiagram
)

# ── State ──────────────────────────────────────────────────────────────────
PASS_COUNT=0
FAIL_COUNT=0
FAILED_DIAGRAMS=()

# ── Report helpers ─────────────────────────────────────────────────────────
pass() {
    local file="$1" line="$2" msg="$3"
    PASS_COUNT=$((PASS_COUNT + 1))
    printf "  PASS  %-30s %4d  %s\\n" "$file" "$line" "$msg"
}

fail() {
    local file="$1" line="$2" msg="$3"
    FAIL_COUNT=$((FAIL_COUNT + 1))
    FAILED_DIAGRAMS+=("$file:$line — $msg")
    printf "  FAIL  %-30s %4d  %s\\n" "$file" "$line" "$msg" >&2
}

# ── packet-beta validator ───────────────────────────────────────────────────
# Receives an array of lines (the diagram content between mermaid fences).
# Returns 0 if all ranges are contiguous, 1 otherwise.
validate_packet_beta() {
    local file="$1" start_line="$2"
    local prev_end=-1
    local first=true
    local has_content=false
    local errors=()
    local line_num=$start_line

    while IFS= read -r raw_line; do
        line_num=$((line_num + 1))

        # Trim whitespace for parsing
        local stripped
        stripped=$(echo "$raw_line" | sed -e 's/^[[:space:]]*//' -e 's/[[:space:]]*$//')

        # Skip blank lines
        [[ -z "$stripped" ]] && continue

        # Try to parse "START-END:" or "BIT:"
        local start_bit end_bit
        if [[ "$stripped" =~ ^([0-9]+)-([0-9]+): ]]; then
            start_bit="${BASH_REMATCH[1]}"
            end_bit="${BASH_REMATCH[2]}"
        elif [[ "$stripped" =~ ^([0-9]+): ]]; then
            start_bit="${BASH_REMATCH[1]}"
            end_bit="${BASH_REMATCH[1]}"
        else
            # Non-range line (comment, label, syntax) — skip silently
            continue
        fi

        has_content=true

        if $first; then
            if [[ "$start_bit" -ne 0 ]]; then
                errors+=("line $line_num: first block must start at bit 0, got $start_bit")
            fi
            first=false
        else
            local expected=$((prev_end + 1))
            if [[ "$start_bit" -ne "$expected" ]]; then
                errors+=("line $line_num: block $start_bit-$end_bit not contiguous (expected start $expected, previous ended at $prev_end)")
            fi
        fi

        if [[ "$end_bit" -lt "$start_bit" ]]; then
            errors+=("line $line_num: end bit $end_bit < start bit $start_bit")
        fi

        prev_end=$end_bit
    done

    if ! $has_content; then
        errors+=("line $((start_line + 1)): no packet-beta ranges found (empty diagram?)")
    fi

    if [[ ${#errors[@]} -gt 0 ]]; then
        for err in "${errors[@]}"; do
            fail "$file" "$start_line" "$err"
        done
        return 1
    fi

    pass "$file" "$start_line" "contiguous packet-beta ✓"
    return 0
}

# ── Non-packet-beta validator ──────────────────────────────────────────────
validate_diagram() {
    local file="$1" start_line="$2" diagram_type="$3"
    pass "$file" "$start_line" "$diagram_type diagram ✓"
}

# ── File scanner ───────────────────────────────────────────────────────────
validate_file() {
    local md_file="$1"
    [[ -f "$md_file" ]] || { echo "  SKIP  $md_file (not found)" >&2; return; }

    local in_mermaid=false
    local diagram_start_line=0
    local diagram_type=""
    local -a content_lines=()
    local line_num=0

    while IFS= read -r line; do
        line_num=$((line_num + 1))

        # Opening mermaid fence
        if [[ "$line" =~ ^\`\`\`mermaid$ ]]; then
            in_mermaid=true
            diagram_start_line=$line_num
            diagram_type=""
            content_lines=()
            continue
        fi

        if ! $in_mermaid; then
            continue
        fi

        # Closing fence
        if [[ "$line" =~ ^\`\`\` ]]; then
            in_mermaid=false

            if [[ -z "$diagram_type" ]]; then
                fail "$md_file" "$diagram_start_line" "empty mermaid block (no type keyword)"
                continue
            fi

            # Route to type-specific validation
            if [[ "$diagram_type" == "packet-beta" ]]; then
                printf '%s\n' "${content_lines[@]}" | validate_packet_beta "$md_file" "$diagram_start_line"
            else
                validate_diagram "$md_file" "$diagram_start_line" "$diagram_type"
            fi
            continue
        fi

        # Inside a mermaid block: collect content
        # The first non-blank line determines the diagram type
        if [[ -z "$diagram_type" ]]; then
            local trimmed
            trimmed=$(echo "$line" | sed -e 's/^[[:space:]]*//' -e 's/[[:space:]]*$//')
            if [[ -n "$trimmed" ]]; then
                diagram_type=$(echo "$trimmed" | grep -oE '^[a-zA-Z][a-zA-Z0-9_-]*' | head -1 || true)
                if [[ -z "$diagram_type" ]]; then
                    fail "$md_file" "$diagram_start_line" "unrecognised mermaid type (first content: '$trimmed')"
                    # Skip the rest of this block by fast-forwarding to closing fence
                    in_mermaid=false
                    continue
                fi

                local recognised=false
                for rt in "${RECOGNISED_TYPES[@]}"; do
                    if [[ "$diagram_type" == "$rt" ]]; then
                        recognised=true
                        break
                    fi
                done
                if ! $recognised; then
                    fail "$md_file" "$diagram_start_line" "unrecognised type '$diagram_type' (not in known list)"
                    in_mermaid=false
                    continue
                fi
            fi
        fi

        # Still inside the diagram: collect line for packet-beta validation
        if [[ "$diagram_type" == "packet-beta" ]]; then
            content_lines+=("$line")
        fi
    done < "$md_file"
}

# ── Main ───────────────────────────────────────────────────────────────────
if [[ $# -gt 0 ]]; then
    TARGETS=("$@")
else
    TARGETS=("${DEFAULT_TARGETS[@]}")
fi

echo "==== Mermaid diagram validation ===="
echo ""

for target in "${TARGETS[@]}"; do
    if [[ -f "$target" ]]; then
        validate_file "$target"
    fi
done

echo ""
echo "==== SUMMARY ===="
echo "PASS: $PASS_COUNT"
echo "FAIL: $FAIL_COUNT"

if [[ $FAIL_COUNT -gt 0 ]]; then
    echo ""
    echo "Failed diagrams:"
    for f in "${FAILED_DIAGRAMS[@]}"; do
        echo "  - $f"
    done
    echo ""
    echo "Fix the invalid Mermaid diagrams and re-run."
    exit 1
fi

echo "all diagrams valid."
exit 0
