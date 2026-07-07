#!/usr/bin/env bash
#
# xmbv-pipeline — run prepack then inspect on one or more AVI files.
#
# Usage:
#   scripts/xmbv-pipeline.sh <input.avi> [<input.avi> ...]
#
# Each input file is:
#   1. Repacked via xmbv-prepack.sh → avi-repack/<stem>.mkv
#   2. Analysed via zmbv-inspect     → reports/<stem>.report.html
#
# Requirements: ffmpeg with zmbv encoder, zmbv-inspect built.

set -euo pipefail

script_dir=$(cd "$(dirname "$0")" && pwd)

if [[ $# -lt 1 ]]; then
    cat >&2 <<'EOF'
xmbv-pipeline: usage: xmbv-pipeline.sh <input.avi> [<input.avi> ...]

  Runs prepack then inspect on each file:
    avi-raw/<file>.avi  →  avi-repack/<file>.mkv  +  reports/<file>.report.html
EOF
    exit 64
fi

mkdir -p avi-repack reports

for input in "$@"; do
    if [[ ! -f "$input" ]]; then
        echo "xmbv-pipeline: skipping — no such file: $input" >&2
        continue
    fi

    stem=$(basename "$input" .avi)
    stem=${stem%.*}
    repacked="avi-repack/${stem}.mkv"
    report="reports/${stem}.report.html"

    echo "=== $stem ==="
    echo "  prepack: $input → $repacked"
    "$script_dir/xmbv-prepack.sh" "$input" "$repacked"

    echo "  inspect: $repacked → $report"
    zmbv-inspect "$repacked" -o "$report" 2>/dev/null || \
        echo "  inspect skipped (zmbv-inspect not on PATH or failed)" >&2
    echo
done
