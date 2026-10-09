#!/usr/bin/env bash
#
# zmbv-to-av1 — transcode a DOSBox-generated ZMBV+PCM AVI capture into a
# high-quality AV1 + Opus Matroska via ffmpeg. Unlike `zmbv-repack.sh` (which
# stays lossless: ZMBV zlib-9 + FLAC) this is a LOSSY conversion, meant for
# publishing/sharing a capture where a ~20× smaller file matters more than
# bit-exactness. The `.zmbc` pipeline still wants the lossless repack.
#
# Why these settings, for low-resolution game captures specifically:
#
#   * libaom-av1, not libsvtav1 — libaom is the only AV1 encoder in ffmpeg
#     that accepts 4:4:4 input, and it has the screen-content coding tools
#     (palette prediction + intra block copy) that pixel art and text modes
#     were practically designed for. Measured on a 720x400 / 70 fps DOSBox
#     capture at CRF 20: libaom 4:4:4 = 36 KiB, libsvtav1 preset 4 at 4:2:0
#     = 61 KiB — 40% smaller AND with the chroma kept. Set
#     AV1_ENCODER=libsvtav1 when you need the speed instead (see below).
#   * yuv444p — 4:2:0 halves chroma resolution in both axes, which on a
#     320x200 sprite or an 8x16 text glyph means single-pixel colour detail
#     is averaged away. 4:4:4 costs AV1 profile 1 ("High"): software
#     decoders (dav1d, so browsers/mpv/VLC) handle it fine, most hardware
#     decoders do not. AV1_PIX_FMT=yuv420p if you need HW decode.
#   * cpu-used 6 — on this content cpu-used 4 measured both slower (110s vs
#     68s) and very slightly larger, so the extra effort buys nothing.
#   * full-range bt709, tagged — the capture is RGB from a PC display, so
#     converting into limited range would throw away ~13% of the code
#     points before the encoder even sees them.
#   * CRF 20 — effectively transparent here, and the rate-distortion curve
#     is so flat on this content that going lossier is not worth it. On 200
#     frames of a 384x272 pal8 demo capture, PSNR vs a lossless 4:4:4
#     reference: CRF 14 = 66.6 dB / 239 KiB, CRF 20 = 63.6 dB / 220 KiB,
#     CRF 32 = 56.1 dB / 194 KiB — 10 dB thrown away to save 19%.
#   * Opus 128 kbps VBR at compression_level 10. DOSBox usually captures
#     44.1 kHz PCM; Opus only codes 48 kHz internally, so resample once
#     explicitly rather than leaving it to an implicit filter.
#
# Known cosmetic noise: reading the finished file back logs exactly one
# "Error parsing Opus packet header." This is an ffmpeg (8.0.1) quirk in the
# Matroska→Opus path — it reproduces on a bare
# `ffmpeg -i x.avi -vn -c:a libopus -f matroska out.mka` with no options at
# all, and never in Ogg. The audio still decodes in full at the right
# duration; nothing here causes it and nothing here can suppress it.
#
# libaom is SLOW here — expect roughly 0.05× realtime (~20 minutes of encode
# per minute of capture) because a 720x400 frame gives row-mt almost nothing
# to parallelise. That is the price of the size/quality above; use
# AV1_ENCODER=libsvtav1 for a ~4× faster, 4:2:0, larger result.
#
# Usage:
#   scripts/zmbv-to-av1.sh <input.avi> [<output.mkv>]
#
# Environment overrides:
#   AV1_ENCODER         libaom-av1 (default) | libsvtav1
#   AV1_CRF             quality, lower = better (default 20)
#   AV1_CPU_USED        libaom speed 0-8, higher = faster (default 6)
#   AV1_PRESET          libsvtav1 speed -1..13, higher = faster (default 4)
#   AV1_PIX_FMT         yuv444p (default) | yuv420p | gbrp | 10-bit variants
#                       (libsvtav1 only does yuv420p / yuv420p10le)
#   AV1_KEYINT_SECONDS  keyframe interval in seconds (default 10); the
#                       libaom default is ~9999 frames, which makes seeking
#                       in a player miserable
#   OPUS_BITRATE        audio bitrate (default 128k)
#   AV1_HALF_RES        set to 1 to halve each dimension (e.g. 640x480→320x240)
#                       using nearest-neighbor (no interpolation), preserving
#                       pixel-perfect appearance for pixel art / text modes
#   AV1_FORCE_INTEGER_ZOOM  set to 1 to force integer zoom (legacy heuristic),
#                       set to "auto" to use zmbc-integer-zoom for real detection,
#                       set to 0 or unset to disable (default 0)
#
# Exit codes:
#   64  — usage error (wrong argc, or bad AV1_ENCODER)
#   66  — input file not found
#   69  — ffmpeg missing on PATH
#   70  — ffmpeg has no AV1 encoder of the requested kind
#   71  — ffmpeg has no libopus encoder
#   *   — anything ffmpeg returns (typically 1 on encode error)
#
# Requirements:
#   - ffmpeg (≥ 6.x) built with libaom-av1 (or libsvtav1) and libopus.

set -euo pipefail

# ── Tunables ──────────────────────────────────────────────────────────────
encoder=${AV1_ENCODER:-libaom-av1}
crf=${AV1_CRF:-20}
cpu_used=${AV1_CPU_USED:-6}
preset=${AV1_PRESET:-4}
pix_fmt=${AV1_PIX_FMT:-yuv444p}
keyint_seconds=${AV1_KEYINT_SECONDS:-10}
opus_bitrate=${OPUS_BITRATE:-128k}
half_res=${AV1_HALF_RES:-0}
force_integer_zoom=${AV1_FORCE_INTEGER_ZOOM:-0}

show_help() {
    cat >&2 <<'EOF'
zmbv-to-av1: usage: zmbv-to-av1.sh <input.avi> [<output.mkv>]

  Transcodes a DOSBox-generated ZMBV+PCM AVI into AV1 + Opus in Matroska,
  tuned for low-resolution game captures:
    - Video: libaom-av1, CRF 20, cpu-used 6, yuv444p full-range bt709,
             tune-content=screen (palette + intra block copy)
    - Audio: libopus, 128 kbps VBR, compression_level 10, 48 kHz
    - Container: Matroska

  This is LOSSY. For a lossless re-pack use scripts/zmbv-repack.sh instead.

  If <output.mkv> is omitted, the result is written to
  <input-dir>/<input-stem>.av1.mkv — the `.av1` infix keeps it from
  colliding with zmbv-repack.sh's <input-stem>.mkv.

  Overrides: AV1_ENCODER AV1_CRF AV1_CPU_USED AV1_PRESET AV1_PIX_FMT
             AV1_KEYINT_SECONDS OPUS_BITRATE AV1_HALF_RES AV1_FORCE_INTEGER_ZOOM   (see the script header)

  AV1_FORCE_INTEGER_ZOOM: 0=disable (default), 1=force (legacy), "auto"=real detection
EOF
}

# ── Argument parsing ─────────────────────────────────────────────────────
if [[ $# -gt 0 ]]; then
    case $1 in
        -h|--help) show_help; exit 0 ;;
        -*) echo "zmbv-to-av1: unknown option: $1" >&2; show_help; exit 64 ;;
    esac
fi

if [[ $# -lt 1 || $# -gt 2 ]]; then
    show_help
    exit 64
fi

input=$1
output=${2:-}

case $encoder in
    libaom-av1|libsvtav1) ;;
    *)
        echo "zmbv-to-av1: AV1_ENCODER must be libaom-av1 or libsvtav1, got: $encoder" >&2
        exit 64
        ;;
esac

# ── Pre-flight checks ─────────────────────────────────────────────────────
if [[ ! -f "$input" ]]; then
    echo "zmbv-to-av1: no such file: $input" >&2
    exit 66
fi

if ! command -v ffmpeg >/dev/null 2>&1; then
    cat >&2 <<'EOF'
zmbv-to-av1: ffmpeg not found on PATH.

  Install ffmpeg ≥ 6.x built with libaom-av1 and libopus:
    Linux:  apt install ffmpeg  /  dnf install ffmpeg
    macOS:  brew install ffmpeg
    Source: https://ffmpeg.org/download.html
EOF
    exit 69
fi

# Probe the encoder list once and grep the capture, so a slow ffmpeg startup
# is paid a single time no matter how many encoders we check for. `-w` stops
# `libsvtav1` from matching a hypothetical `libsvtav1foo`.
encoders=$(ffmpeg -hide_banner -encoders 2>/dev/null || true)

if ! grep -w -- "$encoder" <<<"$encoders" >/dev/null; then
    cat >&2 <<EOF
zmbv-to-av1: the installed ffmpeg does not advertise the $encoder encoder.

  Available AV1 encoders in this build:
$(grep -iE '\bav1\b' <<<"$encoders" || echo "    (none)")

  Debian/Ubuntu ship libaom-av1 and libsvtav1 in the stock ffmpeg; some
  distro splits (e.g. ffmpeg-light) drop them. Pick one of the encoders
  listed above via AV1_ENCODER=, or install a full ffmpeg build.
EOF
    exit 70
fi

if ! grep -w -- libopus <<<"$encoders" >/dev/null; then
    cat >&2 <<'EOF'
zmbv-to-av1: the installed ffmpeg does not advertise the libopus encoder.

  ffmpeg's native `opus` encoder is marked experimental and produces
  noticeably worse audio, so this script requires libopus rather than
  silently falling back to it.
EOF
    exit 71
fi

# libsvtav1 only accepts 4:2:0. Downgrade rather than letting ffmpeg pick a
# format silently, so the operator knows the chroma was dropped.
if [[ $encoder == libsvtav1 && $pix_fmt != yuv420p && $pix_fmt != yuv420p10le ]]; then
    echo "zmbv-to-av1: libsvtav1 cannot encode $pix_fmt — falling back to yuv420p" >&2
    pix_fmt=yuv420p
fi

# Default output filename: <stem>.av1.mkv alongside the input.
if [[ -z "$output" ]]; then
    input_dir=$(dirname -- "$input")
    stem=$(basename -- "$input" .avi)
    stem=${stem%.*}
    output="${input_dir}/${stem}.av1.mkv"
fi

# Warn before ffmpeg -y clobbers an existing file.
if [[ -e "$output" ]]; then
    echo "zmbv-to-av1: warning — overwriting existing file: $output" >&2
fi

# ── Inspect input streams so we can give the user actionable diagnostics. ─
probe=$(ffmpeg -hide_banner -i "$input" 2>&1 || true)
# Check stream #0:0 specifically — `-map 0:v:0` only encodes that one, so a
# multi-stream AVI where stream #1 is zmbv (but stream #0 isn't) would
# otherwise sneak through this guard silently.
if ! grep -qE 'Stream #0:0.*Video: zmbv' <<<"$probe"; then
    cat >&2 <<EOF
zmbv-to-av1: WARNING — input does not look like a ZMBV video stream:

${probe}

Continuing anyway; ffmpeg will re-encode whatever the first video stream is.
EOF
fi
has_audio="no"
if grep -q "Audio:" <<<"$probe"; then
    has_audio="yes"
fi

# ── Keyframe interval ─────────────────────────────────────────────────────
# libaom's own kf_max_dist default is ~9999 frames, i.e. effectively one
# keyframe for a short capture, which makes seeking in a player crawl.
# Derive `-g` from the real framerate instead. DOSBox captures land on odd
# rates (70.09 fps for 720x400 text mode), so read it rather than guessing.
fps=$(ffprobe -v error -select_streams v:0 \
        -show_entries stream=r_frame_rate -of csv=p=0 -- "$input" 2>/dev/null || true)
if [[ -z ${fps//[[:space:]]/} || $fps == 0/0 ]]; then
    echo "zmbv-to-av1: warning — could not read the input framerate" \
         "(no ffprobe, or a malformed AVI header); assuming 30 fps for -g" >&2
fi
# ffprobe reports a rational ("7009/100"); resolve it to both the keyframe
# distance ffmpeg wants and a decimal for the log line.
read -r keyint fps_decimal < <(awk -v rate="$fps" -v secs="$keyint_seconds" '
    BEGIN {
        n = split(rate, p, "/")
        f = (n == 2 && p[2] + 0 != 0) ? p[1] / p[2] : rate + 0
        # Fall back to 30 fps if r_frame_rate was empty/unparseable ("0/0"
        # happens on malformed AVI headers) so `-g` is never 0 or negative.
        if (f <= 0) f = 30
        k = int(f * secs + 0.5)
        if (k < 1) k = 1
        printf "%d %.2f\n", k, f
    }')

# ── Build the colour pipeline ─────────────────────────────────────────────
# A DOSBox capture is RGB straight off a PC display: no primaries/transfer
# tag, and every one of the 256 levels per channel is meaningful. So the
# matrix conversion has to be full-range (limited range would throw away
# ~13% of the code points before the encoder ever sees them), and the result
# has to be *labelled*, or players guess — and they mostly guess limited-
# range BT.601, which visibly crushes the blacks and shifts the hues.
#
# `setparams` does the labelling rather than ffmpeg's -color_* output
# options: with a filtergraph in play those options are overwritten by the
# properties the graph negotiates, so -color_trc / -color_primaries silently
# come out `unknown` in the file. They are still passed alongside, for the
# container-level colour elements.
#
# RGB pixel formats (gbrp*) skip the matrix entirely — identity matrix, no
# RGB→YUV conversion, so the colour survives exactly. Bigger files and
# thinner player support; that is the trade.
# Optional real integer zoom detection using zmbc-integer-zoom binary
# If AV1_FORCE_INTEGER_ZOOM=auto, run the detector and apply the correct scale
# If AV1_FORCE_INTEGER_ZOOM=1, force integer zoom (legacy behavior)
# If AV1_FORCE_INTEGER_ZOOM=0 or unset, no integer zoom
detect_zoom_filter() {
    local input="$1"
    local detector="${ZMBC_INTEGER_ZOOM_BIN:-$(command -v zmbc-integer-zoom || true)}"

    if [[ -z "$detector" || ! -x "$detector" ]]; then
        echo "zmbv-to-av1: warning — zmbc-integer-zoom not found at $detector, skipping integer zoom detection" >&2
        echo ""
        return
    fi
    
    local result
    result=$("$detector" --input "$input" --frames 5 --json 2>/dev/null) || return
    
    local is_zoom base_w base_h zoom_x zoom_y
    is_zoom=$(echo "$result" | grep -o '"is_integer_zoom": true' || echo "")
    base_w=$(echo "$result" | grep -o '"base_width": [0-9]*' | cut -d' ' -f2)
    base_h=$(echo "$result" | grep -o '"base_height": [0-9]*' | cut -d' ' -f2)
    zoom_x=$(echo "$result" | grep -o '"zoom_x": [0-9]*' | cut -d' ' -f2)
    zoom_y=$(echo "$result" | grep -o '"zoom_y": [0-9]*' | cut -d' ' -f2)
    
    if [[ -n "$is_zoom" && -n "$base_w" && -n "$base_h" && -n "$zoom_x" && -n "$zoom_y" ]]; then
        echo "zmbv-to-av1: detected integer zoom ${zoom_x}x ${base_w}x${base_h} → ${zoom_x}x${zoom_y}" >&2
        echo "scale=${base_w}:${base_h}:flags=neighbor,"
    else
        echo ""
    fi
}

# Optional half-resolution with nearest-neighbor (pixel-perfect for pixel art)
if [[ $half_res == 1 ]]; then
    half_scale="scale=iw/2:ih/2:flags=neighbor,"
else
    half_scale=""
fi

# Integer zoom detection
zoom_filter=""
if [[ $force_integer_zoom == 1 ]]; then
    # Legacy: force integer zoom with heuristic
    zoom_filter="scale='min(1,iw/320)*320:min(1,ih/200)*200:flags=neighbor',"
elif [[ ${AV1_FORCE_INTEGER_ZOOM:-0} == "auto" ]]; then
    # Real detection using zmbc-integer-zoom
    zoom_filter=$(detect_zoom_filter "$input")
fi

case $pix_fmt in
    gbrp*)
        video_filter="${zoom_filter}${half_scale}format=${pix_fmt}"
        video_filter+=",setparams=range=pc:color_primaries=bt709:color_trc=bt709:colorspace=gbr"
        # Value 0 (identity/RGB), whose spelling differs by layer: the
        # setparams filter calls it `gbr`, the encoder option calls it `rgb`.
        color_args=(-colorspace rgb -color_primaries bt709 -color_trc bt709 -color_range pc)
        ;;
    *)
        video_filter="${zoom_filter}${half_scale}scale=in_range=full:out_range=full:out_color_matrix=bt709,format=${pix_fmt}"
        video_filter+=",setparams=range=pc:color_primaries=bt709:color_trc=bt709:colorspace=bt709"
        color_args=(-colorspace bt709 -color_primaries bt709 -color_trc bt709 -color_range pc)
        ;;
esac

# ── Build the encoder-specific argument list ──────────────────────────────
if [[ $encoder == libaom-av1 ]]; then
    # -b:v 0 is what puts libaom in true constant-quality mode; without it
    # CRF is interpreted as a *cap* on a constrained-quality run.
    # tune-content=screen forces the screen-content tools on instead of
    # trusting libaom's auto-detector to notice the content is pixel art.
    # Workaround for libaom assertion failure in pass2_strategy.c:4151:
    # disable row-mt, use tiles=2x1, and disable lookahead (lag-in-frames=0)
    # to avoid the internal two-pass code path that triggers the assertion.
    video_args=(
        -c:v libaom-av1
        -crf "$crf" -b:v 0
        -cpu-used "$cpu_used"
        -row-mt 0 -threads 0 -tiles 2x1 -lag-in-frames 0
        -aom-params "tune-content=screen"
        -g "$keyint"
    )
    speed_label="cpu-used $cpu_used"
else
    # scm=1 is SVT-AV1's screen-content mode; tune=0 optimises for
    # subjective quality rather than PSNR.
    video_args=(
        -c:v libsvtav1
        -crf "$crf"
        -preset "$preset"
        -svtav1-params "scm=1:tune=0"
        -g "$keyint"
    )
    speed_label="preset $preset"
fi

# ── Transcode ─────────────────────────────────────────────────────────────
# Maps:
#   - 0:v:0        → first video stream (required)
#   - 0:a:0?       → first audio stream, OPTIONAL via trailing `?`
echo "zmbv-to-av1: $input → $output" >&2
half_label=""
[[ $half_res == 1 ]] && half_label=" (half-res, nearest-neighbor)"
echo "zmbv-to-av1: video $encoder crf $crf, $speed_label, $pix_fmt, keyint ${keyint}f (~${keyint_seconds}s @ ${fps_decimal} fps)${half_label}" >&2
echo "zmbv-to-av1: audio libopus $opus_bitrate vbr (input audio stream: $has_audio)" >&2

ffmpeg -hide_banner -loglevel error -stats -y \
    -i "$input" \
    -map 0:v:0 \
    -vf "$video_filter" \
    "${video_args[@]}" \
    "${color_args[@]}" \
    -map 0:a:0? -c:a libopus -b:a "$opus_bitrate" \
    -vbr on -compression_level 10 -application audio -ar 48000 \
    -f matroska \
    "$output"

in_bytes=$(wc -c < "$input")
out_bytes=$(wc -c < "$output")
# Same sign-aware savings math as zmbv-repack.sh: a lossy transcode of a
# tiny input can still come out larger once container + Opus overhead land.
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
echo "zmbv-to-av1: wrote $output  (${in_bytes} → ${out_bytes} bytes, ${savings})" >&2
