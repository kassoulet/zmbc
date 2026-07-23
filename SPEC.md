
# Specification: Project zmbv.tv

## 1. Project Objective
Build a high-fidelity playback engine for classic 90s demoscene captures. The platform guarantees 1:1 pixel purity, zero lossy artifacts, and native hardware timing reconstruction (e.g., 50.12Hz). It explicitly targets arbitrary legacy low-resolution video outputs—spanning irregular MS-DOS modes, Amiga custom copper/playfield dimensions, and arcade layouts—under a strict mandate: **100% pixel-perfect, non-interleaved framebuffers.** Timing is reconstructed from the source's **exact rational framerate** (numerator/denominator, e.g. `30000/1001` for 29.97 Hz or `5012/100` for 50.12 Hz) — never a rounded decimal — so playback drift is provably zero even for NTSC-derived rates.

The final platform will be a zero-dependency WebAssembly/WebGL deployment pipeline that supports arbitrary legacy video outputs via a custom flat-binary stream format (`.zmbc`). A web-based player will be available via Cloudflare Pages.

The pipeline additionally targets **one-file archival of multi-file captures**: N source segments (e.g., a multi-part DOSBox `.avi` recording) are concatenated at encode time into a single `.zmbc`, with per-GOP dimensions (§6.34) representing resolution changes between segments. By default all segments must share the same exact rational framerate, pixel format, and audio configuration — validated at encode time via `validate_concat_inputs`, failing fast on any mismatch. Two opt-in flags relax this: `--loose-concat` re-encodes mismatched inputs to the first input's spec (lossy: frame drops/dups, audio resampling, scale artefacts), and `--multi-res` keeps each input's native resolution in its own GOP (the header stores the max dimensions, each GOP carries its own `gop_width`/`gop_height`).

The project follows a localized, phased approach: launching with a native desktop prototyping environment before cross-compiling the stable core decoder logic into a zero-dependency WebAssembly/WebGL deployment pipeline.

## 2. Core Architecture Concept
To eliminate container layer overhead, browser engine scaling degradation, and the compilation bloat of external EBML/Matroska parsers in WebAssembly, `zmbv.tv` discards standard media wrappers. It utilizes a custom flat-binary stream format (`.zmbc`). 

To eliminate audio-video sync drift entirely without cross-clock interpolation, files are completely self-contained via a lockstep GOP architecture. Each GOP block encapsulates its accompanying time-window of audio data inline as one continuous FLAC or Opus stream per GOP; per-frame PCM boundaries are derived mathematically from the header's exact rational framerate.

* **Phase 1 Stack (Desktop Prototyping Bedrock):** Local Rust CLI encoder (`zmbc-encoder`, which shells out to `ffmpeg` for source ingest) + `zmbc-player` native desktop player using `egui`/`eframe` for hardware-accelerated viewport development, palette register simulation, and layout validation.
* **Phase 2 Stack (Web Scale-Out Deployment):** Cloudflare Pages + Cloudflare R2 + Client-Side Wasm Decoder Engine + WebGL nearest-neighbor fragment viewport.

---

## 3. The Custom Format: ZMBC (Flat Binary)

**As of v1 (2026-07-16), the `.zmbc` format is per-GOP-atomic
with exactly one `GOPBlock` per GOP.**

The 40-byte self-describing header groups all four audio fields
contiguously at `0x0C`–`0x0F` (AudioCodec, AudioChannels,
AudioBitsPerSample, AudioSampleRate). Each GOP carries a
**32-byte lead-in** with unconditional `gop_width`/`gop_height`/`gop_par`
(§6.34) and an optional **15-byte `GopTimeAudio` block** (§6.35)
for per-GOP framerate and audio parameters, for a total of 47 bytes
when active.

Audio codecs supported: FLAC (lossless, default) and Opus (lossy,
configurable bitrate via `--audio-codec opus`). The GOP's audio
is one continuous FLAC or Opus stream per GOP — per-frame PCM
boundaries are computed from the exact rational framerate.

**One CRC-32C per GOP** covers the unified byte domain
`gop_video_payload ‖ gop_audio_payload` (`gop_crc32c`) and
**one zlib/zstd stream per GOP** amortises the compressor dictionary
across the GOP's K frames(default: 256 frames / 1 keyframe + 255 deltas).

The O.9 `KeyframeFrameBlock + N − 1 DeltaFrameBlock` intermediate shape is
**superseded**: the layout consolidates to one `GOPBlock` per GOP — the per-Δ audio slice in
each `DeltaFrameBlock` is **eliminated entirely**, replaced by **one
continuous FLAC stream per GOP** (one `fLaC` magic + one STREAMINFO
per GOP instead of one per frame). The `KeyframeFrameBlock` +
`N − 1 DeltaFrameBlock` inter-frame pair is **superseded** in favor of
a single `GOPBlock` per GOP, with `frame_count` carried in the
GOPBlock's lead-in so the reader learns each GOP's frame count from
the block itself (no need to count inter-block units). Per-frame
audio boundaries are computed at decode time from the header's exact
rational framerate (`num/den`) and the `AudioSampleRate` via the
deterministic floor math `floor((n+1) · R) − floor(n · R)` (locked at
; **no on-disk audio-offset table is needed**. CRC-32C is
computed over `(gop_video_payload ‖ gop_audio_payload)` — one uniform
CRC per GOP. FLAC-per-frame header overhead (~2.0–2.5 KiB/s at 50–60
fps) drops to ~42 bytes per GOPat the default interval of 256 frames (`K = 256`). See in `` for
the breaking-change rationale and the decoder-simplicity gain.

The `.zmbc` format is **self-describing** (pixel format, audio parameters, and exact
rational framerate all live in the header — nothing is guessed or passed out-of-band),
**seekable** (an optional footer index maps every GOP to its keyframe-block size so
a single HTTP range request fetches exactly one GOP), and **integrity-checked** (a
mandatory per-GOP CRC-32C over the byte domain `gop_video_payload ‖ gop_audio_payload`,
plus a whole-stream CRC-32C in the footer trailer). It features a compression type identifier
at the container level so the pipeline can initially bypass the modern transcode
overhead, deferring `zstd` deep packing tuning until the core frame processing
mechanics are stable.

The format is **unreleased WIP**: it is redefined in place and the `Version` field
stays `1`. There are no back-compatibility shims for older `.zmbc` files —
per-GOP atomicity is a breaking change for any older-tool-produced files, but no
production data is at risk because the format is unreleased WIP per the rationale
above and `` §O.9.

> **Full format specification** — header layout (40 bytes,
> audio fields grouped at `0x0C`–`0x0F`), **GOP block layout**
> (32-byte lead-in with unconditional per-GOP dimensions,
> optional 47-byte with §6.35 `GopTimeAudio` block),
> per-GOP footer index, parser-safety rules, the inner video
> bitstream dialect, and the keyframe pre-filter (planar +
> conditional Sub) — is documented in
> **[`docs/FORMAT.md`](docs/FORMAT.md)**.

The inner video bitstream's per-chunk flag byte (offset 0 of every
decompressed inner payload) now includes bit 3 = `INNER_FLAG_SKIP_FRAME`
(see `docs/FORMAT.md` §E8). The bit is a **per-delta in-band
short-circuit**: a delta chunk whose flag byte has bit 3 set carries no
opaque opcode stream, and the decoder keeps `prev_frame` unchanged.
Forward-readable: an old decoder that ignores bit 3 silently treats a
skip-frame delta as an empty delta.

---
## 4. Technical Component Specifications

### 4.1 The Transcoder CLI (`zmbc-encoder`)

A static, standalone Rust utility responsible for source conversion.

* **Extraction:** Spawns **`ffmpeg`** as the canonical demuxer/decoder to ingest the source video.
* **Mode 0 (Zlib baseline):** Re-encodes every decoded raw frame through `zmbc-core`'s inner codec. Audio encoded in-process via `flacenc` (FLAC) or ffmpeg (Opus).
* **Mode 1 (Zstd deep-pack):** Compresses via high-ratio `zstd-19` dictionaries.
* **Header population:** reads width / height / pixel format and the **exact rational framerate** plus audio parameters from `ffprobe`, writes the self-describing 40-byte header.
* **Per-GOP features:** `gop_width`/`gop_height`/`gop_par` written unconditionally (§6.34); optional §6.35 `GopTimeAudio` block via `--per-gop-time-audio`. With `--multi-res`, each GOP's `gop_width`/`gop_height` reflects its source input's native resolution (header stores the max); with `--loose-concat`, every GOP is forced to the first input's dimensions.
* **Multi-input concat:** `--from-video` is repeatable. Strict mode (default) hard-rejects any mismatch in (width, height, pixel_format, framerate, audio params). `--loose-concat` re-encodes to the first input's spec (lossy). `--multi-res` keeps native resolutions per GOP (header = max). Both flags can combine.
* **`verify` subcommand:** codec-aware `audio_ok` branches on `header.audio_codec`. The video decoder is split: `frame_decoder` reused across legacy Frame blocks (delta stateful); each GOP block gets a fresh `ZmbzDecoder` sized to its own `gop_width`/`gop_height` (fixes false-FAIL on multi-res files).
* **Audio codecs:** FLAC (default, lossless) and Opus (via `--audio-codec opus --opus-bitrate N`).
* **Index & integrity:** per-GOP CRC-32C + footer index + whole-stream CRC-32C trailer.

### 4.2 The Desktop Prototyping Player (`zmbc-player`)

A lightweight native desktop engine built to solidify the codec core without browser environment variance.

* **Interface & Tooling:** Powered by `egui` + `eframe`. Pixel format and audio parameters are read **from the header** — no out-of-band arguments.
* **Texture Pipeline:** Nearest-neighbor blit via `egui::ColorImage` → `egui::TextureHandle`.
* **Lockstep Clocking:** Exact rational framerate timing. Audio decode: `claxon` for FLAC, `opus` crate for Opus.
* **Seeking:** Footer index → nearest prior keyframe → decode forward.
* **Volume UX:** `Ctrl+↑/↓` ±10%, OSD readout, 3-state mute icon.
* **Per-GOP audio:** When §6.35 `GopTimeAudio` is active, uses per-GOP framerate/sample-rate for sample-boundary math.

### 4.3 The Production Web Player (`zmbc-web-player`)

* **Core Decoder Loop:** The proven processing and block-matching engine from `zmbc-player`, cross-compiled directly to standalone WebAssembly (`wasm32-unknown-unknown`).
* **Streaming & Seeking:** Range-requests the header, then the 16-byte trailer, then the footer index — and only then the frame blocks it needs. Scrubbing seeks via the index (nearest prior keyframe → decode forward). Untrusted `.zmbc` from R2 is parsed under the §3.2 safety bounds.
* **Display Engine:** Connects to a canvas via custom WebGL fragment shader targets, enabling 1:1 pixel array blitting with structural switches for integer scaling rules and native CRT/scanline overlay behaviors.

### 4.4 Safety & External Dependencies

**Unsafe code:** Zero `unsafe` blocks in the entire workspace (verified
by workspace audit — every crate compiles without any `unsafe` usage).

**External non-Rust dependencies (runtime):**

| Dependency | Where used | Purpose |
|---|---|---|
| `ffmpeg` ≥ 4.x (with `zmbv` codec) | `zmbc-encoder` (shells out), `scripts/zmbv-import.sh` | Source video demux/decode, Opus audio encoding, legacy ZMBV repack |
| `ffprobe` | `zmbc-encoder` (shells out) | Source video metadata probe (resolution, framerate, audio params) |
| `python3` | `scripts/zmbc-encode.sh`, `scripts/zmbv-import.sh` | JSON parsing of `cargo metadata` output for binary discovery |

**External non-Rust dependencies (build only):**

| Dependency | Where used | Purpose |
|---|---|---|
| `wasm-pack` ≥ 0.12 | `zmbc-decoder-wasm` build | Compile Rust → `.wasm` for browser player |
| `node` ≥ 18, `npm` | `zmbc-web-player/`, `zmbc-web-player/` | TypeScript build, Vite dev server |

**Rust dependencies:** All audio/video processing is in-process via
pure-Rust crates (`flacenc` for FLAC encode, `claxon` for FLAC decode,
`opus` for Opus decode, `flate2`/`zstd` for compression). No C/C++
linking, no `libav*` FFI — ffmpeg is used as a subprocess only.

The pipeline is gated by a fail-fast toolchain that catches regressions
*before* they reach `main` and *before* CI wastes minutes compiling:

* **GitHub Actions CI (`.github/workflows/ci.yml`)** — runs on every push to
 `main` and every pull request. Step order is deliberately cheap-first so a
 lint or formatting regression blocks the run before the slow compilation
 steps even start:
 1. `cargo clippy --workspace --all-targets -- -D warnings` — every
 workspace target (lib + bin + tests + examples + benches) must be
 clippy-clean. A dead field, unused import, or new public codec
 primitive with `too_many_arguments` is caught here, not at code review.
 2. `cargo fmt --all -- --check` — every workspace member must be
 rustfmt-clean. A formatting regression is caught here, not in a
 noisy diff at review time.
 3. `cargo build --workspace --all-targets` — compiles every target so a
 broken `#[cfg(test)]` helper surfaces as a compile error, not a
 mysterious test-suite skip downstream.
 4. `cargo test --workspace` — runs every test target the build step
 just compiled.
* **Prek precommit hooks (`.pre-commit-config.yaml`)** — mirrors the
 cheap CI gates locally so the same regressions are caught before `git
 push`. Prek (a Rust-native, drop-in replacement for the Python
 `pre-commit` framework) runs two local hooks on every commit:
 * `cargo fmt --all -- --check`
 * `cargo clippy --workspace --all-targets -- -D warnings`

 Hooks for `cargo test` and `cargo build` are deliberately **excluded**
 from the precommit set because they are too slow for a commit-time
 gate; those continue to run in CI only. Setup is one-time per clone:
 `cargo install --locked prek && prek install`.

The rule is symmetric: a lint or format regression that would fail in
CI must also fail locally before the commit lands, so the developer
loop and the CI loop agree on what “clean” means.

### 4.5 Conformance Test Authority

Conformance to this specification is verified by **two orthogonal
test classes**. Class A is the externally-facing contract that
external decoder authors use to validate conformance. Class B is
the internal regression fence that guarantees the reference
implementation’s two decoder APIs stay in sync.

#### Class A — Wire-format conformance vectors (externally-facing contract)

External decoder authors **MUST** use Class A to validate
conformance.

**How to use (for external decoder authors):**

1. Load each `.zmbc` vector from `zmbc-core/tests/vectors/` into
   your decoder (see the vectors’ `README.md` for the current
   filename list and `zmbc-core/tests/conformance_vectors.rs` for
   the public builder + decoder helper API).
2. Decode the golden frame for each vector:
   - **Pixel-format vectors** (`pal8_16x16_3f.zmbc`,
     `rgb555_16x16_3f.zmbc`, `rgb565_16x16_3f.zmbc`,
     `rgb888_16x16_3f.zmbc`, `xrgb8888_16x16_3f.zmbc`): decode
     **frame 0** (the keyframe). Each vector has a matching
     `<stem>_f0.rgba` golden file.
   - **Seek vector** (`seek_16x16_5g4f.zmbc`): decode **each of the
     20 seek-target frames** (`_f0.rgba` through `_f19.rgba`). The
     seek-target offsets are documented in the vectors’ `README.md`.
3. Compare each decoded frame byte-for-byte against the matching
   `.rgba` golden file.

**Pass criterion:** An external decoder passes Class A conformance
if and only if every decoded frame matches its golden `.rgba` file
byte-for-byte. Any pixel difference is a conformance failure.

**Vector coverage:** All 5 supported pixel formats (pal8 / RGB555 /
RGB565 / RGB888 / XRGB8888) plus one multi-GOP seek vector (5 GOPs ×
4 frames per GOP = 20 seek targets).

The vectors are generated by
`conformance_vectors::write_all_vectors()` from the fixture-building
helpers in `zmbc-core/tests/conformance_vectors.rs` (see that file’s
public API for the current set of builders and decoders).

#### Class B — Decoder-API equivalence matrix (internal regression fence)

For the reference Rust implementation, the two decoder paths exposed
by `zmbc-core::decode` **MUST** produce byte-identical per-frame
`DecodedFrame.pixels` output for the same input GOP:

- `ZmbzDecoder::decode_gop_atomic(...)` — the legacy bulk-decoding
  path that yields every frame in the GOP at once.
- `GopStreamDecoder::new(...) + try_next()` — the streaming path
  introduced in (2026-07-18) that yields one frame per call
  with per-call peak memory decoupled from GOP size (see
  [`docs/ROADMAP.md`](docs/ROADMAP.md) Recently Landed +
  [`CHANGELOG.md`](CHANGELOG.md)).

External decoder authors are not required to implement both APIs.
The parity matrix exists as an internal regression fence to
guarantee that any future refactor of either path cannot silently
diverge the two. Class A (above) is the externally-facing contract.

This internal-equivalence contract is regression-fenced by a
**9 byte-parity fixtures + 3 error-path pins + 1 peak-per-format
formula + 3 pre-existing gop_stream_decoder_* tests = 16 unit tests +
2 e2e tests** (18 GopStreamDecoder regression fences total after the
2026-07-18 audit-followup closure):

**Byte-parity fixtures** — round-trip one synthetic fixture through both
paths and assert every yielded `pixels` buffer matches byte-for-byte:

- `gop_stream_decoder_byte_parity_against_decode_gop_atomic` —
  RGB565 packed baseline (K=3: keyframe + two single-pixel deltas).
- `gop_stream_decoder_byte_parity_pal8_palette_update_in_mid_delta`
  — pal8 HAS_PALETTE branch in mid-delta (caught a real pre-check
  bug in `GopStreamDecoder::try_next` during landing).
- `gop_stream_decoder_byte_parity_xrgb8888_planar_sub_filter` —
  XRGB8888 planar + PNG-Sub filter on every plane.
- `gop_stream_decoder_byte_parity_rgb555_packed_format` — RGB555
  packed 15-bpp.
- `gop_stream_decoder_byte_parity_skip_frame_mid_gop` — §6.15
  `INNER_FLAG_SKIP_FRAME` (0x08) no-op short-circuit mid-GOP.
- `gop_stream_decoder_byte_parity_rgb888_planar_no_sub_filter` —
  RGB888 planar on a clean body buffer (`deplanarize_pixels` walks
  raw planes without sub-filter reversal).
- `gop_stream_decoder_byte_parity_motion_vector_and_raw_block_fallbacks`
  — motion-vector delta + RAW block fallback (caught a real pre-
  bug; landed in the same range as the 6-test bundle).
- `gop_stream_decoder_byte_parity_multi_gop_sequential_decoder_state`
  — 3 GOPs sequential through ONE persistent `ZmbzDecoder` per
  path with state carrying across boundaries — fences the actual
  production call pattern used by `zmbc-player/src/cache.rs` and
  `zmbc-decoder-wasm/src/decoder.rs`.
- `gop_stream_decoder_byte_parity_xrgb8888_planar_no_sub_filter` —
  XRGB8888 planar on a clean body buffer (independent of the
  `_sub_filter` test; exercises `deplanarize_pixels` without
  filter reversal).

**Error-path pins** — assert on the SPECIFIC `ZmbzError` variant
emitted for malformed input:

- `gop_stream_decoder_errors_with_gop_inner_byte_range_invalid` —
  pinned to `ZmbzError::GopInnerByteRangeInvalid` (not a generic
  catch-all).
- `gop_stream_decoder_errors_with_trailing_bytes_corruption` —
  decompressed bytes > `gop_video_uncompressed` → `ZmbzError::TruncatedFrame`.
- `gop_stream_decoder_errors_with_reserved_opcode_0x04` — reserved
  block opcode in delta chunk → `ZmbzError::UnknownDeltaOpcode(0x04)`
  (the `0x04` byte must live in the per-block opcode stream, not
  the keyframe flags byte where `SUB_FILTER_FLAG = 0x04` lives).

**Peak-per-format formula fence:**

- `gop_stream_decoder_peak_per_format_is_documented` — pins
  `(bppb + 4) / bppb` for the delta steady state and the per-format
  keyframe transient multipliers documented in the
  `## Peak-memory accounting` section on
  `zmbc-core::decode::GopStreamDecoder`.

**E2E streaming-decoder byte-parity tests** — gated by
`ffmpeg_available()` / `ffprobe_available()`:

- `e2e_streaming_decoder_byte_parity_for_matrix` — walks the
  22-fixture `E2E_FIXTURES` matrix through `GopStreamDecoder::try_next`
  and asserts byte-equality against `decode_gop_atomic` for each
  fixture (runtime 58.44 s).
- `e2e_concat_streaming_decoder_byte_parity_across_gop_boundary` —
  exercises GopStreamDecoder across the `e2e_concat_multi_input` flow
  (multiple `--from-video` inputs concatenated into one `.zmbc`),
  verifying streaming decode produces the same per-frame output as
  the bulk path at the GOP boundary where input N's last frame meets
  input N+1's first keyframe (runtime 0.80 s).

*Per-commit history of the Class B matrix is tracked in
[`CHANGELOG.md`](CHANGELOG.md) (Unreleased → entry),
[`docs/ROADMAP.md`](docs/ROADMAP.md) (Recently Landed entry),
and [`knowledge.md`](knowledge.md) — the fixture names + the
peak-per-format test name are the stable identifiers.*

---

## 5. Implementation Roadmap

### Phase 1: Native Prototyping & Bootstrap ✅

1. Stand up the **ffmpeg-based ingestion** pipeline in `zmbc-encoder` (NEW — see `` §1.3.1): detect `ffmpeg`/`ffprobe` at runtime, accept arbitrary origin containers, re-encode through the ZMBV codec, slice FLAC audio per frame, and feed both streams into the existing `.zmbc` lockstep writer. This makes `zmbc-encoder` self-contained for Phase 1 and removes the manual flat-binary step.
2. Write the initial `zmbc-encoder` parser to generate `.zmbc` files using `Compression Type 0x00` (Zlib baseline re-encode) and frame-locked FLAC audio streams.
3. Build the desktop player in `egui`, handling native flat-binary block reading, video block decoding, and direct texture array allocation.
4. Verify perfect reproduction against reference files for non-standard screens (e.g., 320x200, 320x240, 384x272) ensuring zero screen tearing, interleaving anomalies, or timing drift.

### Phase 2: High-Density Packaging ✅

1. Integrate the `zstd` engine into `zmbc-encoder` to write optimized `0x01` payloads.
2. Update the `egui` decoder logic to process code forks based on the header's compression flag.
3. Profile and optimize the memory lifecycle.

### Phase 3: Web Infrastructure Deployment ✅

1. Port the validated decoder engine to a pure Rust-Wasm target.
2. Construct the Vite TypeScript shell architecture to manage asset indexing, stream fetching via range requests, and WebGL nearest-neighbor canvas drawing.
