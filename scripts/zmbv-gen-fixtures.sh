#!/usr/bin/env bash
#
# zmbv-gen-fixtures — generate longer (1-minute) ZMBV test fixtures.
#
# Each fixture is a 60-second clip starting at the 1-minute mark of its
# source. The -ss 60 offset skips the static opening (logo, title screen,
# fade-in) that most captured videos share, so the fixture exercises the
# codec on actual varying content rather than on a uniform opening frame.
#
# Sources:
#   - lavfi patterns (testsrc, testsrc2, mandelbrot) — always available,
#     useful for deterministic reproducible fixtures.
#   - avi-raw/*.avi — DOSBox captures, processed if any are present.
#
# Output:
#   - <output-dir>/<source>_long_fixture.mkv
#   (default: zmbc-encoder/test-fixtures/generated/ — kept separate from the
#   hand-curated short fixtures in zmbc-encoder/test-fixtures/.)
#
# Usage:
#   scripts/zmbv-gen-fixtures.sh [options]
#
# Options:
#   --output-dir DIR   Output directory
#                      (default: zmbc-encoder/test-fixtures/generated)
#   --offset SECONDS   Source offset to skip (default: 60)
#   --duration SECONDS Output clip length (default: 60)
#   --width PIXELS     lavfi video width  (default: 320)
#   --height PIXELS    lavfi video height (default: 200)
#   --framerate HZ     lavfi framerate    (default: 50)
#   -h, --help         Show this help
#
# Exit codes:
#   64  — usage error
#   69  — ffmpeg missing on PATH
#   70  — installed ffmpeg does not advertise the zmbv encoder
#   *   — anything ffmpeg returns (typically 1 on encode error)
#
# Requirements:
#   - ffmpeg (≥ 4.x) compiled with the zmbv encoder.

set -euo pipefail

# ── Defaults ──────────────────────────────────────────────────────────────
OUTPUT_DIR="zmbc-encoder/test-fixtures/generated"
OFFSET=60
DURATION=60
WIDTH=320
HEIGHT=200
FRAMERATE=50

# ── Help text ─────────────────────────────────────────────────────────────
show_help() {
    cat <<'EOF'
zmbv-gen-fixtures: generate longer (1-minute) ZMBV test fixtures.

Each fixture is a 60-second clip starting at the 1-minute mark of its
source (configurable via --offset and --duration). The 1-minute skip drops
the static opening (logo, title screen, fade-in) that most captured videos
share, so the fixture exercises the codec on actual varying content.

Sources:
  - lavfi patterns (testsrc, testsrc2, mandelbrot) — always available
  - avi-raw/*.avi — DOSBox captures, if present

Output:
  <output-dir>/<source>_long_fixture.mkv

Options:
  --output-dir DIR   Output directory
                     (default: zmbc-encoder/test-fixtures/generated)
  --offset SECONDS   Source offset to skip (default: 60)
  --duration SECONDS Output clip length (default: 60)
  --width PIXELS     lavfi video width  (default: 320)
  --height PIXELS    lavfi video height (default: 200)
  --framerate HZ     lavfi framerate    (default: 50)
  -h, --help         Show this help
EOF
}

# ── Argument parsing ─────────────────────────────────────────────────────
while [[ $# -gt 0 ]]; do
    case $1 in
        --output-dir) OUTPUT_DIR="$2"; shift 2 ;;
        --offset)     OFFSET="$2";     shift 2 ;;
        --duration)   DURATION="$2";   shift 2 ;;
        --width)      WIDTH="$2";      shift 2 ;;
        --height)     HEIGHT="$2";     shift 2 ;;
        --framerate)  FRAMERATE="$2";  shift 2 ;;
        -h|--help)    show_help; exit 0 ;;
        *)
            echo "zmbv-gen-fixtures: unknown option: $1" >&2
            echo "Try --help for usage." >&2
            exit 64
            ;;
    esac
done

# ── Pre-flight checks ─────────────────────────────────────────────────────
if ! command -v ffmpeg >/dev/null 2>&1; then
    cat >&2 <<'EOF'
zmbv-gen-fixtures: ffmpeg not found on PATH.

  Install ffmpeg ≥ 4.x built with the zmbv encoder:
    Linux:  apt install ffmpeg  /  dnf install ffmpeg
    macOS:  brew install ffmpeg
    Source: https://ffmpeg.org/download.html
EOF
    exit 69
fi

# `-w` keeps `zmbv` from accidentally matching a future codec
# `zmbvfoo` that shares the prefix.
if ! ffmpeg -hide_banner -encoders 2>/dev/null | grep -w zmbv >/dev/null; then
    cat >&2 <<'EOF'
zmbv-gen-fixtures: the installed ffmpeg does not advertise a zmbv encoder.

  This script requires ffmpeg compiled with the zmbv codec. On Debian/Ubuntu
  the stock ffmpeg usually has it; on some distro splits (e.g. ffmpeg-light)
  it may be absent. Rebuild from source or install a full ffmpeg build.
EOF
    exit 70
fi

mkdir -p "$OUTPUT_DIR"

# ── lavfi sources ─────────────────────────────────────────────────────────
# Each entry: <output_stem>|<lavfi_video_filter>|<lavfi_audio_filter>
# Audio is a sinewave at a distinct frequency per source so the fixtures
# are easy to tell apart by ear when played back.
LAVFI_SOURCES=(
    "testsrc|testsrc=size=${WIDTH}x${HEIGHT}:rate=${FRAMERATE}:duration=$((OFFSET + DURATION))|sine=frequency=440:sample_rate=44100"
    "testsrc2|testsrc2=size=${WIDTH}x${HEIGHT}:rate=${FRAMERATE}:duration=$((OFFSET + DURATION))|sine=frequency=880:sample_rate=44100"
    "mandelbrot|mandelbrot=size=${WIDTH}x${HEIGHT}:rate=${FRAMERATE}:maxiter=100|sine=frequency=220:sample_rate=44100"
    "pal8_testsrc|testsrc=size=${WIDTH}x${HEIGHT}:rate=${FRAMERATE}:duration=$((OFFSET + DURATION)),format=pal8|sine=frequency=660:sample_rate=44100|pal8|${FRAMERATE}"
)

# ── Custom lavfi sources (non-standard pix_fmt or framerate) ──────────────
# Each entry: <stem>|<video_filter>|<audio_filter>|<pix_fmt>|<framerate>
# Uses the lavfi pattern's rate= parameter for the framerate.
CUSTOM_SOURCES=(
    "rgb555_testsrc|testsrc=size=${WIDTH}x${HEIGHT}:rate=50:duration=$((OFFSET + DURATION))|sine=frequency=550:sample_rate=44100|rgb555le|50"
    "vfr-ntsc_testsrc|testsrc=size=${WIDTH}x${HEIGHT}:rate=30000/1001:duration=$((OFFSET + DURATION))|sine=frequency=770:sample_rate=44100|rgb565le|30000/1001"
    "vfr-5012_testsrc|testsrc=size=${WIDTH}x${HEIGHT}:rate=5012/100:duration=$((OFFSET + DURATION))|sine=frequency=990:sample_rate=44100|rgb565le|5012/100"
    # §3.3 RGB888 (24-bit) codec coverage — the encoder maps
    # `bgr24` → `PixelFormat::Rgb888` via `from_pix_fmt("bgr24")`.
    # Used by `e2e_lossless_round_trip.rs` to verify the planar R+G+B
    # keyframe body + PNG-Sub filter + inverse `rgba_to_bgr24`
    # repack round-trip byte-exactly.
    "bgr24_testsrc|testsrc=size=${WIDTH}x${HEIGHT}:rate=50:duration=0.6|sine=frequency=330:sample_rate=44100|bgr24|50"
)

# ── Helper: generate one lavfi fixture ────────────────────────────────────
# Arguments: stem, video_filter, audio_filter, pix_fmt, framerate
# The audio_filter argument is unused (it is $3 in the calling context),
# kept for uniformity with the LAVFI_SOURCES loop.
generate_lavfi_fixture() {
    local stem="$1"
    local video_filter="$2"
    local audio_filter="$3"
    local pix_fmt="$4"
    local framerate="$5"
    local out="$OUTPUT_DIR/${stem}_long_fixture.mkv"
    echo "=== $stem (lavfi, pix_fmt=$pix_fmt, rate=$framerate) ==="
    if [[ -e "$out" ]]; then
        echo "  (overwriting existing $out)" >&2
    fi
    if [[ "$pix_fmt" == "bgr24" ]]; then
        # 24-bit special case: zmbv only supports 8/15/16/32 bpp
        # (ffmpeg libavcodec/zmbv.c); `-pix_fmt bgr24` would be
        # silently padded to bgr0, breaking the e2e test's pix_fmt
        # probe. Encode as `rawvideo` in mkv with `-allow_raw_vfw 1`
        # so the source .mkv holds true bgr24 raw frames (verified
        # empirically: ffprobe reports codec_name=rawvideo,
        # pix_fmt=bgr24). 0.6 s = 30 frames @ 50 fps = ~5.8 MiB
        # keeps the fixture under the §6.0 50 MiB pre-push guard.
        ffmpeg -y -hide_banner -loglevel error -stats \
            -f lavfi -t 0.6 -i "$video_filter" \
            -f lavfi -t 0.6 -i "$audio_filter" \
            -ac 2 \
            -pix_fmt "$pix_fmt" \
            -c:v rawvideo \
            -c:a flac \
            -allow_raw_vfw 1 \
            -f matroska \
            "$out"
    else
        # Standard zmbv pass-through encoding (8/15/16/32 bpp).
        ffmpeg -y -hide_banner -loglevel error -stats \
            -f lavfi -t $((OFFSET + DURATION)) -i "$video_filter" \
            -f lavfi -t $((OFFSET + DURATION)) -i "$audio_filter" \
            -ss "$OFFSET" \
            -ac 2 \
            -pix_fmt "$pix_fmt" \
            -c:v zmbv -compression_level 9 \
            -c:a flac -compression_level 8 \
            -f matroska \
            "$out"
    fi
    echo "  wrote $out ($(wc -c < "$out") bytes)"
}

for entry in "${LAVFI_SOURCES[@]}"; do
    IFS='|' read -r stem video_filter audio_filter pix_fmt framerate <<< "$entry"
    # If pix_fmt and framerate are missing from old-style entries, detect them.
    if [[ -z "$pix_fmt" ]]; then
        if [[ "$stem" == pal8_* ]]; then
            pix_fmt="pal8"
        else
            pix_fmt="rgb565le"
        fi
    fi
    if [[ -z "$framerate" ]]; then
        framerate="$FRAMERATE"
    fi
    generate_lavfi_fixture "$stem" "$video_filter" "$audio_filter" "$pix_fmt" "$framerate"
done

for entry in "${CUSTOM_SOURCES[@]}"; do
    IFS='|' read -r stem video_filter audio_filter pix_fmt framerate <<< "$entry"
    generate_lavfi_fixture "$stem" "$video_filter" "$audio_filter" "$pix_fmt" "$framerate"
done

# Probe the duration of a media file via ffprobe. Returns the duration
# as a string on success, or an empty string on any failure (missing
# file, ffprobe not on PATH, malformed input). The empty-string
# return lets the caller distinguish "probe failed" from "source is
# 0 seconds long" in its skip message.
probe_duration() {
    local path=$1
    ffprobe -v error -show_entries format=duration \
        -of csv=p=0 "$path" 2>/dev/null \
        | head -1
}

# ── avi-raw sources ───────────────────────────────────────────────────────
# `-ss` before `-i` does fast input seeking (keyframe-aligned, then
# decode-forward to the exact frame). `-t` after `-i` caps the output.
shopt -s nullglob
avi_count=0
skipped_count=0
for avi in avi-raw/*.avi; do
    [[ -f "$avi" ]] || continue
    stem=$(basename "$avi" .avi)

    # If the source is shorter than OFFSET + DURATION we can't get a
    # full DURATION-second clip starting at OFFSET. Print a clear
    # SKIPPED line so the user knows which sources were excluded and
    # can drop --offset or pick a longer source to include them.
    source_duration=$(probe_duration "$avi")
    required=$((OFFSET + DURATION))
    if [[ -z "$source_duration" ]]; then
        echo "=== $stem (avi-raw) — SKIPPED ==="
        echo "  could not probe duration of $avi (ffprobe failed or file unreadable)"
        skipped_count=$((skipped_count + 1))
        continue
    fi
    if awk -v d="$source_duration" -v r="$required" \
            'BEGIN { exit !(d+0 < r) }'; then
        echo "=== $stem (avi-raw) — SKIPPED ==="
        echo "  source is ${source_duration}s, need at least ${required}s for -ss $OFFSET -t $DURATION"
        echo "  drop --offset or pick a longer source to include this fixture"
        skipped_count=$((skipped_count + 1))
        continue
    fi

    # Warn before ffmpeg's `-y` clobbers an existing output, matching
    # the guard in zmbv-repack.sh so the user gets one chance to
    # back up the previous fixture.
    out="$OUTPUT_DIR/${stem}_long_fixture.mkv"
    if [[ -e "$out" ]]; then
        echo "  (overwriting existing $out)" >&2
    fi

    out="$OUTPUT_DIR/${stem}_long_fixture.mkv"
    echo "=== $stem (avi-raw) ==="
    if ffmpeg -y -hide_banner -loglevel error -stats \
        -ss "$OFFSET" -i "$avi" -t "$DURATION" \
        -c:v zmbv -compression_level 9 \
        -c:a flac -compression_level 8 \
        -f matroska \
        "$out"; then
        echo "  wrote $out ($(wc -c < "$out") bytes)"
        avi_count=$((avi_count + 1))
    else
        echo "  failed: $avi" >&2
        # Remove the partial output so subsequent runs don't pick up
        # a truncated file.
        rm -f "$out"
    fi
done

if [[ $avi_count -eq 0 && $skipped_count -eq 0 ]]; then
    echo
    echo "(no avi-raw/*.avi files found — only lavfi fixtures were generated)"
fi

echo
echo "Done. Fixtures in: $OUTPUT_DIR"
ls -lh "$OUTPUT_DIR"
