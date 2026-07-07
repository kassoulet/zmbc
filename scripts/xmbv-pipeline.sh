#!/usr/bin/env bash
#
# xmbv-pipeline — run prepack + inspect on ZMBV AVI captures.
#
# Usage:
#   scripts/xmbv-pipeline.sh [options] [<input.avi> ...]
#
# By default processes every .avi in avi-raw/.  Explicit paths skip that.
#
# Each input file is:
#   1. Repacked via xmbv-prepack.sh → avi-repack/<stem>.mkv
#   2. Analysed via zmbv-inspect    → reports/<stem>.report.html
#
# Requirements: ffmpeg with zmbv encoder, zmbv-inspect built.

set -euo pipefail

script_dir=$(cd "$(dirname "$0")" && pwd)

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
xmbv-pipeline: usage: xmbv-pipeline.sh [options] [<input.avi> ...]

Options forwarded to zmbv-inspect:
  --select <largest|spaced>   frame selection mode  (default: largest)
  --frames  <N>               number of snapshots   (default: 5)
  -n <N>                      alias for --frames

If no input files are given, all avi-raw/*.avi are processed.
EOF
            exit 0
            ;;
        -*)
            echo "xmbv-pipeline: unknown option: $1" >&2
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
        echo "xmbv-pipeline: no .avi files in avi-raw/ and no paths given" >&2
        exit 66
    fi
fi

mkdir -p avi-repack reports

for input in "${inputs[@]}"; do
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
    zmbv-inspect "$repacked" -o "$report" "${inspect_opts[@]}" 2>/dev/null || \
        echo "  inspect skipped (zmbv-inspect not on PATH or failed)" >&2
    echo
done
