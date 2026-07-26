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
trap 'rm -f /tmp/ffmpeg_*_err.$$' EXIT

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

stem=$(basename -- "$input" .avi)
stem=${stem%.*}

# Per-video folder: group MKV, thumbnail, and metadata together
video_dir="$outputs_dir/$stem"
mkdir -p "$video_dir"
output="$video_dir/${stem}.mkv"
thumb="$video_dir/${stem}.thumb.png"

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

# ── Extract keyframe thumbnail (when enabled) ───────────────────────────────
if [[ "${ZMBC_FARM_EXTRACT_THUMBNAILS:-true}" == "true" ]]; then
    # Extract the first I-frame (keyframe) as a PNG thumbnail
    if command -v ffmpeg >/dev/null 2>&1; then
        echo "avi-to-mkv: extracting thumbnail → $thumb" >&2
        if ! ffmpeg -y -i "$input" \
            -vf "select=eq(pict_type\\,I)" \
            -vframes 1 \
            "$thumb" 2>/tmp/ffmpeg_keyframe_err.$$; then
            # Fallback: extract first frame if keyframe selection fails
            echo "avi-to-mkv: keyframe extraction failed, fallback to first frame" >&2
            ffmpeg -y -i "$input" -vframes 1 "$thumb" 2>/tmp/ffmpeg_fallback_err.$$ ||
                echo "avi-to-mkv: thumbnail extraction failed (see /tmp/ffmpeg_*_err.$$)" >&2
        fi
        if [[ -f "$thumb" ]]; then
            echo "avi-to-mkv: thumbnail done — $(wc -c < "$thumb") bytes" >&2
        fi
    else
        echo "avi-to-mkv: ffmpeg not found, skipping thumbnail" >&2
    fi
fi

# ── Report result ─────────────────────────────────────────────────────────
if [[ -f "$output" ]]; then
    out_bytes=$(wc -c < "$output")
    echo "avi-to-mkv: done — $output ($out_bytes bytes)" >&2
else
    echo "avi-to-mkv: FAILED — output not created" >&2
    exit 1
fi
