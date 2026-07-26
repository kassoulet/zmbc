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

stem=$(basename -- "$input" .avi)
stem=${stem%.*}

# Per-video folder: group ZMBC and metadata together
video_dir="$outputs_dir/$stem"
mkdir -p "$video_dir"
output="$video_dir/${stem}.zmbc"

# ── Build encoder args ─────────────────────────────────────────────────────
extra_args=()

# Multi-resolution: keep each input's native resolution in concat encodes
if [[ "${ZMBC_FARM_MULTI_RES:-false}" == "true" ]]; then
    extra_args+=("--multi-res")
    echo "avi-to-zmbc: --multi-res enabled" >&2
fi

# Force integer-zoom detection: detect integer scaling even for native DOS res
if [[ "${ZMBC_FARM_FORCE_INTEGER_ZOOM:-false}" == "true" ]]; then
    extra_args+=("--force-integer-zoom")
    echo "avi-to-zmbc: --force-integer-zoom enabled" >&2
fi

# Zstd compression level (1=fast, 19=best)
zstd_level="${ZMBC_FARM_ZSTD_LEVEL:-19}"
if [[ "$zstd_level" != "19" ]]; then
    extra_args+=(--zstd-level "$zstd_level")
    echo "avi-to-zmbc: --zstd-level $zstd_level" >&2
fi

# ── Extract keyframe thumbnail (when enabled) ───────────────────────────────
thumb="$video_dir/${stem}.thumb.png"
if [[ "${ZMBC_FARM_EXTRACT_THUMBNAILS:-true}" == "true" ]]; then
    if command -v ffmpeg >/dev/null 2>&1; then
        echo "avi-to-zmbc: extracting thumbnail → $thumb" >&2
        if ! ffmpeg -y -i "$input" \
            -vf "select=eq(pict_type\\,I)" \
            -vframes 1 \
            "$thumb" 2>/dev/null; then
            echo "avi-to-zmbc: thumbnail extraction failed (see /tmp/ffmpeg_*_err.$$)" >&2
        fi
        if [[ -f "$thumb" ]]; then
            echo "avi-to-zmbc: thumbnail done — $(wc -c < "$thumb") bytes" >&2
        fi
    else
        echo "avi-to-zmbc: ffmpeg not found, skipping thumbnail" >&2
    fi
fi

# ── Run the encoder ───────────────────────────────────────────────────────
echo "avi-to-zmbc: $input → $output" >&2
zmbc-encoder pack \
    --from-video "$input" \
    --output "$output" \
    --audio-codec opus --opus-bitrate 96 \
    "${extra_args[@]}"

# ── Report result ─────────────────────────────────────────────────────────
if [[ -f "$output" ]]; then
    out_bytes=$(wc -c < "$output")
    echo "avi-to-zmbc: done — $output ($out_bytes bytes)" >&2
else
    echo "avi-to-zmbc: FAILED — output not created" >&2
    exit 1
fi
