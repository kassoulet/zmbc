# Changelog — zmbv.tv

All notable changes to this project are documented here.

The format follows [Keep a Changelog](https://keepachangelog.com/), and
versioning follows [Semantic Versioning 2.0](https://semver.org/) per
[`VERSIONING.md`](./VERSIONING.md).

All five workspace crates (`zmbc-core`, `zmbc-encoder`, `zmbc-player`,
`zmbc-inspect`, `zmbc-server`) are released in lockstep at the same version.

---

## [Unreleased] — 0.1.0-dev

### Added- **Streaming GOP video decoder** — `GopStreamDecoder` in
  `zmbc-core::decode` exposes `::new(...) + try_next()` yielding frames
  one at a time without buffering the entire GOP. Peak decode memory
  drops from `K × framebuffer` (~256 MB at 640×480) to a per-call peak
  that varies by pixel format: `5×` source-framebuffer for pal8
  (worst case), `3×` for packed RGB555/565, `~2.3×`/`~3×` for RGB888
  planar (delta/keyframe transient), `2×`/`~2.75×` for XRGB8888 planar
  (delta/keyframe transient). At 640×480 this is ~1.5–3.4 MB across
  formats. `decode_gop_atomic` refactored to route through
  `GopStreamDecoder` internally; the legacy `decode_frame` /
  `decode_range` wasm exports get the streaming path transitively.
  All 9 direct call sites updated (`zmbc-server` ×3, `zmbc-player` ×3,
  `zmbc-inspect` ×2, `zmbc-core/benches` ×1). Player seek/retreat
  hardened with an explicit out-of-range error in
  `zmbc-player/src/app.rs` (`PlayerApp::retreat` + `PlayerApp::seek_to`)
  when a GOP slot lookup misses (previously silently no-op'd).
  Byte-equality parity with `decode_gop_atomic` regression-fenced by a
  **6-fixture parity matrix** in `zmbc-core/src/decode.rs::tests`:
  - `gop_stream_decoder_byte_parity_against_decode_gop_atomic`
    (RGB565 packed baseline)
  - `gop_stream_decoder_byte_parity_pal8_palette_update_in_mid_delta`
    (pal8 HAS_PALETTE branch)
  - `gop_stream_decoder_byte_parity_xrgb8888_planar_sub_filter`
    (XRGB8888 planar + Sub-filter reversal)
  - `gop_stream_decoder_byte_parity_rgb555_packed_format`
    (RGB555 packed 15-bpp)
  - `gop_stream_decoder_byte_parity_skip_frame_mid_gop`
    (§6.15 `INNER_FLAG_SKIP_FRAME` no-op short-circuit)
  - `gop_stream_decoder_byte_parity_rgb888_planar_no_sub_filter`
    (RGB888 planar on a clean body buffer — no sub-filter reversal)
  Plus the peak-per-format formula regression fence
  `gop_stream_decoder_peak_per_format_is_documented` that pins
  `(bppb + 4) / bppb` for the delta steady state and the per-format
  keyframe transient multipliers documented in the
  `## Peak-memory accounting` section on
  `zmbc-core::decode::GopStreamDecoder`.  The combined matrix landed
  across commits `5fe5987` + `7181c6b` + `6308d5b` + `33cfa98` (6
  byte-parity fixtures) + `518774d` (peak-per-format formula).
  **Audit-followup closure (2026-07-18, branch `feature/streaming-gop-decoder`):**
  Extended the regression matrix by a 6-commit follow-up chain
  (`5a333a1` + `b95f983` + `9952489` + `f962145` + `2f11ced` +
  `e339b53`). Adds `gop_stream_decoder_byte_parity_motion_vector_and_raw_block_fallbacks`
  + `gop_stream_decoder_byte_parity_multi_gop_sequential_decoder_state`
  + 3 error-path pins (`_gop_inner_byte_range_invalid` +
  `_trailing_bytes_corruption` + `_reserved_opcode_0x04`) +
  `gop_stream_decoder_byte_parity_xrgb8888_planar_no_sub_filter`
  + 2 e2e tests gated by `ffmpeg_available()` /
  `ffprobe_available()` (`e2e_streaming_decoder_byte_parity_for_matrix`
  — 22-fixture byte-equality sweep against `decode_gop_atomic`,
  runtime 58.44 s; `e2e_concat_streaming_decoder_byte_parity_across_gop_boundary`
  — byte-equality across the input-N→input-N+1 GOP transition
  zone in the concat flow, runtime 0.80 s). **Final state: 16
  `gop_stream_decoder_*` unit tests + 2 e2e streaming-decoder
  byte-parity tests = 18 GopStreamDecoder regression fences
  landed in .** Branch pushed to
  `origin/feature/streaming-gop-decoder` (`e339b53`).
- **ARCHITECTURE.md §4.1 docs sweep** (`09ff5b1`) — wrapped the
  pre-`W×H×4×K` GOP-cache bulk-decode formula under a new
  "Bulk-decode (legacy) path formula" label (preserved as worst-case
  pre-flight budget) and split the `K=250 halves peak memory`
  insight into two blockquotes (legacy + modern streaming). Added a
  new "Streaming decoder (modern path — default since )"
  subsection with the post-per-format peak-memory table (pal8
  5×/5×, RGB555/565 3×/3×, RGB888 ~2.3×/~3×, XRGB8888 2×/~2.75× for
  delta / keyframe transient). Three broken `` / `§6.35`
  Markdown anchor links (both sections are now `[current]:` list
  items in the Recently Landed audit trail, not `###` headings)
  replaced with plain-text `ROADMAP.md §X (Recently Landed entry)`
  references.
- **knowledge.md mirror** (`41c402f`) — the agent-context file's
  "Recently-landed / open-work summary" section now carries the full
  entry (peak-memory table + 9-call-site breakdown + 7 regression
  tests + bug-catch note + docs-sweep reference) so agent context
  stays consistent with ROADMAP/CHANGELOG.
- **Opus audio codec** (`5aa74d5`) — `--audio-codec opus --opus-bitrate N`
  on `pack` (default remains FLAC); `AudioCodec::Opus` in the header;
  decode support in the desktop and web players.
- **Per-GOP dimensions** (`9a772b2`) — GOPBlock lead-in grew 27 → 32 bytes:
  `gop_width` / `gop_height` (`u16 LE`) + `gop_par` (`u8`, `0xFF` = inherit
  from header). A single `.zmbc` can now carry mid-stream resolution /
  PAR switches (§6.34); groundwork for encode-time concatenation of
  multi-file captures (§6.32).
- **Compression-level flags** (`a9b3731`) — `--zlib-level` / `--zstd-level`
  plumbed through every encode path (previously ignored); fixed dead
  encoder in `encode_one_gop`.
- **Batch-encode script upgrades** — `scripts/zmbc-encode.sh` runs jobs in
  parallel (`$(nproc)`), `--kfN` GOP-size variants (64/128/256), `--opus`
  variants, per-GOP audio size breakdown in reports.
- **`VERSIONING.md`** — formal versioning policy document defining SemVer 2.0
  usage, crate vs. wire-format version independence, workspace lockstep
  releasing, and pre-1.0 milestone track.
- **`CHANGELOG.md`** — this file.
- **`SECURITY.md`** — vulnerability disclosure policy.
- **`CONTRIBUTING.md` / `CODE_OF_CONDUCT.md`** — contributor guidelines.
- **`LICENSE-MIT` / `LICENSE-APACHE`** — dual-licensing (MIT / Apache 2.0).
- **`docs/ARCHITECTURE.md`** — Mermaid-diagram-based architecture document
  (crate graph, container layout, encode/decode/inspect pipelines, build flow).
- **§6.20** — Project license files.
- **§6.21** — `CONTRIBUTING.md` + `CODE_OF_CONDUCT.md`.
- **§6.22** — `CHANGELOG.md` + `VERSIONING.md`.
- **§6.23** — `.gitattributes` + `SECURITY.md`.
- **§6.24** — `cargo-audit` + `cargo-deny` steps in CI workflow.
- **§6.28** — README polish (license, contributing, security sections, MSRV +
  OpenSSF badges, early-dev warning banner).
- **§6.29** — `rust-version = "1.97.0"` added to all 5 workspace crates.

### Changed

- **Audio GOP assembly** (`9a772b2`) — `to_vec()` clones replaced with
  `Vec::split_off()` reverse-extraction in `new_flac` / `new_opus`; peak
  encode memory for audio drops from ~2× to ~1× GOP PCM.
- **docs:** All ASCII art diagrams in `ARCHITECTURE.md` (7) and `FORMAT.md` (8)
  converted to Mermaid (`packet-beta`, `graph`, `flowchart`, `block`).
- **format:** Changed on-disk magic bytes from `ZMBZ` → `ZMBC` to align
  container name (`ZMBC`) with the actual file extension (`.zmbc`).
- **§6.27** — Panic paths hardened: 8 sites migrated from `unreachable!()` /
  `.unwrap()` / `.expect("...")` to proper `Result` propagation.
- **rust-toolchain.toml** — simplified to `channel = "1.97.0"` with MSRV
  grace note.

### Security

- **dd61fa3** — Cap GOP-block allocation against remaining stream length to
  prevent oversized allocation from malicious/corrupt inputs.
- **CI** — Added `cargo-audit` (known-vulnerability scan) and `cargo-deny`
  (license + advisory check) to CI pipeline.

---

## [0.1.0] — 2026-07-14

### Added

- **GOP-atomic container format (O.9b).** Stream of `GOPBlock`s, each
  containing a 27-byte lead-in (flags, CRC-32C, video sizes, frame count,
  audio sizes) followed by compressed video + audio payloads. Eliminated
  per-frame `DeltaFrameBlock` units — one FLAC stream per GOP.
- **Self-describing 40-byte header** — magic (`ZMBC`), version, width/height,
  pixel format (pal8/RGB555/RGB565/RGB888/XRGB8888), compression type
  (Zlib/Zstd), audio codec (None/FLAC), exact rational framerate
  (`num/den`), frame count, display aspect ratio (PAR) byte, and reserved
  bytes.
- **`zmbc-core` crate.** Core library with `ZmbcHeader`, `ZmbcReader`,
  `SeekableZmbcReader`, `GopBlock`, `ContainerBlock`, `ZmbzDecoder`,
  `ZmbzEncoder`, `Footer` / `Trailer` — compiles to `wasm32-unknown-unknown`.
  - Planar+zstd codec (`Zmbz` prefix) with per-GOP CRC-32C integrity.
  - Footer index with per-GOP 4-byte entries (~300× smaller than per-frame).
  - 16-byte trailer with `index_start` + stream CRC-32C + magic.
  - GOP cache for zero-copy decode during within-GOP seeks.
- **`zmbc-encoder` crate.** `pack` (source → `.zmbc`, zlib pass-through or
  zstd deep re-encode), `info` (header dump), `verify` (CRC + decode walk).
  - Streaming encoder: processes one GOP at a time via `ffmpeg` pipe (no
    OOM on long captures).
  - Auto-detects display aspect ratio for common DOS resolutions
    (320×200, 640×400 → 4:3 PAR).
  - Encode report V2 with inline SVG bar chart and up to 10 evenly-spaced
    capture points.
  - `detect_zoom` two-pass lookup (exact native match first, then
    descending integer zoom).
- **`zmbc-player` crate.** `egui`/`eframe` desktop viewer.
  - Keyboard shortcuts: M (mute), O (OSD), B (benchmark), T (time), P
    (play/pause), ±10 page-step, `Ctrl+↑/↓` (±10% volume).
  - OSD readout: `vol=NN%` with `(M)` / `(zero)` suffix.
  - 3-state audio toolbar icon (🔇 / 🔈 dim-grey / 🔊).
  - Volume slider with `Arc<AtomicU32>` shared state for instant changes.
  - Headless screenshot backdoor (`ZMBC_PLAYER_SCREENSHOT=1`).
  - Seeking preserves playback state; audio plays through slider drags.
  - Per-frame PCM slicing via floor math from rational framerate.
- **`zmbc-server` crate.** `wasm-bindgen` bindings exposing stateful
  `ZmbcWasmDecoder` for range-requested GOP decoding.
- **`zmbc-inspect` crate.** Multiformat analyzer: `zmbc` (modern),
  `avi` (legacy DOSBox ZMBV-in-AVI), `compare` (side-by-side HTML report).
  - Legacy stateful zlib decoder in `src/zmbv.rs`.
  - Default 16 evenly-spaced snapshots (`--select spaced`).
- **`zmbc-web-player-simple`.** Minimal Vite + TypeScript shell consuming
  `.wasm`; WebGL nearest-neighbor rendering.
- **`zmbc-web-player`.** Richer browse-and-watch shell with `manifest.json`
  landing page and deep-linkable `#/watch?url=...` playback URLs.
- **`zmbc-web-player-shared`.** Shared decoder/renderer/shaders between
  the two web shells.
- **Conformance vectors.** 6 committed `.zmbc` + `.rgba` golden files
  (5 pixel formats + 1 multi-GOP seek vector) in `zmbc-core/tests/vectors/`.
- **Fuzz targets.** 3 `cargo-fuzz` targets for `ZmbcHeader::read`,
  `read_gop_block`, and `SeekableZmbcReader`.
- **Test infrastructure:**
  - ~303 tests across the workspace.
  - 19-fixture e2e lossless round-trip matrix (5 pixel formats, 2 modes,
    VFR, audio PCM bit-exact verification).
  - Large-fixture pre-push guard (50 MiB threshold).
  - CI with fail-fast ordering: clippy → fmt → build → test.
  - Conformance vector regenerator for independent decoders.
  - Pre-commit hooks (`prek`) for doc-drift + fixture-size checks.

### Changed

- **Header grew from 32 → 40 bytes** (T.8) to add `display_aspect_ratio`
  byte + 7 reserved bytes.
- **Footer index switched from per-frame 9-byte to per-GOP 4-byte entries**
  (O.9a) — ~300× smaller for typical captures.
- **Audio layout consolidated** from per-frame mini-FLAC streams to one
  continuous FLAC stream per GOP — ~42 bytes overhead per GOP instead of
  ~42 × `frame_count`.
- **`peek_frame_type`** fixed: reads exactly 1 byte from decompressor
  (replaced 64 KiB cap bug).
- **Streaming encoder** became the only `--from-video` path (removed
  non-streaming fallback).
- **OSD volume** — 3-state icon and keyboard shortcuts (`Ctrl+↑/↓`).
- **Naming audit** — codec types use `Zmbz*` prefix, container types carry
  `Zmbc*` aliases, on-disk magic is `b"ZMBC"`.

### Security

- **MAX_DIMENSION = 8192** enforced in header read; cap math uses `u64`
  arithmetic.
- **Audio cap** derived from audio params instead of `w·h·bppb`.
- **GOPBlock `frame_count`** validated (> 0, bounded by keyframe interval).
- **Audio codec = None** consistency enforced: all audio fields zero when
  no audio present.
- **Decompression bomb guards** — `gop_video_uncompressed` and
  `gop_audio_uncompressed` verified against decoder output.
- **Footer index** offsets validated (in-bounds, monotonically increasing).

### Fixed

- **xtal_004 e2e fix** — `detect_zoom` false-rescaling 640×400 → 320×200
  resolved via two-pass native-first lookup.
- **FABLE defects (6 closed)** — device-rate fallback, PTS frame clock,
  stateful resampler, speed/seek audio, PCM channels, FLAC bps parse.
- **§3.3 audio/video coverage** — per-pixel VFR fixtures, RGB888 (24-bit)
  codec coverage, `rgba_to_bgr24` inverse-map helper.
- **§6.12 doc-drift** — `AudioEngine` ring-buffer doc-comment "~2 s" → "~10 s".
- **§6.18 detect_zoom** — 7 named unit test cases pinning exact-match-first
  ordering.

---

<!--
   Templates for future entries:

## [0.2.0] — 2026-XX-XX

### Added
### Changed
### Deprecated
### Removed
### Fixed
### Security
-->

[Unreleased]: https://github.com/kassoulet/zmbv/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/kassoulet/zmbv/releases/tag/v0.1.0
