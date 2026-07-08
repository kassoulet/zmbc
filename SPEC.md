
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
| `0x0A` | 1 | Pixel Format | `0x08` pal8 · `0x0F` RGB555 · `0x10` RGB565 · `0x18` RGB888 (24bpp, BGR) · `0x20` XRGB8888 |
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
| N | Video Payload | Zlib/Zstd packet containing ZMBV keyframe or delta commands (§3.3) |
| M | Audio Payload | FLAC audio stream slice for exactly this frame (§3.1.1) |

Exposing the keyframe bit at the container layer lets the reader and the footer index
classify a frame **without decompressing its payload** — the basis for fast seeking.

#### 3.1.1 Audio-Slice Semantics (FLAC)

Each audio payload is a **complete, standalone FLAC stream** — `fLaC` magic bytes,
STREAMINFO metadata block, and all compressed audio frames — not a bare FLAC frame.
This makes every slice independently decodable: a seek to frame N can decode the
audio for that frame without knowledge of any prior frame.

**Per-slice overhead.** A standalone FLAC stream carries a ~42-byte fixed header
(`fLaC` + STREAMINFO block). At 50-60 fps this adds ~2.0-2.5 KiB/s of overhead —
tiny relative to the audio payload itself (~2-4 KiB/frame at 44.1 kHz stereo).

**STREAMINFO vs header.** A FLAC slice's STREAMINFO block may disagree with the
container header's `AudioSampleRate` / `AudioChannels` / `AudioBitsPerSample`. The
STREAMINFO inside each slice is **normative** — the container header's audio fields
are metadata hints for quick inspection. Decoders MUST use the STREAMINFO from the
first decoded slice (or, for seeking, the STREAMINFO of the seek-target slice) and
treat the header's audio fields as informational only.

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
`index_start` to the Index Array, then walks it linearly backwards from the target
frame to find the nearest **prior keyframe** and decodes forward to the target frame.
The web player fetches only the last 16 bytes, then the index, then the individual
frame blocks it needs — no full-file download required.

**Streaming files** (`frame_count = 0`): when the header's frame count is unknown,
the reader reads the 16-byte trailer to obtain `index_start` and then determines the
number of index entries from the available bytes: `(file_size - TRAILER_SIZE -
index_start) / INDEX_ENTRY_SIZE`. The number of entries inferred this way, not any
header field, is authoritative for the index.

**Authority:** the footer index is authoritative for the actual number of frames in
the file. The header's `frame_count` is an informational hint for quick-scan /
streaming and may disagree with the index (e.g. when the writer back-patched it
after dropping frames). Decoders that need the exact count should read the index.

### 3.2 Parser Safety

`.zmbz` files may arrive from untrusted sources (R2 range requests, user uploads), so
readers **must not trust size fields blindly**:

* Reject any Video/Audio Block Size that exceeds the remaining file bytes, and cap the
  video size to a sane multiple of `width × height × bytes_per_pixel`.
* Cap decompressed output: a keyframe payload is exactly `width × height ×
  bytes_per_pixel` (plus an optional 768-byte palette for pal8) plus the 1-byte
  flags prefix. A delta payload is bounded by **`framebuffer_size × 4`** — the
  worst-case delta at 8 bpp using 0x02 (per-pixel XOR) records costs `2 + bppb`
  bytes per changed pixel, which at `bppb = 1` with every pixel changed reaches
  `framebuffer_size × (1 + 2) = framebuffer_size × 3`. The ×4 multiplier adds
  headroom for the flags byte, palette, motion vectors, and raw-block fallbacks.
  Never `read_to_end` into an unbounded buffer (guards against decompression bombs).
* Validate footer index offsets are in-bounds and monotonically increasing before
  trusting them.
* A per-frame or whole-stream CRC mismatch is a hard read error (corruption / bitrot
  detected), not a warning. The checksum is **CRC-32C (Castagnoli polynomial)** — same
  4-byte footprint as IEEE CRC-32 but with stronger error detection and a single-
  instruction hardware path on x86-64 (SSE4.2) and ARMv8, so verifying every frame is
  effectively free in the native decode loop.

### 3.3 Inner Video Bitstream

Each `Video Payload` in a Frame Block (§3.1) is an independently compressed
**inner ZMBV frame** — a private dialect produced by `zmbv-core`'s encoder and
consumed by its decoder. It is NOT the real FFmpeg/DOSBox ZMBV codec (which uses a
continuous zlib stream with `Z_SYNC_FLUSH`). Every frame — keyframe or delta — is
independently compressed with Zlib or Zstd per the header's `CompressionType`.

#### 3.3.1 Decompressed Wire Format

After decompression, the inner byte stream is:

```text
Offset 0:    Frame Flags byte
             bit 0 — KEYFRAME     (1 = full framebuffer snapshot, 0 = delta)
             bit 1 — HAS_PALETTE  (1 = next 768 bytes are a 256×RGB palette)
             bit 2 — SUB_FILTER   (1 = pixel body is planar+Sub-filtered — see §3.4)
             bits 3-7 — reserved

If HAS_PALETTE (pal8 keyframes only):
  768 bytes of palette (256 entries × 3 bytes = R, G, B).

If KEYFRAME:
  width × height × bytes_per_pixel bytes of raw pixel data.
  For pre-filtered formats (§3.4), this is the planar (± Sub-filtered) body.

Else (DELTA):
  Block-by-block opcode stream — see §3.3.2 below.
```

#### 3.3.2 Delta Opcode Stream

The delta body is processed block-by-block, top-to-bottom then left-to-right, in
blocks of `bw × bh` pixels:

| BPP     | bw  | bh  | Block Pixels | Bytes/Block       |
|---------|-----|-----|-------------|--------------------|
| 8       | 8   | 8   | 64          | 64 × bppb         |
| 15,16   | 4   | 4   | 16          | 32 (bppb = 2)     |
| 24      | 4   | 4   | 16          | 48 (bppb = 3)     |
| 32      | 4   | 4   | 16          | 64 (bppb = 4)     |

Each block is one byte of **opcode**, followed by opcode-specific payload:

| Opcode | Name           | Payload |
|--------|----------------|---------|
| `0x00` | SKIP           | None — destination block left unchanged from previous frame. |
| `0x01` | MOTION_VECTOR  | 2 signed bytes `(dx+128, dy+128)` — read a bw×bh block from the **previous** frame at offset `(bx+dx, by+dy)` and write it to `(bx, by)`. Source must be entirely within [0,width)×[0,height); out-of-bounds sources are silently skipped. |
| `0x02` | XOR_DELTA      | `u16 LE record_count`, then `record_count × [u16 LE pixel_index, bppb bytes of new pixel value]`. Each record replaces one pixel within the block: `pixel_index` is block-local (0..bw×bh-1), the pixel bytes are the **absolute** new value (not an XOR mask). Records may appear in any order. |
| `0x03` | RAW            | `bw × bh × bppb` bytes of raw pixel data — destination block replaced in full, clipped at right and bottom edges for non-block-aligned dimensions. |
| `0x04` | RESERVED       | LZ-compressed raw (DOSBox/FFmpeg rare path). Rejected as a hard error by the decoder. |

**Edge blocks.** Frames whose dimensions are not a multiple of the block size have
partial blocks at the right and bottom edges. The decoder clips writes on the right
and bottom boundaries so a partial block never overflows the row or framebuffer.

**Motion vector search.** The encoder scans `[-8, +8] × [-8, +8]` for the best
motion vector (lowest SAD against the previous frame). MV wins over XOR only when
SAD ≤ `block_bytes / 2`. Otherwise, the encoder chooses between XOR records (few
differing pixels) and RAW (many differing pixels) based on a `block_bytes / 2`
threshold.

### 3.4 Keyframe Pixel Pre-Filter (Planar + Conditional Sub)

The pre-filtered formats — RGB888 (3 bytes/pixel), XRGB8888 (4 bytes/pixel), and
**pal8** (1 index byte/pixel) — store their keyframe pixel body in a **planar, optionally
sub-filtered** form to improve compression. This pre-filter applies to **keyframe pixel
data only**: delta frames keep their block / motion-vector / XOR structure unchanged. The
**packed** formats RGB555 and RGB565 are never pre-filtered — their channels are
bit-packed within a 2-byte pixel and cannot be separated or Sub-filtered byte-wise.

**Planar layout — mandatory for RGB888 / XRGB8888.** The interleaved pixel buffer
(`P0.b0 P0.b1 … P1.b0 P1.b1 …`) is deinterleaved into one contiguous plane per byte
position — for these formats, one plane per colour channel:

```text
RGB888    : [plane 0: every pixel's byte 0][plane 1: byte 1][plane 2: byte 2]
XRGB8888  : [plane 0][plane 1][plane 2][plane 3]
```

Each plane is `width × height` bytes in row-major order. Planar is mandatory and fixed for
these formats, so it carries **no flag** — the decoder infers it from the header Pixel
Format and always de-planarizes after decompression, before rendering.

For **pal8**, a pixel is a single index byte, so there is exactly one plane (the index
plane) and the planar step is the identity — only the Sub filter below applies.

**Sub filter — conditional, keyframe flags bit 2.** Optionally, each plane is then
Sub-filtered PNG-style: every byte is replaced by its difference (mod 256) from the
previous byte in the **same row of the same plane**; the first byte of each row uses a
left-neighbour of `0` (per-row reset). This surfaces long runs of small / zero values for
the entropy coder.

The encoder **MUST** compress the keyframe body **both** ways — planar-only and
planar+sub — and emit whichever *compressed* result is smaller, setting keyframe flags
**bit 2** iff the sub-filtered form was chosen. Keyframes occur only at the keyframe
interval, so the double-compression cost is infrequent. The decoder reverses Sub
(`raw[x] = filtered[x] + raw[x-1]` mod 256, per row within each plane) **only when bit 2
is set**, then de-planarizes.

**Palette ordering (pal8, encoder-side).** Sub only compresses well when
spatially-adjacent pixels carry numerically-close indices, but palette indices are
otherwise arbitrary. Before Sub-filtering a pal8 keyframe, an encoder **SHOULD** reorder
the 256 palette entries (e.g. by luma) and remap every pixel index through the same
permutation, so image regions of similar brightness map to neighbouring index values.
This is a **lossless relabelling**: the reordered palette is written into the keyframe
verbatim and the decoder needs no knowledge of it — a sorted-palette keyframe is an
ordinary pal8 keyframe. It **MAY** be folded into the keep-smaller trial (sorted vs.
unsorted). Two constraints: the ordering is fixed for the keyframe's whole GOP (the index
space must not change until the next keyframe, so intra-GOP motion/XOR deltas stay
consistent), and luma order is a heuristic — it helps shaded/photographic content most
and flat hard-edged art least, which is exactly what the keep-smaller trial guards against.

**Keyframe flags byte** — the first byte of the *inner* video payload (before
compression), distinct from the container Frame Block's Frame Flags in §3.1:

| Bit | Meaning |
|-----|---------|
| 0 | Keyframe (`1`) vs delta (`0`) |
| 1 | Palette present (pal8 keyframes only) |
| 2 | Sub filter applied to the pixel body (pre-filtered keyframes — RGB888 / XRGB8888 / pal8; `0` otherwise) |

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




