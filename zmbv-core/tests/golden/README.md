# `zmbv-core/tests/golden/` — committed regression fixtures

This directory holds **byte-exact reference outputs** consumed by
`zmbv-core`'s integration tests. Each golden captures the *expected*
output for a specific encode/decode pipeline so that CI can detect
when the pipeline silently drifts.

## Files

| File | Size | Format | Used by |
|------|------|--------|---------|
| `1337_long_frame0.rgba`  | 384×272×4 = 417,792 bytes | Raw RGBA (R, G, B, A per pixel, top-down) | `tests/pal8_1337_long_fixture_round_trip.rs` |

## `1337_long_frame0.rgba` — provenance and regeneration

This file is the **ground-truth RGBA frame 0** that the
post-fix `zmbc-encoder` (commit `0d02487` and later) must reproduce
**byte-exactly** when re-encoding the 30-frame pal8 fixture
`zmbc-encoder/test-fixtures/generated/1337_long_fixture.mkv` in
both modes.

The golden was generated *once* via ffmpeg's standard
two-pass pal8 quantize pipeline (palettegen → paletteuse =
"the canonical pal8 video reconstruction toolchain"), which is
what the encoder itself uses internally. By comparing the encoder's
output RGBA against ffmpeg's RGBA we lock down "the encoder
reconstructs frame 0 identically to ffmpeg's reference
reconstruction" — which is the OP's definition of *correct
round-trip* for pal8 sources.

### Recipe (run on the repo root)

The two steps below produce the file. They are unchanged from the
ones the `zmbc-encoder` invokes internally, so any drift between
the two indicates a real bug (or an ffmpeg version change that
should trigger a golden refresh).

```bash
FIXTURE=zmbc-encoder/test-fixtures/generated/1337_long_fixture.mkv
GOLDEN=zmbv-core/tests/golden/1337_long_frame0.rgba

# Pass 1: derive an optimal 256-color palette via palettegen in
# "full stats" mode (inspects every pixel in every frame; for a
# pal8 source this matches the encoder's own palette 1:1).
ffmpeg -y \
    -i "$FIXTURE" \
    -vf 'palettegen=stats_mode=full' \
    -frames:v 1 \
    -update 1 \
    /tmp/zmbv_pal8_palette.png

# Pass 2: re-quantize frame 0 with paletteuse, dither=none
# (deterministic — every pixel maps to exactly the nearest palette
# entry, no Floyd–Steinberg scribbles).
ffmpeg -y \
    -i "$FIXTURE" \
    -i /tmp/zmbv_pal8_palette.png \
    -frames:v 1 \
    -filter_complex '[0:v][1:v]paletteuse=dither=none' \
    -f rawvideo \
    -pix_fmt rgba \
    "$GOLDEN"
```

After regen:

```bash
# Verify size + sanity:
wc -c "$GOLDEN"                     # expect 417792 (= 384*272*4)
sha256sum "$GOLDEN"                  # expect 7134d77b32...d0de6 (current lock)

# Re-run the regression guard; both modes must be 100% pixel-exact:
cargo test -p zmbv-core \
    --test pal8_1337_long_fixture_round_trip
```

### When to regenerate

The golden is a snapshot, not a moving target. Regenerate **only**
when one of the following is intentionally changed:

- An ffmpeg version upgrade that legitimately alters palettegen's
  optimal palette (visible as a different golden crc32c — recorded
  in the commit message).
- An enhancement to the encoder's pal8 algorithm that correctly
  changes the encoder's output (e.g. better palette handling).
- A change to `1337_long_fixture.mkv` itself (different content
  on the same dims).

Do **not** regenerate to "make CI pass" — a failing golden means
the pipeline has drifted and the new commit should add the
diff catalog + diagnostic before flipping the golden.

### Why RGBA (not just RGB)

`frame.pixels` from `ZmbvDecoder::decode()` is RGBA by contract
(see `decoder.rs::DecodedFrame::pixels`). Comparing RGBA against
file-format RGBA keeps the two halves of the comparison in
identical formats — the green channel of pixel 17 lives at the
same byte offset in both. Stripping the alpha channel at the
golden would have hidden any alpha-from-index bugs that the
encoder introduces.
