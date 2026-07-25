#!/usr/bin/env bash
#
# avi-to-zmbc.sh — zmbc-encode-farm wrapper for the ZMBC encoding pipeline.
#
# Called by the farm's ZMBC worker with:
#   avi-to-zmbc.sh <full-path-to-input.avi>
#
# The farm sets $ZMBC_FARM_DATA_DIR to the data root and adds the
# release binary directory to $PATH.
#
# This script:
#   1. Runs zmbc-encoder pack --from-video to produce a .zmbc file
#   2. Places the output in $ZMBC_FARM_DATA_DIR/outputs/zmbc-tv/
#   3. Exits 0 on success, nonzero on failure
#
# Exit codes:
#   64  — usage error
#   66  — input file not found
#   69  — zmbc-encoder not found on PATH
#   *   — anything zmbc-encoder returns

set -euo pipefail

# ── Argument parsing ─────────────────────────────────────────────────────
if [[ $# -ne 1 ]]; then
    echo "usage: avi-to-zmbc.sh <input.avi>" >&2
    exit 64
fi

input=$1

if [[ ! -f "$input" ]]; then
    echo "avi-to-zmbc: no such file: $input" >&2
    exit 66
fi

if ! command -v zmbc-encoder >/dev/null 2>&1; then
    echo "avi-to-zmbc: zmbc-encoder not found on PATH" >&2
    echo "  (check that the release binary is built, or that the farm's" >&2
    echo "   PATH setup in app.py points to the right target directory)" >&2
    exit 69
fi

# ── Determine output paths ────────────────────────────────────────────────
data_dir="${ZMBC_FARM_DATA_DIR:-./data}"
outputs_dir="$data_dir/outputs/zmbc-tv"
mkdir -p "$outputs_dir"

stem=$(basename -- "$input" .avi)
stem=${stem%.*}
output="$outputs_dir/${stem}.zmbc"

# ── Run the encoder ───────────────────────────────────────────────────────
echo "avi-to-zmbc: $input → $output" >&2
zmbc-encoder pack \
    --from-video "$input" \
    --output "$output" \
    --audio-codec opus --opus-bitrate 96

# ── Report result ─────────────────────────────────────────────────────────
if [[ -f "$output" ]]; then
    out_bytes=$(wc -c < "$output")
    echo "avi-to-zmbc: done — $output ($out_bytes bytes)" >&2
else
    echo "avi-to-zmbc: FAILED — output not created" >&2
    exit 1
fi
