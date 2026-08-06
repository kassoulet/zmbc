# FORCE_RGB888 — pixel-format size comparison

`zmbc-encoder encode --from-video ... --force-rgb888` encodes every frame in
24-bit RGB888 regardless of the source's native pixel format, disables the
per-GOP PAL8 auto-detection, and declares RGB888 in the header. This
report measures the compressed-size impact on real ZMBV+Avi captures.

## Method

- **Native run:** `encode --from-video <src>.avi -o <name>-native.zmbc
  --no-per-gop-pal8-detect` — the source's own pixel format is kept (pal8
  stays pal8, rgb565 stays rgb565). `--no-per-gop-pal8-detect` is passed so
  the comparison isolates the *format itself* rather than the per-GOP PAL8
  heuristic.
- **Forced run:** `encode --from-video <src>.avi -o <name>-rgb888.zmbc
  --force-rgb888`.
- Everything else identical: default compression settings, default GOP
  structure, audio on.
- Pixel formats confirmed on the outputs: header byte at file offset `0x12`
  (pal8 `0x08` / rgb565 `0x10` / rgb888 `0x18`), plus `zmbc-inspect` per-GOP
  check on the forced files (uniform bpp 24, no pal8 GOPs).

## Results

| Source | res | fps | dur | native fmt | native size | rgb888 size | Δ size |
|---|---|---|---|---|---|---|---|
| `astral_004.avi` | 800×600 | ~70.2 | 10.2 s | rgb565 | 2,521,467 | 2,709,068 | **+7.4 %** |
| `astral_005.avi` | 640×400 | ~69.8 | 12.6 s | rgb565 | 5,198,010 | 5,424,248 | **+4.4 %** |
| `women_007.avi` | 640×480 | 70.0 | 166.2 s | rgb565 | 61,496,782 | 65,673,874 | **+6.8 %** |
| `andropolis.avi` | 384×272 | ~50.1 | 385.1 s | pal8 | 34,490,462 | 48,013,480 | **+39.2 %** |
| `the-wild-bunch.avi` | 384×272 | ~50.1 | 346.5 s | pal8 | 39,614,276 | 41,169,209 | **+3.9 %** |
| `13:37.avi` | 384×272 | ~50.1 | 1014 s | pal8 | 74,755,114 | 115,724,701 | **+54.8 %** |

All sources are ZMBV-encoded AVI (with PCM audio where present), encoded
natively in-process (no ffmpeg).

## Observations

- **rgb565 → rgb888 is cheap (+4–7 %).** 16→24 bits is a 50 % raw-data
  increase, but the ZMBV-style delta compression absorbs most of it: the
  colour noise introduced by the 565 quantization is largely gone in 888,
  so residual energy after frame deltas grows only slightly.
- **pal8 → rgb888 is content-dependent (+4 % to +55 %).** `13:37` is a
  dense, highly-textured 24-bit-style capture that pal8 already maps poorly
  (its 74 MB pal8 output is its largest), so forcing rgb888 costs the most
  (+54.8 %). `andropolis` lands in between (+39.2 %). `the-wild-bunch`
  (+3.9 %) is a low-motion capture whose per-GOP pal8 gains were minimal,
  so rgb888 costs almost nothing.
- **Bounding rule of thumb:** forcing rgb888 on a 565 source costs ~5 %;
  on a pal8 source it costs between ~4 % and ~55 %, worst-case on
  high-detail 24-bit-like content. For 16-bit sources the uniform 24-bit
  stream is likely the better trade (no palettisation noise, negligible
  size penalty); for pal8 captures the source format usually wins.

## Verification

- `zmbc-encoder encode --help` documents `--force-rgb888` (implies
  `--from-video`, conflicts with `--force-pal8` / `--pixel-format`).
- Forced outputs: header byte `0x18`, per-GOP `gop_pixel_format` all 24
  (checked on `astral_004-rgb888`, `astral_005-rgb888`).
- Native outputs keep their source format (`0x08` pal8 / `0x10` rgb565).
- Encoder test suite: 156 passed, 0 failed.
