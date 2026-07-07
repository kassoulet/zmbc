
# Specification: Project zmbv.tv (Codename: PixelPerfect)

## 1. Project Objective
Build a sovereign, high-fidelity preservation archive and playback engine for classic demoscene captures. The platform guarantees 1:1 pixel purity, zero lossy artifacts, and native hardware timing reconstruction (e.g., 50.12Hz). It explicitly targets arbitrary legacy low-resolution video outputs—spanning irregular MS-DOS modes, Amiga custom copper/playfield dimensions, and arcade layouts—under a strict mandate: **100% pixel-perfect, non-interleaved framebuffers.**

The project follows a localized, phased approach: launching with a native desktop prototyping environment before cross-compiling the stable core decoder logic into a zero-dependency WebAssembly/WebGL deployment pipeline.

## 2. Core Architecture Concept
To eliminate container layer overhead, browser engine scaling degradation, and the compilation bloat of external EBML/Matroska parsers in WebAssembly, `zmbv.tv` discards standard media wrappers. It utilizes a custom flat-binary stream format (`.zmbz`). 

To eliminate audio-video sync drift entirely without cross-clock interpolation, files are completely self-contained via a lockstep frame architecture. Every atomic frame block encapsulates its accompanying time-slice of audio data inline.

* **Phase 1 Stack (Desktop Prototyping Bedrock):** Local Rust CLI encoder + `zmbv-desktop` native desktop player using `egui`/`eframe` for hardware-accelerated viewport development, palette register simulation, and layout validation.
* **Phase 2 Stack (Web Scale-Out Deployment):** Cloudflare Pages + Cloudflare R2 + Client-Side Wasm Decoder Engine + WebGL nearest-neighbor fragment viewport.

---

## 3. The Custom Format: ZMBZ (Flat Binary)
The `.zmbz` format features a compression type identifier. This allows the pipeline to initially bypass the modern transcode overhead, writing raw, extracted legacy ZMBV payload blocks (zlib/DEFLATE) straight into the stream wrapper, deferring `zstd` deep packing tuning until the core frame processing mechanics are stable.

### 3.1 ZMBZ Stream Layout
```text
[Header: 16 Bytes]
  0x00: Magic [4 bytes] ("ZMBZ")
  0x04: Version [2 bytes] (0x00, 0x01)
  0x06: Width [2 bytes] (Little-endian, supports arbitrary low-res targets)
  0x08: Height [2 bytes] (Little-endian, supports arbitrary low-res targets)
  0x0A: Framerate [2 bytes] (Scaled integer, e.g., 5012 for 50.12Hz, 6000 for 60.00Hz)
  0x0C: Compression Type [1 byte]
          - 0x00: Legacy Zlib (Pass-through raw ZMBV container blocks)
          - 0x01: Modern Zstd (Deep-packed delta frame optimization)
  0x0D: Audio Codec [1 byte]
          - 0x00: No Audio
          - 0x01: FLAC (Frame-locked synchronous slices)
          - 0x02..0xFF: Reserved
  0x0E: Reserved [2 bytes]

[Multiplexed Frame Blocks (Sequential Lockstep Loop until EOF)]
  0x10: Video Block Size [4 bytes, u32] (Length of compressed video payload)
  0x14: Audio Block Size [4 bytes, u32] (Length of compressed audio payload)
  0x18: Video Payload [N bytes]         (Zlib/Zstd packet containing ZMBV delta commands)
  0x18+N: Audio Payload [M bytes]       (FLAC audio stream slice for exactly this frame)

```

---

## 4. Technical Component Specifications

### 4.1 The Transcoder CLI (`zmbv-pack`)

A static, standalone Rust utility responsible for source conversion.

* **Extraction:** Interfaces with native extractors to separate audio and video components from master hardware capture formats.
* **Mode 0 (Bootstrap Pass-through):** Strips legacy AVI chunk flags, maintains the intact zlib data packets, segments matching synchronous audio frames into FLAC slices, and writes them directly into the `.zmbz` structural payload layout (`Compression: 0x00`).
* **Mode 1 (Deep Optimization):** Fully expands legacy payloads to calculate true baseline frame states, compresses them via high-ratio `zstd-19` dictionaries, and writes them as `.zmbz` production targets (`Compression: 0x01`).

### 4.2 The Desktop Prototyping Player (`zmbv-desktop`)

A lightweight native desktop engine built to solidify the codec core without browser environment variance.

* **Interface & Tooling:** Powered by `egui` + `eframe`. Provides an immediate-mode testing dashboard visualizing frame step timing, bitstream status, palette maps, and playback controls.
* **Texture Pipeline:** Bypasses engine-level texture smoothing. Decoded framebuffers are mapped directly into an `egui::ColorImage` context and committed straight to GPU memory using a strict hardware nearest-neighbor layout (`egui::TextureHandle`) to retain integer-scaled pixel edges.
* **Lockstep Clocking:** Uses high-resolution thread-sleep counters to maintain rigid frame intervals (e.g., exactly 19.952ms slices for 50.12Hz outputs), feeding decoded audio blocks concurrently into native speaker buffers.

### 4.3 The Production Web Player (`zmbv-web`)

* **Core Decoder Loop:** The proven processing and block-matching engine from `zmbv-desktop`, cross-compiled directly to standalone WebAssembly (`wasm32-unknown-unknown`).
* **Display Engine:** Connects to a canvas via custom WebGL fragment shader targets, enabling 1:1 pixel array blitting with structural switches for integer scaling rules and native CRT/scanline overlay behaviors.

---

## 5. Implementation Roadmap

### Phase 1: Native Prototyping & Bootstrap (Current Target)

1. Write the initial `zmbv-pack` parser to generate `.zmbz` files using `Compression Type 0x00` (Zlib pass-through) and frame-locked FLAC audio streams.
2. Build the desktop player in `egui`, handling native flat-binary block reading, video block decoding, and direct texture array allocation.
3. Verify perfect reproduction against reference files for non-standard screens (e.g., 320x200, 320x240, 384x272) ensuring zero screen tearing, interleaving anomalies, or timing drift.

### Phase 2: High-Density Packaging

1. Integrate the `zstd` engine into `zmbv-pack` to write optimized `0x01` payloads.
2. Update the `egui` decoder logic to process code forks based on the header's compression flag.
3. Profile and optimize the memory lifecycle.

### Phase 3: Web Infrastructure Deployment

1. Port the validated decoder engine to a pure Rust-Wasm target.
2. Construct the Vite TypeScript shell architecture to manage asset indexing, stream fetching via range requests, and WebGL nearest-neighbor canvas drawing.




