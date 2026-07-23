#!/usr/bin/env bash
#
# avi-to-mkv.sh — zmbc-encode-farm wrapper for the MKV repack pipeline.
#
# Called by the farm's MKV worker with:
#   avi-to-mkv.sh <full-path-to-input.avi>
#
# The farm sets $ZMBC_FARM_DATA_DIR to the data root and adds the
# release binary directory to $PATH.
#
# This script:
#   1. Runs scripts/zmbv-repack.sh to produce an MKV file
#   2. Moves the output to $ZMBC_FARM_DATA_DIR/outputs/youtube-upload/
#   3. Exits 0 on success, nonzero on failure
#
# Exit codes:
#   64  — usage error
#   66  — input file not found
#   69  — ffmpeg missing
#   *   — anything zmbv-repack.sh or ffmpeg returns

set -euo pipefail

# ── Argument parsing ─────────────────────────────────────────────────────
if [[ $# -ne 1 ]]; then
    echo "usage: avi-to-mkv.sh <input.avi>" >&2
    exit 64
fi

input=$1

if [[ ! -f "$input" ]]; then
    echo "avi-to-mkv: no such file: $input" >&2
    exit 66
fi

if ! command -v ffmpeg >/dev/null 2>&1; then
    echo "avi-to-mkv: ffmpeg not found on PATH" >&2
    exit 69
fi

# ── Determine output paths ────────────────────────────────────────────────
data_dir="${ZMBC_FARM_DATA_DIR:-./data}"
outputs_dir="$data_dir/outputs/youtube-upload"
mkdir -p "$outputs_dir"

stem=$(basename -- "$input" .avi)
stem=${stem%.*}
output="$outputs_dir/${stem}.mkv"

# ── Locate zmbv-repack.sh ─────────────────────────────────────────────────
script_dir=$(cd -- "$(dirname -- "$0")" && pwd)
repo_root=$(cd -- "$script_dir/.." && pwd)
repack_sh="$repo_root/scripts/zmbv-repack.sh"

if [[ ! -f "$repack_sh" ]]; then
    echo "avi-to-mkv: helper not found: $repack_sh" >&2
    exit 1
fi

# ── Run the repack ────────────────────────────────────────────────────────
echo "avi-to-mkv: $input → $output" >&2
"$repack_sh" "$input" "$output"

# ── Report result ─────────────────────────────────────────────────────────
if [[ -f "$output" ]]; then
    out_bytes=$(wc -c < "$output")
    echo "avi-to-mkv: done — $output ($out_bytes bytes)" >&2
else
    echo "avi-to-mkv: FAILED — output not created" >&2
    exit 1
fi
