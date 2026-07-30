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
thumb="$video_dir/${stem}.thumb.avif"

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

# ── Extract multiple screenshots (when enabled) ────────────────────────────
# Extracts 16 evenly-spaced frames from the source AVI as AVIF candidates
# (falling back to PNG if the libaom-av1 encoder is unavailable).
# Also writes `{stem}.thumb.avif` (or `{stem}.thumb.png` if falling back)
# for the web player's card thumbnails.
if [[ "${ZMBC_FARM_EXTRACT_THUMBNAILS:-true}" == "true" ]]; then
    if command -v ffmpeg >/dev/null 2>&1 && command -v ffprobe >/dev/null 2>&1; then
        # Probe for AVIF encoder availability. If missing, fall back to PNG.
        avif_ext="avif"
        avif_enc=""
        if ffmpeg -encoders 2>/dev/null | grep -q libaom-av1; then
            avif_enc="-c:v libaom-av1 -still-picture 1 -pix_fmt yuv420p"
            fmt="AVIF"
        else
            echo "avi-to-mkv: libaom-av1 not available, falling back to PNG thumbnails" >&2
            avif_ext="png"
            fmt="PNG"
        fi
        # Recompute thumb path with the correct extension for this encoder.
        thumb="$video_dir/${stem}.thumb.${avif_ext}"

        # Get video duration via ffprobe (guarded against pipefail)
        duration=$(ffprobe -v quiet -print_format json -show_format "$input" 2>/dev/null \
            | python3 -c "import sys,json; d=json.load(sys.stdin); print(d.get('format',{}).get('duration',0))" 2>/dev/null) || duration=0
        duration=${duration:-0}
        # Time interval between thumbnails (seconds). Configurable via env var.
        thumb_interval="${ZMBC_FARM_THUMB_INTERVAL:-1}"
        if (( $(echo "$duration > 0" | bc -l 2>/dev/null || echo 0) )); then
            echo "avi-to-mkv: extracting screenshots every ${thumb_interval}s (duration=${duration}s) → $video_dir/" >&2
            # Extract frames at fixed time intervals using ffmpeg's fps filter.
            # "fps=1/${interval}" produces one frame every N seconds.
            if ! ffmpeg -y -i "$input" \
                -vf "fps=1/${thumb_interval}" \
                -vsync 0 \
                -frame_pts 1 \
                $avif_enc \
                "$video_dir/frame_%05d.${avif_ext}" 2>/dev/null; then
                echo "avi-to-mkv: multi-frame extraction failed, falling back to single thumbnail" >&2
                # Fallback: just extract the first frame
                ffmpeg -y -i "$input" -vframes 1 $avif_enc \
                    "$thumb" 2>/dev/null || true
            fi
            # Count extracted frames (guarded against pipefail when no matches)
            extracted_count=$(find "$video_dir" -maxdepth 1 -name "frame_*.${avif_ext}" 2>/dev/null | wc -l) || extracted_count=0
            echo "avi-to-mkv: extracted $extracted_count screenshot ${fmt}s" >&2
        else
            echo "avi-to-mkv: could not determine duration, extracting single thumbnail" >&2
            ffmpeg -y -i "$input" -vframes 1 $avif_enc "$thumb" 2>/dev/null || true
        fi
        # Ensure the thumb file exists (copy from first frame)
        if [[ ! -f "$thumb" ]]; then
            first_frame=$(find "$video_dir" -maxdepth 1 -name "frame_*.${avif_ext}" 2>/dev/null | head -1) || first_frame=
            if [[ -n "$first_frame" ]]; then
                cp "$first_frame" "$thumb"
            fi
        fi
        if [[ -f "$thumb" ]]; then
            echo "avi-to-mkv: thumbnail done — $(wc -c < "$thumb") bytes" >&2
        fi
    else
        echo "avi-to-mkv: ffmpeg/ffprobe not found, skipping screenshots" >&2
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
