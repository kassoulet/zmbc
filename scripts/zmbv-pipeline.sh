#!/usr/bin/env bash
#
# zmbv-pipeline — run prepack + inspect on ZMBV AVI captures.
#
# Usage:
#   scripts/zmbv-pipeline.sh [options] [<input.avi> ...]
#
# By default processes every .avi in avi-raw/.  Explicit paths skip that.
#
# Each input file is:
#   1. Analysed via zmbv-inspect on the original AVI  → reports/<stem>.report.html
#   2. Repacked via zmbv-prepack.sh                   → avi-repack/<stem>.mkv
#
# Requirements: ffmpeg with zmbv encoder, zmbv-inspect built.

set -euo pipefail

script_dir=$(cd "$(dirname "$0")" && pwd)

# Locate zmbv-inspect: check PATH first, then common target dirs.
find_zmbv_inspect() {
    if command -v zmbv-inspect >/dev/null 2>&1; then
        echo "zmbv-inspect"
        return
    fi
    for dir in "$script_dir/../target/debug" "$script_dir/../target/release" \
               /home/gautier/target/debug /home/gautier/target/release; do
        if [[ -x "$dir/zmbv-inspect" ]]; then
            echo "$dir/zmbv-inspect"
            return
        fi
    done
    echo ""
}
ZMBV_INSPECT=$(find_zmbv_inspect)

# ── inspect option passthrough ─────────────────────────────────────────────
inspect_opts=()
while [[ $# -gt 0 ]]; do
    case $1 in
        --) shift; break ;;
        --select|--frames|-n)
            inspect_opts+=("$1" "$2")
            shift 2
            ;;
        --select=*|--frames=*|-n=*)
            inspect_opts+=("$1")
            shift
            ;;
        -h|--help)
            cat >&2 <<'EOF'
zmbv-pipeline: usage: zmbv-pipeline.sh [options] [<input.avi> ...]

For each file:
  1. inspect on the original AVI  → reports/<stem>.report.html
  2. prepack                       → avi-repack/<stem>.mkv

Options forwarded to zmbv-inspect:
  --select <largest|spaced>   frame selection mode  (default: largest)
  --frames  <N>               number of snapshots   (default: 5)
  -n <N>                      alias for --frames

zmbv-inspect is searched for on PATH, then target/debug/, target/release/.
If no input files are given, all avi-raw/*.avi are processed.
EOF
            exit 0
            ;;
        -*)
            echo "zmbv-pipeline: unknown option: $1" >&2
            exit 64
            ;;
        *)
            # Not an option — positional arg (input file)
            break
            ;;
    esac
done

if [[ $# -gt 0 ]]; then
    inputs=("$@")
else
    shopt -s nullglob
    inputs=(avi-raw/*.avi)
    if [[ ${#inputs[@]} -eq 0 ]]; then
        echo "zmbv-pipeline: no .avi files in avi-raw/ and no paths given" >&2
        exit 66
    fi
fi

mkdir -p avi-repack reports

for input in "${inputs[@]}"; do
    if [[ ! -f "$input" ]]; then
        echo "zmbv-pipeline: skipping — no such file: $input" >&2
        continue
    fi

    stem=$(basename "$input" .avi)
    stem=${stem%.*}
    repacked="avi-repack/${stem}.mkv"
    report="reports/${stem}.report.html"

    echo "=== $stem ==="

    if [[ -n "$ZMBV_INSPECT" ]]; then
        echo "  inspect: $input → $report"
        "$ZMBV_INSPECT" "$input" -o "$report" "${inspect_opts[@]}" || \
            echo "  inspect: zmbv-inspect failed (exit $?)" >&2
    else
        echo "  inspect skipped (zmbv-inspect not found on PATH or target/)"
    fi

    echo "  prepack: $input → $repacked"
    "$script_dir/zmbv-prepack.sh" "$input" "$repacked"
    echo
done
