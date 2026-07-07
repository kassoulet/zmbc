#!/usr/bin/env bash
#
# xmbv-prepack — re-pack a DOSBox-generated ZMBV+PCM AVI into a more-packed
# ZMBV (zlib level 9) + FLAC Matroska via ffmpeg. The DOSBox capture codec
# writes a ZMBV bitstream at the default zlib level (typically 6); this script
# bumps that to 9 (max) so the per-frame blocks compress tighter, and swaps
# the PCM audio track for FLAC at level 8 (matches `flac --best`).
# Matroska is used instead of AVI because FLAC in AVI is non-standard and
# causes GStreamer's avidemux to fail (audio/x-avi-unknown).
#
# Usage:
#   scripts/xmbv-prepack.sh <input.avi> [<output.mkv>]
#
# Exit codes:
#   64  — usage error (wrong argc)
#   66  — input file not found
#   69  — ffmpeg missing on PATH
#   *   — anything ffmpeg returns (typically 1 on encode error)
#
# Requirements:
#   - ffmpeg (≥ 4.x) compiled with the zmbv encoder.

set -euo pipefail

# ── Argument parsing ─────────────────────────────────────────────────────
if [[ $# -lt 1 || $# -gt 2 ]]; then
    cat >&2 <<'EOF'
xmbv-prepack: usage: xmbv-prepack.sh <input.avi> [<output.mkv>]

  Re-packs a DOSBox-generated ZMBV+PCM AVI into a maximally-compressed
  ZMBV (zlib level 9) + FLAC Matroska using ffmpeg.

  If <output.mkv> is omitted, the result is written to
  <input-dir>/<input-stem>.mkv.
EOF
    exit 64
fi

input=$1
output=${2:-}

# ── Pre-flight checks ─────────────────────────────────────────────────────
if [[ ! -f "$input" ]]; then
    echo "xmbv-prepack: no such file: $input" >&2
    exit 66
fi

if ! command -v ffmpeg >/dev/null 2>&1; then
    cat >&2 <<'EOF'
xmbv-prepack: ffmpeg not found on PATH.

  Install ffmpeg ≥ 4.x built with the zmbv encoder:
    Linux:  apt install ffmpeg  /  dnf install ffmpeg
    macOS:  brew install ffmpeg
    Source: https://ffmpeg.org/download.html
EOF
    exit 69
fi

# Some distro builds of ffmpeg omit the zmbv encoder. Probe for it directly
# so we fail fast with a clear message instead of dying deep inside libavcodec
# mid-encode. `-w` keeps `zmbv` from accidentally matching a future codec
# `zmbvfoo` that shares the prefix.
if ! ffmpeg -hide_banner -encoders 2>/dev/null | grep -w zmbv >/dev/null; then
    cat >&2 <<'EOF'
xmbv-prepack: the installed ffmpeg does not advertise a zmbv encoder.

  This script requires ffmpeg compiled with the zmbv codec. On Debian/Ubuntu
  the stock ffmpeg usually has it; on some distro splits (e.g. ffmpeg-light)
  it may be absent. Rebuild from source or install a full ffmpeg build.
EOF
    # Exit 70 (deliberately above sysexits.h's 69 cap) keeps zmbv-encoder-
    # missing distinguishable from ffmpeg-missing (69) for callers / CI logs.
    exit 70
fi

# Default output filename: <stem>.mkv alongside the input.
if [[ -z "$output" ]]; then
    input_dir=$(dirname -- "$input")
    stem=$(basename -- "$input" .avi)
    stem=${stem%.*}
    output="${input_dir}/${stem}.mkv"
fi

# Warn before ffmpeg -y clobbers an existing file.
if [[ -e "$output" ]]; then
    echo "xmbv-prepack: warning — overwriting existing file: $output" >&2
fi

# ── Inspect input streams so we can give the user actionable diagnostics. ─
probe=$(ffmpeg -hide_banner -i "$input" 2>&1 || true)
# Check stream #0:0 specifically — `-map 0:v:0` only encodes that one, so a
# multi-stream AVI where stream #1 is zmbv (but stream #0 isn't) would
# otherwise sneak through this guard silently.
if ! grep -qE 'Stream #0:0.*Video: zmbv' <<<"$probe"; then
    cat >&2 <<EOF
xmbv-prepack: WARNING — input does not look like a ZMBV video stream:

${probe}

Continuing anyway; ffmpeg will re-encode whatever the first video stream is.
EOF
fi
has_audio="no"
if grep -q "Audio:" <<<"$probe"; then
    has_audio="yes"
fi
echo "xmbv-prepack: detected audio stream: $has_audio" >&2

# ── Re-pack ───────────────────────────────────────────────────────────────
# Maps:
#   - 0:v:0        → first video stream (required)
#   - 0:a:0?       → first audio stream, OPTIONAL via trailing `?`
#
# Codecs:
#   - zmbv -compression_level 9   → tightest ZMBV packing
#   - flac -compression_level 8   → matches `flac --best`
# Container: Matroska (FLAC natively supported, unlike AVI).
echo "xmbv-prepack: $input → $output" >&2
ffmpeg -hide_banner -loglevel error -stats -y \
    -i "$input" \
    -map 0:v:0 -c:v zmbv -compression_level 9 \
    -map 0:a:0? -c:a flac -compression_level 8 \
    -f matroska \
    "$output"

in_bytes=$(wc -c < "$input")
out_bytes=$(wc -c < "$output")
# Compute a savings percentage that reads correctly even when the re-encode
# legitimately inflates the file (lossy edge cases on tiny inputs, e.g.
# flac overhead > pcm payload). Diff sign decides "smaller" vs "larger".
savings=$(awk -v a="$in_bytes" -v b="$out_bytes" '
    BEGIN {
        if (a <= 0) { print "0.0%"
        } else {
            diff = 100.0 * (a - b) / a
            if (diff < 0) printf "%.1f%% larger", -diff
            else if (diff == 0) print "0.0% (no change)"
            else printf "%.1f%% smaller", diff
        }
    }')
echo "xmbv-prepack: wrote $output  (${in_bytes} → ${out_bytes} bytes, ${savings})" >&2
