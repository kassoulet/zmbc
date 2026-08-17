# `zmbc-core/tests/vectors/` — conformance vectors (O.6 / E1)

This directory holds **golden `.zmbc` files** — one per pixel format — plus
expected RGBA frame dumps and a seek case. These vectors are the
canonical reference for an independent implementation to validate
against: any conformant reader must produce byte-identical RGBA when
decoding these files.

**Would have caught O.1 and O.2** (peek_frame_type cap + max-dimension
overflow) before those bugs shipped.

## Files

| File | Content | Purpose |
|------|---------|---------|
| `pal8_16x16_3f.zmbc` / `...f0.rgba` | Pal8, 16×16, 3 frames (K=3) | 8‑bit palette-indexed pixel format |
| `rgb555_16x16_3f.zmbc` / `...f0.rgba` | RGB555, 16×16, 3 frames (K=3) | 15‑bit direct colour (5‑5‑5) |
| `rgb565_16x16_3f.zmbc` / `...f0.rgba` | RGB565, 16×16, 3 frames (K=3) | 16‑bit direct colour (5‑6‑5) |
| `rgb888_16x16_3f.zmbc` / `...f0.rgba` | RGB888, 16×16, 3 frames (K=3) | 24‑bit RGB (planar keyframes) |
| `xrgb8888_16x16_3f.zmbc` / `...f0.rgba` | XRGB8888, 16×16, 3 frames (K=3) | 32‑bit XRGB (planar keyframes) |
| `seek_16x16_5g4f.zmbc` + `...f{0,5,10,15,19}.rgba` | RGB565, 16×16, 5 GOPs × 4 frames | Seek random-access validation |

Each `.rgba` file is raw `width × height × 4` bytes of RGBA8888
(row-major, top-down), matching the `DecodedFrame::pixels` contract.

## How the vectors are generated

The vectors are produced **entirely in-process** by the Rust generator in
`zmbc-core/tests/conformance_vectors.rs` (the `generate_conformance_vectors`
test, `#[ignore]`-gated). No ffmpeg, no external tooling, no encoder
subprocess — the generator calls `ZmbzEncoder::encode_keyframe` /
`encode_delta` directly, serialises `GopBlock`s, writes the at-start ZIDX index, and outputs deterministic byte-identical `.zmbc` files.

The expected RGBA for each frame is computed via `zmbc_core::raw_to_rgba`
on the source pixel data that was fed to the encoder — so the comparison
validates that `encode → decode` is an identity on top of the correct
`raw_to_rgba` expansion.

To regenerate (e.g. after a format change or a codec bugfix that
intentionally alters output):

```bash
cargo test -p zmbc-core --test conformance_vectors \
  generate_conformance_vectors -- --ignored --nocapture
```

Then verify the new files are correct:

```bash
cargo test -p zmbc-core --test conformance_vectors \
  validate_all_golden_vectors_headless
```

## What the validation checks

1. **Header correctness** — magic, version, width, height, pixel format,
   compression, framerate, frame count, GOP count.
2. **Per-chunk CRC-32C** — validated by `SeekableZmbcReader` on open (header, ZIDX, every GOP block).
3. **Frame 0 RGBA** — decoded via `SeekableZmbcReader::next_frame` +
   `ZmbzDecoder::decode_gop_atomic`, compared
   byte-for-byte against the committed `.rgba` golden.
4. **Seek accuracy** (seek vector only) — `seek_to_frame(N)` at five
   targets across the GOP schedule, each checked byte-exact against its
   committed `.rgba` file.

Any mismatch is a regression in the codec pipeline.
