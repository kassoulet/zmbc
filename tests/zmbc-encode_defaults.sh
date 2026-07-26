#!/usr/bin/env bash
#
# tests/zmbc-encode_defaults.sh
#
# Plain-shell regression tests for the default output behaviour of
# scripts/zmbc-encode.sh. Exits non-zero on any failure.
#
# Requires:
#   - zmbc-encoder binary (target/release, target/debug, or on PATH)
#   - a small fixture under zmbc-encoder/test-fixtures/

set -euo pipefail

script_dir="$(cd "$(dirname "$0")" && pwd)"
project_root="$(cd "$script_dir/.." && pwd)"
encoder_script="$project_root/scripts/zmbc-encode.sh"
fixture="$project_root/zmbc-encoder/test-fixtures/xtal_004_fixture.mkv"

if [[ ! -f "$fixture" ]]; then
    echo "fixture not found: $fixture" >&2
    exit 1
fi

# Verify we can locate an encoder binary (the script will also look, but
# failing fast here gives a clearer message).
stem="xtal_004_fixture"

cleanup() {
    rm -rf "$tmp_dir"
}

tmp_dir="$(mktemp -d)"
trap cleanup EXIT

echo "=== default produces only m1 (zstd+Opus) ==="
bash "$encoder_script" \
    --output-dir "$tmp_dir" \
    --no-report \
    --no-summary-report \
    "$fixture"
[[ -f "$tmp_dir/${stem}-m1.zmbc" ]]
[[ ! -f "$tmp_dir/${stem}-m0.zmbc" ]]
echo "PASS: default is m1-only"

cleanup
tmp_dir="$(mktemp -d)"

echo "=== --kfN default produces only m1 variants ==="
bash "$encoder_script" \
    --output-dir "$tmp_dir" \
    --no-report \
    --no-summary-report \
    --kfN \
    "$fixture"
[[ -f "$tmp_dir/${stem}-m1.zmbc" ]]
[[ ! -f "$tmp_dir/${stem}-m0.zmbc" ]]
[[ -f "$tmp_dir/${stem}-m1-kf64.zmbc" ]]
[[ ! -f "$tmp_dir/${stem}-m0-kf64.zmbc" ]]
echo "PASS: --kfN default is m1-only"

cleanup
tmp_dir="$(mktemp -d)"

echo "=== --legacy-zlib produces both m0 and m1 ==="
bash "$encoder_script" \
    --output-dir "$tmp_dir" \
    --no-report \
    --no-summary-report \
    --legacy-zlib \
    "$fixture"
[[ -f "$tmp_dir/${stem}-m1.zmbc" ]]
[[ -f "$tmp_dir/${stem}-m0.zmbc" ]]
echo "PASS: --legacy-zlib produces m0 and m1"

cleanup
tmp_dir="$(mktemp -d)"

echo "=== --legacy-zlib --kfN produces all variant files ==="
bash "$encoder_script" \
    --output-dir "$tmp_dir" \
    --no-report \
    --no-summary-report \
    --legacy-zlib \
    --kfN \
    "$fixture"
for suffix in m1 m0 m1-kf64 m0-kf64 m1-kf128 m0-kf128 m1-kf256 m0-kf256; do
    [[ -f "$tmp_dir/${stem}-${suffix}.zmbc" ]]
done
echo "PASS: --legacy-zlib --kfN produces all variants"

echo ""
echo "All zmbc-encode default tests passed."
