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
#   1. Runs zmbc-encoder encode --from-video to produce a .zmbc file
#   2. Places the output in $ZMBC_FARM_DATA_DIR/outputs/lowres-stream/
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
outputs_dir="$data_dir/outputs/lowres-stream"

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
            echo "avi-to-zmbc: libaom-av1 not available, falling back to PNG thumbnails" >&2
            fmt="PNG"
        fi

        # Get video duration via ffprobe (guarded against pipefail)
        duration=$(ffprobe -v quiet -print_format json -show_format "$input" 2>/dev/null \
            | python3 -c "import sys,json; d=json.load(sys.stdin); print(d.get('format',{}).get('duration',0))" 2>/dev/null) || duration=0
        duration=${duration:-0}
        # Time interval between thumbnails (seconds). Configurable via env var.
        thumb_interval="${ZMBC_FARM_THUMB_INTERVAL:-1}"
        if (( $(echo "$duration > 0" | bc -l 2>/dev/null || echo 0) )); then
            echo "avi-to-zmbc: extracting screenshots every ${thumb_interval}s (duration=${duration}s) → $video_dir/" >&2
            # Extract frames at fixed time intervals using ffmpeg's fps filter.
            # "fps=1/${interval}" produces one frame every N seconds.
            if ! ffmpeg -y -i "$input" \
                -vf "fps=1/${thumb_interval}" \
                -vsync 0 \
                -frame_pts 1 \
                $avif_enc \
                "$video_dir/frame_%05d.${avif_ext}" 2>/dev/null; then
                echo "avi-to-zmbc: multi-frame extraction failed, falling back to single thumbnail" >&2
                # Fallback: just extract the first frame
                ffmpeg -y -i "$input" -vframes 1 $avif_enc \
                    "$video_dir/${stem}.thumb.${avif_ext}" 2>/dev/null || true
            fi
            # Count extracted frames (guarded against pipefail when no matches)
            extracted_count=$(find "$video_dir" -maxdepth 1 -name "frame_*.${avif_ext}" 2>/dev/null | wc -l) || extracted_count=0
            echo "avi-to-zmbc: extracted $extracted_count screenshot ${fmt}s" >&2
        else
            echo "avi-to-zmbc: could not determine duration, extracting single thumbnail" >&2
            ffmpeg -y -i "$input" -vframes 1 $avif_enc \
                "$video_dir/${stem}.thumb.${avif_ext}" 2>/dev/null || true
        fi
        # Ensure the .thumb file exists (copy from first frame)
        thumb_file="$video_dir/${stem}.thumb.${avif_ext}"
        if [[ ! -f "$thumb_file" ]]; then
            first_frame=$(find "$video_dir" -maxdepth 1 -name "frame_*.${avif_ext}" 2>/dev/null | head -1) || first_frame=
            if [[ -n "$first_frame" ]]; then
                cp "$first_frame" "$thumb_file"
            fi
        fi
        if [[ -f "$thumb_file" ]]; then
            echo "avi-to-zmbc: thumbnail done — $(wc -c < "$thumb_file") bytes" >&2
        fi
    else
        echo "avi-to-zmbc: ffmpeg/ffprobe not found, skipping screenshots" >&2
    fi
fi

# ── Run the encoder ───────────────────────────────────────────────────────
echo "avi-to-zmbc: $input → $output" >&2
zmbc-encoder encode \
    --from-video "$input" \
    --output "$output" \
    --audio-codec opus --opus-bitrate 128 \
    "${extra_args[@]}"

# ── Report result ─────────────────────────────────────────────────────────
if [[ -f "$output" ]]; then
    out_bytes=$(wc -c < "$output")
    echo "avi-to-zmbc: done — $output ($out_bytes bytes)" >&2
else
    echo "avi-to-zmbc: FAILED — output not created" >&2
    exit 1
fi
