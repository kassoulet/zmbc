#!/usr/bin/env bash
# Build dav1d + decoder_bridge.c to WebAssembly (SIMD128, 8/10/12-bit).
# Output: src/dav1d/dav1d.js + dav1d.wasm (both committed, so nobody needs emsdk just to build the app).
#
# Needs emsdk on PATH (or EMSDK=/path/to/emsdk), plus meson and ninja.
set -euo pipefail

DAV1D_TAG="${DAV1D_TAG:-1.5.3}"
HERE="$(cd "$(dirname "$0")" && pwd)"
OUT="$HERE/../src/dav1d"
WORK="$HERE/build"

if ! command -v emcc >/dev/null; then
  # shellcheck disable=SC1091
  [ -n "${EMSDK:-}" ] && source "$EMSDK/emsdk_env.sh" >/dev/null 2>&1 || true
  # shellcheck disable=SC1091
  [ -f "$HOME/.cache/emsdk/emsdk_env.sh" ] && source "$HOME/.cache/emsdk/emsdk_env.sh" >/dev/null 2>&1 || true
  # shellcheck disable=SC1091
  [ -f "$HOME/.cache/emsdk/emsdk/emsdk_env.sh" ] && source "$HOME/.cache/emsdk/emsdk/emsdk_env.sh" >/dev/null 2>&1 || true
fi
command -v emcc >/dev/null || { echo "emcc not found: install emsdk and source emsdk_env.sh" >&2; exit 1; }

mkdir -p "$WORK" "$OUT"
[ -d "$WORK/dav1d" ] || git clone --depth 1 --branch "$DAV1D_TAG" https://code.videolan.org/videolan/dav1d.git "$WORK/dav1d"

# SIMD128: dav1d has no wasm assembly, so -msimd128 lets clang auto-vectorize
# the C fallbacks.
CFLAGS="-O3 -msimd128 -mbulk-memory"

cat > "$WORK/emscripten.cross" <<EOF
[binaries]
c = 'emcc'
ar = 'emar'
strip = 'emstrip'

[host_machine]
system = 'emscripten'
cpu_family = 'wasm32'
cpu = 'wasm32'
endian = 'little'

[built-in options]
c_args = [$(for f in $CFLAGS; do printf "'%s'," "$f"; done)]
EOF

rm -rf "$WORK/dav1d-build"
meson setup "$WORK/dav1d-build" "$WORK/dav1d" \
  --cross-file "$WORK/emscripten.cross" \
  --default-library=static --buildtype=release \
  -Denable_asm=false -Denable_tools=false -Denable_tests=false \
  -Denable_examples=false -Dbitdepths=8,16
ninja -C "$WORK/dav1d-build"

EXPORTS='["_init_decoder","_input_buffer","_decode_packet","_get_frame","_frame_info","_free_frame","_flush_decoder","_destroy_decoder"]'
# shellcheck disable=SC2086
emcc $CFLAGS "$HERE/decoder_bridge.c" "$WORK/dav1d-build/src/libdav1d.a" \
  -I"$WORK/dav1d/include" -I"$WORK/dav1d-build/include" -I"$WORK/dav1d-build/include/dav1d" \
  -o "$OUT/dav1d.js" \
  -sALLOW_MEMORY_GROWTH=1 -sMODULARIZE=1 -sEXPORT_ES6=1 -sEXPORT_NAME=createDav1d \
  -sENVIRONMENT=web,worker,node -sFILESYSTEM=0 -sSTACK_SIZE=1048576 \
  -sEXPORTED_FUNCTIONS="$EXPORTS" \
  -sEXPORTED_RUNTIME_METHODS='["HEAPU8","HEAPU32","HEAPF64"]'

ls -l "$OUT/dav1d.js" "$OUT/dav1d.wasm"
