
# Specification: Project zmbv.tv (Codename: PixelPerfect)

## 1. Project Objective
Build a sovereign, high-fidelity preservation archive and playback engine for classic demoscene captures. The platform guarantees 1:1 pixel purity, zero lossy artifacts, and native hardware timing reconstruction (e.g., 50.12Hz). It explicitly targets arbitrary legacy low-resolution video outputs—spanning irregular MS-DOS modes, Amiga custom copper/playfield dimensions, and arcade layouts—under a strict mandate: **100% pixel-perfect, non-interleaved framebuffers.** Timing is reconstructed from the source's **exact rational framerate** (numerator/denominator, e.g. `30000/1001` for 29.97 Hz or `5012/100` for 50.12 Hz) — never a rounded decimal — so playback drift is provably zero even for NTSC-derived rates.

The project follows a localized, phased approach: launching with a native desktop prototyping environment before cross-compiling the stable core decoder logic into a zero-dependency WebAssembly/WebGL deployment pipeline.

## 2. Core Architecture Concept
To eliminate container layer overhead, browser engine scaling degradation, and the compilation bloat of external EBML/Matroska parsers in WebAssembly, `zmbv.tv` discards standard media wrappers. It utilizes a custom flat-binary stream format (`.zmbz`). 

To eliminate audio-video sync drift entirely without cross-clock interpolation, files are completely self-contained via a lockstep frame architecture. Every atomic frame block encapsulates its accompanying time-slice of audio data inline.

* **Phase 1 Stack (Desktop Prototyping Bedrock):** Local Rust CLI encoder (`zmbv-pack`, which shells out to `ffmpeg` for source ingest) + `zmbv-desktop` native desktop player using `egui`/`eframe` for hardware-accelerated viewport development, palette register simulation, and layout validation.
* **Phase 2 Stack (Web Scale-Out Deployment):** Cloudflare Pages + Cloudflare R2 + Client-Side Wasm Decoder Engine + WebGL nearest-neighbor fragment viewport.

---

## 3. The Custom Format: ZMBZ (Flat Binary)
The `.zmbz` format is **self-describing** (pixel format, audio parameters, and exact
rational framerate all live in the header — nothing is guessed or passed out-of-band),
**seekable** (an optional footer index maps every frame to its byte offset and marks
keyframes), and **integrity-checked** (a mandatory per-frame CRC-32C plus a whole-stream
checksum). It features a compression type identifier so the pipeline can initially
bypass the modern transcode overhead, writing raw, extracted legacy ZMBV payload blocks
(zlib/DEFLATE) straight into the stream wrapper, deferring `zstd` deep packing tuning
until the core frame processing mechanics are stable.

The format is **unreleased WIP**: it is redefined in place and the `Version` field
stays `1`. There are no back-compatibility shims for older `.zmbz` files.

### 3.1 ZMBZ Stream Layout

A `.zmbz` file is: **`[Header]` → `[Frame Blocks …]` → `[Footer Index]` (optional)**.

#### Header — 32 bytes, fixed, at file start

| Offset | Size | Field | Notes |
|--------|------|-------|-------|
| `0x00` | 4 | Magic | ASCII `"ZMBZ"` |
| `0x04` | 2 | Version | u16 LE = **1** |
| `0x06` | 2 | Width | u16 LE (arbitrary low-res targets) |
| `0x08` | 2 | Height | u16 LE (arbitrary low-res targets) |
| `0x0A` | 1 | Pixel Format | `0x08` pal8 · `0x0F` RGB555 · `0x10` RGB565 · `0x20` XRGB8888 |
| `0x0B` | 1 | Compression Type | `0x00` Zlib (pass-through) · `0x01` Zstd (deep-packed) |
| `0x0C` | 1 | Audio Codec | `0x00` None · `0x01` FLAC (frame-locked slices) · `0x02..0xFF` reserved |
| `0x0D` | 1 | Audio Channels | `0` if no audio |
| `0x0E` | 4 | Audio Sample Rate | u32 LE, Hz; `0` if no audio |
| `0x12` | 4 | Framerate Numerator | u32 LE (e.g. `30000`) |
| `0x16` | 4 | Framerate Denominator | u32 LE (e.g. `1001`) — **exact rational, no drift** |
| `0x1A` | 4 | Frame Count | u32 LE; `0` = unknown / still streaming |
| `0x1E` | 1 | Flags | bit0 = footer index present |
| `0x1F` | 1 | Audio Bits/Sample | `0` if no audio |

The pixel format and audio parameters are now **carried in the stream** — decoders
never guess `bpp` from a CLI argument or a filename heuristic. The framerate is an
exact numerator/denominator pair, so NTSC-derived rates (`30000/1001`, `24000/1001`)
are preserved bit-for-bit rather than quantized to a decimal.

#### Frame Block — repeated sequentially until the footer (or EOF)

| Size | Field | Notes |
|------|-------|-------|
| 1 | Frame Flags | u8 — bit0 = keyframe |
| 4 | Video Block Size | u32 LE — length of compressed video payload |
| 4 | Audio Block Size | u32 LE — length of compressed audio payload |
| 4 | CRC-32C | u32 LE over (video ‖ audio payload) — always present |
| N | Video Payload | Zlib/Zstd packet containing ZMBV keyframe or delta commands |
| M | Audio Payload | FLAC audio stream slice for exactly this frame |

Exposing the keyframe bit at the container layer lets the reader and the footer index
classify a frame **without decompressing its payload** — the basis for fast seeking.

#### Footer Index — optional, at EOF, present iff header Flags bit0

Written after encoding, once every frame's byte offset is known:

```text
[Index Array: Frame Count entries × 9 bytes]
  u64 LE  File-absolute offset to the frame block
  u8      Keyframe flag (1 = keyframe)

[Trailer: 16 bytes, at the very end of the file]
  u64 LE  index_start  (absolute offset where the Index Array begins)
  u32 LE  Stream CRC-32C (over the header + all frame blocks)
  u32     Footer Magic  (ASCII "ZIDX")
```

**Discovery & seeking:** a reader seeks to `EOF-16`, reads the trailer, follows
`index_start` to the Index Array, then binary-searches it for the nearest **prior
keyframe** and decodes forward to the target frame. The web player fetches only the
last 16 bytes, then the index, then the individual frame blocks it needs — no full-file
download required.

### 3.2 Parser Safety

`.zmbz` files may arrive from untrusted sources (R2 range requests, user uploads), so
readers **must not trust size fields blindly**:

* Reject any Video/Audio Block Size that exceeds the remaining file bytes, and cap the
  video size to a sane multiple of `width × height × bytes_per_pixel`.
* Cap decompressed output: a keyframe payload is exactly `width × height ×
  bytes_per_pixel` (plus an optional 768-byte palette for pal8); a delta payload is
  bounded by the framebuffer size. Never `read_to_end` into an unbounded buffer
  (guards against decompression bombs).
* Validate footer index offsets are in-bounds and monotonically increasing before
  trusting them.
* A per-frame or whole-stream CRC mismatch is a hard read error (corruption / bitrot
  detected), not a warning. The checksum is **CRC-32C (Castagnoli polynomial)** — same
  4-byte footprint as IEEE CRC-32 but with stronger error detection and a single-
  instruction hardware path on x86-64 (SSE4.2) and ARMv8, so verifying every frame is
  effectively free in the native decode loop.

---

## 4. Technical Component Specifications

### 4.1 The Transcoder CLI (`zmbv-pack`)

A static, standalone Rust utility responsible for source conversion.

* **Extraction:** Spawns **`ffmpeg`** as the canonical demuxer/decoder to ingest the source video. `ffmpeg` reads the origin container (AVI, MP4, MKV, MOV, etc.), demuxes the streams, and emits raw video frames (decoded to PCM pixel data, optionally re-encoded back into the ZMBV codec) plus synchronised audio frames that the CLI then packages into the `.zmbz` layout. `ffmpeg` is treated as an external runtime dependency — `zmbv-pack` shells out to it rather than re-implementing demux logic.
* **Mode 0 (Bootstrap Pass-through):** Strips legacy AVI chunk flags, maintains the intact zlib data packets (preserving their **keyframe/delta structure** — deltas are kept, not force-expanded to all-intra), segments matching synchronous audio frames into FLAC slices, and writes them directly into the `.zmbz` structural payload layout (`Compression: 0x00`).
* **Mode 1 (Deep Optimization):** Fully expands legacy payloads to calculate true baseline frame states, re-derives deltas against a keyframe interval, compresses them via high-ratio `zstd-19` dictionaries, and writes them as `.zmbz` production targets (`Compression: 0x01`).
* **Header population:** reads width / height / pixel format and the **exact rational framerate** (numerator/denominator) plus audio sample rate / channels / bits from `ffprobe`, and writes them into the self-describing header — no filename-based `bpp` heuristic.
* **Index & integrity:** tags each frame block with its keyframe bit and a per-frame CRC-32C, then appends the footer index + whole-stream CRC-32C once all offsets are known.

### 4.2 The Desktop Prototyping Player (`zmbv-desktop`)

A lightweight native desktop engine built to solidify the codec core without browser environment variance.

* **Interface & Tooling:** Powered by `egui` + `eframe`. Provides an immediate-mode testing dashboard visualizing frame step timing, bitstream status, palette maps, and playback controls. Pixel format and audio parameters are read **from the header** — there is no `bpp` command-line argument.
* **Texture Pipeline:** Bypasses engine-level texture smoothing. Decoded framebuffers are mapped directly into an `egui::ColorImage` context and committed straight to GPU memory using a strict hardware nearest-neighbor layout (`egui::TextureHandle`) to retain integer-scaled pixel edges.
* **Lockstep Clocking:** Uses high-resolution thread-sleep counters to maintain rigid frame intervals derived from the exact rational framerate (e.g. `denominator/numerator` = `100/5012` s ≈ 19.952 ms slices for 50.12 Hz outputs), feeding decoded audio blocks concurrently into native speaker buffers.
* **Seeking:** step-backward and scrub use the footer index to jump to the nearest prior keyframe and decode forward — never a re-decode from frame 0.

### 4.3 The Production Web Player (`zmbv-web`)

* **Core Decoder Loop:** The proven processing and block-matching engine from `zmbv-desktop`, cross-compiled directly to standalone WebAssembly (`wasm32-unknown-unknown`).
* **Streaming & Seeking:** Range-requests the header, then the 16-byte trailer, then the footer index — and only then the frame blocks it needs. Scrubbing seeks via the index (nearest prior keyframe → decode forward). Untrusted `.zmbz` from R2 is parsed under the §3.2 safety bounds.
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

### Phase 1: Native Prototyping & Bootstrap (Current Target)

1. Stand up the **ffmpeg-based ingestion** pipeline in `zmbv-pack` (NEW — see `TASKS.md` §1.3.1): detect `ffmpeg`/`ffprobe` at runtime, accept arbitrary origin containers, re-encode through the ZMBV codec, slice FLAC audio per frame, and feed both streams into the existing `.zmbz` lockstep writer. This makes `zmbv-pack` self-contained for Phase 1 and removes the manual flat-binary step.
2. Write the initial `zmbv-pack` parser to generate `.zmbz` files using `Compression Type 0x00` (Zlib pass-through) and frame-locked FLAC audio streams.
3. Build the desktop player in `egui`, handling native flat-binary block reading, video block decoding, and direct texture array allocation.
4. Verify perfect reproduction against reference files for non-standard screens (e.g., 320x200, 320x240, 384x272) ensuring zero screen tearing, interleaving anomalies, or timing drift.

### Phase 2: High-Density Packaging

1. Integrate the `zstd` engine into `zmbv-pack` to write optimized `0x01` payloads.
2. Update the `egui` decoder logic to process code forks based on the header's compression flag.
3. Profile and optimize the memory lifecycle.

### Phase 3: Web Infrastructure Deployment

1. Port the validated decoder engine to a pure Rust-Wasm target.
2. Construct the Vite TypeScript shell architecture to manage asset indexing, stream fetching via range requests, and WebGL nearest-neighbor canvas drawing.




