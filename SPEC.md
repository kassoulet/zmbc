
# Specification: Project zmbv.tv

## 1. Project Objective
Build a high-fidelity playback engine for classic 90s demoscene captures. The platform guarantees 1:1 pixel purity, zero lossy artifacts, and native hardware timing reconstruction (e.g., 50.12Hz). It explicitly targets arbitrary legacy low-resolution video outputs—spanning irregular MS-DOS modes, Amiga custom copper/playfield dimensions, and arcade layouts—under a strict mandate: **100% pixel-perfect, non-interleaved framebuffers.** Timing is reconstructed from the source's **exact rational framerate** (numerator/denominator, e.g. `30000/1001` for 29.97 Hz or `5012/100` for 50.12 Hz) — never a rounded decimal — so playback drift is provably zero even for NTSC-derived rates.

The final platform will be a zero-dependency WebAssembly/WebGL deployment pipeline that supports arbitrary legacy video outputs via a custom flat-binary stream format (`.zmbc`). A web-based player will be available via Cloudflare Pages.

The pipeline additionally targets **one-file archival of multi-file captures**: N source segments (e.g., a multi-part DOSBox `.avi` recording) are concatenated at encode time into a single `.zmbc`, with per-GOP dimensions representing resolution changes between segments. Because framerate and audio parameters are header-global, all segments must share the same exact rational framerate and audio configuration — validated at encode time, failing fast on any mismatch.

The project follows a localized, phased approach: launching with a native desktop prototyping environment before cross-compiling the stable core decoder logic into a zero-dependency WebAssembly/WebGL deployment pipeline.

## 2. Core Architecture Concept
To eliminate container layer overhead, browser engine scaling degradation, and the compilation bloat of external EBML/Matroska parsers in WebAssembly, `zmbv.tv` discards standard media wrappers. It utilizes a custom flat-binary stream format (`.zmbc`). 

To eliminate audio-video sync drift entirely without cross-clock interpolation, files are completely self-contained via a lockstep GOP architecture. Each GOP block encapsulates its accompanying time-window of audio data inline as one continuous FLAC stream per GOP; per-frame PCM boundaries are derived mathematically from the header's exact rational framerate.

* **Phase 1 Stack (Desktop Prototyping Bedrock):** Local Rust CLI encoder (`zmbc-encoder`, which shells out to `ffmpeg` for source ingest) + `zmbc-player` native desktop player using `egui`/`eframe` for hardware-accelerated viewport development, palette register simulation, and layout validation.
* **Phase 2 Stack (Web Scale-Out Deployment):** Cloudflare Pages + Cloudflare R2 + Client-Side Wasm Decoder Engine + WebGL nearest-neighbor fragment viewport.

---

## 3. The Custom Format: ZMBC (Flat Binary)

**As of v1 O.9b (2026-07-10), the `.zmbc` format is per-GOP-atomic
with exactly one `GOPBlock` per GOP.** Frame blocks are a single
`GOPBlock` per GOP, with **one CRC-32C per GOP** covering the unified
byte domain `gop_video_payload ‖ gop_audio_payload` (`gop_crc32c`) and
**one zlib/zstd stream per GOP** amortising the compressor dictionary
across the GOP's K frames (default: 500 frames / 1 keyframe + 499
deltas; typically 12–25% tighter than per-frame compression on
screencast content). The per-frame lead-in / per-frame
CRC / per-frame compressor-reset shape described in older revisions is
**superseded**. See in `` for the
breaking-change rationale and the encoder-buffer trade-off.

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
fps) drops to ~42 bytes per GOP at the default interval of 500 frames
(`K = 500`). See in `` for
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

> **Full format specification** — header layout, **GOP block layout**
> (exactly one `GOPBlock` per GOP), per-GOP
> footer index with the ~`9·K/4` byte-footprint savings versus the prior
> per-frame index, parser-safety rules (incl. the `gop_video_uncompressed`
> cap refactor), the inner video bitstream dialect, and the keyframe
> pre-filter (planar + conditional Sub) — is documented in
> **[`docs/FORMAT.md`](docs/FORMAT.md)**, including a rationale
> section explaining why a custom container was needed over existing
> alternatives (Matroska, AVI, MP4).

The inner video bitstream's per-chunk flag byte (offset 0 of every
decompressed inner payload) now includes bit 3 = `INNER_FLAG_SKIP_FRAME`
per [§6.15](./docs/ROADMAP.md#615-inner-zmbv-chunk-header-skip-bit-on-redundant-deltas);
the byte-level layout (bits 0–3 used, bits 4–7 reserved) is documented
in [`docs/FORMAT.md` §Inner Video Bitstream → Keyframe flags byte](./docs/FORMAT.md#keyframe-flags-byte).
The bit is an **per-delta in-band short-circuit**: a delta chunk whose
flag byte has bit 3 set carries no opaque opcode stream after the flags
byte, and the decoder keeps `prev_frame` unchanged. This is a 1-byte
chunk inside an existing GOP body and does **NOT** reintroduce any of
the pre-O.9b machinery — no per-frame lead-in, no per-frame CRC, no
per-frame compressor-reset, no per-FLAC-magic-per-delta audio slice.
The per-GOP-atomic encoder dictionary amortisation that O.9b
established (`one zlib/zstd stream per GOP`, `one CRC-32C per GOP
over gop_video_payload ‖ gop_audio_payload`) is preserved exactly.
Forward-readable: an old decoder that ignores bit 3 silently treats a
skip-frame delta as an empty delta, which is a byte-identical
carry-through, so the evolution is non-breaking for already-decoded
content. The new bit's wire-format table, encoder-side byte-equality
check, decoder-side early return, and forward-compatibility contract
live in [&E8](./docs/FORMAT.md#e8--inner-frame-flags-bit-3-inner_flag_skip_frame-is-forward-readable)
inside FORMAT.md's Spec Notes.

---
## 4. Technical Component Specifications

### 4.1 The Transcoder CLI (`zmbc-encoder`)

A static, standalone Rust utility responsible for source conversion.

* **Extraction:** Spawns **`ffmpeg`** as the canonical demuxer/decoder to ingest the source video. `ffmpeg` reads the origin container (AVI, MP4, MKV, MOV, etc.), demuxes the streams, and emits raw video frames (decoded to PCM pixel data, optionally re-encoded back into the ZMBV codec) plus synchronised audio frames that the CLI then packages into the `.zmbc` layout. `ffmpeg` is treated as an external runtime dependency — `zmbc-encoder` shells out to it rather than re-implementing demux logic.
* **Mode 0 (Zlib baseline re-encode):** Re-encodes every decoded raw frame through `zmbc-core`'s inner codec — keyframes + deltas — and compresses each GOP's video payload with **zlib** (`Compression: 0x00`). Audio is encoded in-process via `flacenc` into per-frame FLAC slices, then spliced into one continuous FLAC stream per GOP. The inner bitstream is the same private per-frame ZMBC dialect produced by the Mode 1 path; the only difference is the compression algorithm at the container level.
* **Mode 1 (Deep Optimization):** Fully expands legacy payloads to calculate true baseline frame states, re-derives deltas against a keyframe interval, compresses them via high-ratio `zstd-19` dictionaries, and writes them as `.zmbc` production targets (`Compression: 0x01`).
* **Header population:** reads width / height / pixel format and the **exact rational framerate** (numerator/denominator) plus audio sample rate / channels / bits from `ffprobe`, and writes them into the self-describing header — no filename-based `bpp` heuristic.
* **Index & integrity:** tags each frame block with its keyframe bit and a per-frame CRC-32C, then appends the footer index + whole-stream CRC-32C once all offsets are known.

### 4.2 The Desktop Prototyping Player (`zmbc-player`)

A lightweight native desktop engine built to solidify the codec core without browser environment variance.

* **Interface & Tooling:** Powered by `egui` + `eframe`. Provides an immediate-mode testing dashboard visualizing frame step timing, bitstream status, palette maps, and playback controls. Pixel format and audio parameters are read **from the header** — there is no `bpp` command-line argument.
* **Texture Pipeline:** Bypasses engine-level texture smoothing. Decoded framebuffers are mapped directly into an `egui::ColorImage` context and committed straight to GPU memory using a strict hardware nearest-neighbor layout (`egui::TextureHandle`) to retain integer-scaled pixel edges.
* **Lockstep Clocking:** Uses high-resolution thread-sleep counters to maintain rigid frame intervals derived from the exact rational framerate (e.g. `denominator/numerator` = `100/5012` s ≈ 19.952 ms slices for 50.12 Hz outputs), feeding decoded audio blocks concurrently into native speaker buffers.
* **Seeking:** step-backward and scrub use the footer index to jump to the nearest prior keyframe and decode forward — never a re-decode from frame 0.

### 4.3 The Production Web Player (`zmbc-web-player`)

* **Core Decoder Loop:** The proven processing and block-matching engine from `zmbc-player`, cross-compiled directly to standalone WebAssembly (`wasm32-unknown-unknown`).
* **Streaming & Seeking:** Range-requests the header, then the 16-byte trailer, then the footer index — and only then the frame blocks it needs. Scrubbing seeks via the index (nearest prior keyframe → decode forward). Untrusted `.zmbc` from R2 is parsed under the §3.2 safety bounds.
* **Display Engine:** Connects to a canvas via custom WebGL fragment shader targets, enabling 1:1 pixel array blitting with structural switches for integer scaling rules and native CRT/scanline overlay behaviors.

### 4.4 Development Infrastructure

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
