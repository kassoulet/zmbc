#!/usr/bin/env bash
#
# zmbv-repack-all — batch repack ZMBV AVI captures.
#
# Usage:
#   scripts/zmbv-repack-all.sh [options] [<input.avi> ...]
#
# By default processes every .avi in avi-raw/ and writes .mkv to avi-repack/.
# Explicit paths skip that default.
#
# Each input file is repacked via scripts/zmbv-repack.sh:
#   ZMBV (zlib level 9) + FLAC (level 8) → Matroska
#
# Requirements: ffmpeg with zmbv encoder (checked by zmbv-repack.sh).

set -euo pipefail

script_dir=$(cd "$(dirname "$0")" && pwd)
project_root=$(cd "$script_dir/.." && pwd)

repack_script="$script_dir/zmbv-repack.sh"

if [[ ! -x "$repack_script" ]]; then
    echo "zmbv-repack-all: repack script not found or not executable: $repack_script" >&2
    exit 71
fi

show_help() {
    cat >&2 <<'EOF'
zmbv-repack-all: usage: zmbv-repack-all.sh [<input.avi> ...]

  Batch repack ZMBV AVI captures. For each input file:
    avi-raw/<stem>.avi  →  avi-repack/<stem>.mkv

  If no input files are given, all avi-raw/*.avi are processed.
  Output directory avi-repack/ is created if missing.

  Each repack calls scripts/zmbv-repack.sh which uses ffmpeg:
    - Video:  zmbv -compression_level 9   (max zlib)
    - Audio:  flac -compression_level 8   (matches flac --best)
    - Container: Matroska
  If a positional path is missing, the script logs a skip line and continues.
  On any per-file failure, the script exits with the failure count as the
  status code after printing the per-file summary.
EOF
}

if [[ $# -gt 0 ]]; then
    case $1 in
        -h|--help) show_help; exit 0 ;;
        -*) echo "zmbv-repack-all: unknown option: $1" >&2; show_help; exit 64 ;;
    esac
fi

# ── Gather inputs ──────────────────────────────────────────────────────────
if [[ $# -gt 0 ]]; then
    inputs=("$@")
else
    shopt -s nullglob
    inputs=(avi-raw/*.avi)
    if [[ ${#inputs[@]} -eq 0 ]]; then
        echo "zmbv-repack-all: no .avi files in avi-raw/ and no paths given" >&2
        exit 66
    fi
fi

mkdir -p avi-repack

success=0
fail=0

for input in "${inputs[@]}"; do
    if [[ ! -f "$input" ]]; then
        echo "zmbv-repack-all: skipping — no such file: $input" >&2
        continue
    fi

    stem=$(basename -- "$input" .avi)
    stem=${stem%.*}
    output="avi-repack/${stem}.mkv"

    echo ""
    echo "=== $stem ==="

    if bash "$repack_script" "$input" "$output"; then
        (( ++success )) || true
    else
        rc=$?
        echo "zmbv-repack-all: repack failed for $input (exit $rc)" >&2
        (( ++fail )) || true
    fi
done

echo ""
echo "=== Done: $success repacked, $fail failed ==="

# Surface partial failures as a non-zero exit code so CI / Make consumers
# propagate per-file repack failures. The `Done:` summary still prints so
# the operator sees the count when something failed.
if [[ $fail -gt 0 ]]; then
    exit "$fail"
fi
