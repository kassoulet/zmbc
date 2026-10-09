#!/usr/bin/env bash
# gen_bench_gops.sh — extract 8 frames from avi-repack videos as raw pixel
# data for use by zmbc-core/benches/decode_bench.rs.
#
# Prerequisites: ffmpeg on PATH, avi-repack/*.mkv files present.
# Output: zmbc-core/benches/data/{pal8,rgb565,xrgb8888}_*.bin
#
# Usage:
#   scripts/bench/gen_bench_gops.sh

set -euo pipefail

PROJECT="$(cd "$(dirname "$0")/../.." && pwd)"
DATA_DIR="$PROJECT/zmbc-core/benches/data"
mkdir -p "$DATA_DIR"

echo "=== Generating benchmark GOP data from avi-repack ==="
echo ""

# pal8: 1337.mkv (384×272) — 8 frames of palette-indexed pixels
# ffmpeg rawvideo pal8 prepends a 1024-byte RGBA palette before each frame.
# We strip the per-frame palettes and save the first frame's palette (RGB only).
echo "[pal8] avi-repack/1337.mkv → 384×272"
TMP_PAL8="$(mktemp)"
ffmpeg -y -v error \
    -i "$PROJECT/avi-repack/1337.mkv" \
    -vframes 8 \
    -f rawvideo \
    -pix_fmt pal8 \
    "$TMP_PAL8"
# Use python3 to: (a) extract first 768 bytes of palette as RGB,
# (b) strip 1024-byte per-frame palettes, keep only 384*272 index bytes per frame.
python3 -c "
with open('$TMP_PAL8', 'rb') as f:
    data = f.read()
FRAME_WITH_PAL = 1024 + 384*272
FRAME_INDICES = 384*272
NUM_FRAMES = 8
palette_rgba = data[:1024]
# RGBA -> RGB (drop alpha)
palette_rgb = b''.join(palette_rgba[i:i+3] for i in range(0, 1024, 4))
indices = b''
for i in range(NUM_FRAMES):
    offset = i * FRAME_WITH_PAL + 1024
    indices += data[offset:offset + FRAME_INDICES]
with open('$DATA_DIR/pal8_384x272.bin', 'wb') as f:
    f.write(indices)
with open('$DATA_DIR/pal8_384x272_palette.bin', 'wb') as f:
    f.write(palette_rgb)
print(f'indices={len(indices)} palette={len(palette_rgb)}')
"
rm -f "$TMP_PAL8"
BYTES=$(wc -c < "$DATA_DIR/pal8_384x272.bin")
echo "       indices: $BYTES bytes ($(( BYTES / 384 / 272 )) frames)"
PAL_BYTES=$(wc -c < "$DATA_DIR/pal8_384x272_palette.bin")
echo "       palette: $PAL_BYTES bytes (256 RGB entries)"

# rgb565le: women_007.mkv (320×240) — 8 frames of packed RGB565 LE
echo "[rgb565] avi-repack/women_007.mkv → 320×240"
ffmpeg -y -v error \
    -i "$PROJECT/avi-repack/women_007.mkv" \
    -vframes 8 \
    -f rawvideo \
    -pix_fmt rgb565le \
    "$DATA_DIR/rgb565_320x240.bin"
BYTES=$(wc -c < "$DATA_DIR/rgb565_320x240.bin")
echo "         $BYTES bytes ($(( BYTES / 320 / 240 / 2 )) frames)"

# bgr0: dope_003.mkv (320×200) — 8 frames of packed XRGB8888 LE (zmbc wire format)
echo "[xrgb8888] avi-repack/dope_003.mkv → 320×200"
ffmpeg -y -v error \
    -i "$PROJECT/avi-repack/dope_003.mkv" \
    -vframes 8 \
    -f rawvideo \
    -pix_fmt bgr0 \
    "$DATA_DIR/xrgb8888_320x200.bin"
BYTES=$(wc -c < "$DATA_DIR/xrgb8888_320x200.bin")
echo "           $BYTES bytes ($(( BYTES / 320 / 200 / 4 )) frames)"

echo ""
echo "=== Done ==="
ls -la "$DATA_DIR/"
