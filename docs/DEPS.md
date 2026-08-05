# External Dependencies — ZMBC Video Platform

This file lists every third-party dependency in the project, organized by
category and linked to its use site. The project deliberately minimizes
its dependency footprint (see [ARCHITECTURE.md §1](ARCHITECTURE.md#1-what-were-building-and-what-were-not) for the rationale).

---

## A. Rust crate dependencies (runtime)

Every crate in the workspace depends on [`zmbc-core`](../zmbc-core/); its
dependencies are transitive to all consumers unless otherwise noted.

### zmbc-core

| Crate | Version | Purpose |
|---|---|---|
| [`byteorder`](https://crates.io/crates/byteorder) | 1 | Little-endian read/write for the flat binary container (header, GOP lead-in, footer index, trailer). |
| [`crc32c`](https://crates.io/crates/crc32c) | 0.6 | Per-GOP CRC-32C (GopBlock lead-in) + whole-stream CRC-32C (trailer). Hardware-accelerated when available. |
| [`flate2`](https://crates.io/crates/flate2) | 1 | zlib decompression for `CompressionType::Zlib` payloads (keyframes + delta frames + audio). **Encoder-side `flate2` is deprecated** (ROADMAP Phase 1) — `--mode zlib` emits a stderr warning; zstd is the default and recommended path. Decoder-side support is permanent for `.zmbc` files. |
| [`zstd`](https://crates.io/crates/zstd) | 0.13 | Zstd decompression for `CompressionType::Zstd` payloads. Compiles for `wasm32-unknown-unknown` via the `wasm` feature. |

### zmbc-encoder

| Crate | Version | Purpose |
|---|---|---|
| `zmbc-core` | — | (internal path dep) Container types + codec for re-encode. |
| `byteorder` | 1 | Writing header / GOP lead-in / footer in little-endian. |
| `crc32c` | 0.6 | Computing the trailer CRC-32C after writing all GopBlocks. |
| [`clap`](https://crates.io/crates/clap) | 4 (derive) | CLI argument parsing (`pack`, `info`, `verify` subcommands). |
| [`claxon`](https://crates.io/crates/claxon) | 0.4 | FLAC decoder — used by the `verify` subcommand to validate per-GOP audio payloads. *Also a dev-dep of zmbc-core.* |
| `flate2` | 1 | zlib compression for `--mode zlib` re-encode. **Deprecated for new encoding** — ROADMAP Phase 1 emits a stderr warning on `--mode zlib`. Retained (not yet removed) for back-compat with the existing CLI surface. |
| `zstd` | 0.13 | Zstd compression (default) for re-encode. |
| [`flacenc`](https://crates.io/crates/flacenc) | 0.5.1 | FLAC encoder — compresses per-GOP PCM audio into the `gop_audio_payload` block. *Also a dev-dep of zmbc-core.* |
| [`signal-hook`](https://crates.io/crates/signal-hook) | 0.3 | Graceful shutdown on SIGINT/SIGTERM during long encodes. |
| [`png`](https://crates.io/crates/png) | 0.17 | PNG encoding for embedded capture snapshots in `--report` HTML. |
| [`base64`](https://crates.io/crates/base64) | 0.22 | Base64-encode PNG snapshots for inline `data:image/png;base64,...` URIs in reports. |
| [`serde`](https://crates.io/crates/serde) | 1 (derive) | `Serialize` for the thumbgrid `layout.json` descriptor (grid → GOP → frame mapping). |
| [`serde_json`](https://crates.io/crates/serde_json) | 1 | Writing the thumbgrid `layout.json` sidecar (parity with `zmbc-inspect thumbgrid`). |
| [`indicatif`](https://crates.io/crates/indicatif) | 0.17 | Progress bar during encode (frames processed / GOPs written). |

### zmbc-player

| Crate | Version | Purpose |
|---|---|---|
| `zmbc-core` | — | (internal path dep) Container parsing + codec decode for playback. |
| `claxon` | 0.4 | FLAC decode — decompresses per-GOP `gop_audio_payload` to PCM for audio output. |
| [`cpal`](https://crates.io/crates/cpal) | 0.15 | Cross-platform audio output (PCM ring buffer → physical device). |
| [`eframe`](https://crates.io/crates/eframe) | 0.31 | Desktop window + event loop (wraps egui + winit). Provides the player UI (toolbar, scrubber, OSD, debug dashboard). |
| [`opus`](https://crates.io/crates/opus) | 0.3 | Opus decode — decompresses per-GOP `gop_audio_payload` to PCM for audio output. *Also a dev-dep of zmbc-encoder.* |
| `png` | 0.17 | PNG screenshot export (`ZMBC_PLAYER_SCREENSHOT=1`). |

### zmbc-decoder-wasm (wasm)

| Crate | Version | Purpose |
|---|---|---|
| `zmbc-core` | — | (internal path dep) Container parsing + codec decode, compiled for `wasm32-unknown-unknown`. |
| [`wasm-bindgen`](https://crates.io/crates/wasm-bindgen) | 0.2 | JS ↔ Rust bindings. Exposes `ZmbcWasmDecoder` as a JavaScript class. |
| [`js-sys`](https://crates.io/crates/js-sys) | 0.3 | Low-level JS interop for typed array buffers. |
| [`opus-decoder`](https://crates.io/crates/opus-decoder) | 0.1.1 (**vendored**) | Pure-Rust Opus packet decode for the raw §6.35 packet path. **Vendored** at `vendor/opus-decoder` via `[patch.crates-io]` (see the root `Cargo.toml`) with a one-line CELT collapse-mask clamp (`blocks ≤ 8`, matching libopus `IMIN(b, 8)`); upstream overflow-panics in debug builds on transient-heavy packets. See `vendor/opus-decoder/README.patch.md`. |

### zmbc-inspect

| Crate | Version | Purpose |
|---|---|---|
| `zmbc-core` | — | (internal path dep) Container parsing + codec decode for ZMBC files. |
| `clap` | 4 (derive) | CLI argument parsing (`zmbc` subcommand). |
| `png` | 0.17 | PNG encoding for snapshot frames in HTML reports. |
| `base64` | 0.22 | Base64-encode PNG snapshots for inline `data:` URIs. |
| `flate2` | 1 | zlib decompression for `CompressionType::Zlib` payloads (inspect reads legacy `.zmbc` files). |
| `byteorder` | 1.5 | Little-endian read/write for flat binary container parsing. |

### zmbc-worker-sheet

The Worker path's shared algorithm crate (workspace member, builds for
native tests and `wasm32-unknown-unknown`).

| Crate | Version | Purpose |
|---|---|---|
| `zmbc-core` | — | (internal path dep) Container parsing, `decompress_prefix` keyframe early-stop, `SeekableZmbcReader` for the in-memory extractor. |
| [`png`](https://crates.io/crates/png) | 0.18 | Indexed-PNG8 writing (`set_palette`/`set_trns`, 8-bit) — the exact-palette fallback codec. Also used in tests to round-trip-decode the PNG8 output. |
| [`gamut-webp`](https://crates.io/crates/gamut-webp) | 0.3.0 | Pure-Rust VP8 intra WebP encoding — the primary sheet codec (lossy q75). |
| `gamut-core` | 2.0.1 | `ImageRef`/`Rgba8`/`Dimensions` input types for `gamut-webp`. |
| `serde` / `serde_json` | 1 | `SheetValidateOutcome` layout descriptor serialization. |

### zmbc-worker (wasm)

The Cloudflare Worker (`workers-rs`). **Not a workspace member** — build
wasm32-only via `cargo build --target wasm32-unknown-unknown --release
--manifest-path crates/zmbc-worker/Cargo.toml`.

| Crate | Version | Purpose |
|---|---|---|
| `zmbc-core` | — | (internal path dep) Header/framerate types for the catalog row. |
| `zmbc-worker-sheet` | — | (internal path dep) validate → extract → shard → encode pipeline. |
| [`worker`](https://crates.io/crates/worker) | 0.8.5 | `workers-rs` runtime: `#[event(fetch)]`, Router, R2 `Bucket`/`Data`/`HttpMetadata`, D1 `D1Database`/`D1Type` (via the `d1` feature), `js_sys` re-export for the unix clock. |
| `serde` / `serde_json` | 1 | Request body + response JSON. |

Deployment config sample: `crates/zmbc-worker/wrangler.toml.example` (R2
`ZMBC_BUCKET` + D1 `ZMBC_D1` bindings).

---

## B. Rust crate dependencies (dev/build only)

These are not linked in release builds.

| Crate | Version | Used by | Purpose |
|---|---|---|---|
| `claxon` | 0.4 | zmbc-core (dev) | FLAC decode in `flac_audio_pipeline_round_trip.rs` integration test. |
| `flacenc` | 0.5.1 | zmbc-core (dev) | FLAC encode in `multi_gop_flac_audio_slices.rs` integration test. |
| `flate2` | 1 | zmbc-core (dev), zmbc-decoder-wasm (dev) | zlib compress for test fixture synthesis. |
| `zstd` | 0.13 | zmbc-core (dev) | Zstd compress for test fixture synthesis. |
| `opus` | 0.3 | zmbc-encoder (dev) | Opus decode in e2e audio pipeline test. |
| [`wasm-bindgen-test`](https://crates.io/crates/wasm-bindgen-test) | 0.3 | zmbc-decoder-wasm (dev) | Running Rust tests under a Node.js wasm runtime. |
| [`jszip`](https://crates.io/crates/jszip) | 3.10.1 | zmbc-web-platform (npm dev) | Used in vitest tests for binary fixture handling. |

---

## C. Runtime system dependencies

These programs must be installed on the **host system** (not managed by Cargo).

| Tool | Required by | Version | Purpose |
|---|---|---|---|
| **`ffmpeg`** | zmbc-encoder (pack), zmbc-player (ffmpeg-backed ) | ≥ 4.x with `zmbv` codec compiled in | Source video demux / decode (encoder); future general-playback backend (player). The encoder pipes raw video frames + PCM audio through `ffmpeg`'s `libavcodec` ZMBV decoder in the `--from-video` path. |
| **`ffprobe`** | zmbc-encoder (pack) | ≥ 4.x (shipped with ffmpeg) | Source video metadata extraction (width, height, pixel format, framerate, audio params, duration, bitrate) via `-show_entries`. |

Check for ffmpeg availability:
```bash
ffmpeg -codecs 2>/dev/null | grep -i zmbv   # must return a line
ffprobe -version >/dev/null                  # must exit 0
```

---

## D. Build-time tools

| Tool | Required | Version | Purpose |
|---|---|---|---|
| **Rust toolchain** | All crates | `1.97.0` (pinned in [`rust-toolchain.toml`](../rust-toolchain.toml)) | Compiles all Rust crates. Managed via `rustup`. |
| **Cargo** | All crates | Shipped with Rust toolchain | Build system for all Rust code. |
| **`wasm-pack`** | zmbc-decoder-wasm (wasm) | ≥ 0.12 | Builds zmbc-decoder-wasm to `wasm32-unknown-unknown` for the web player. |
| **Node.js** | zmbc-web-platform, zmbc-web-platform | ≥ 18 | Runs the Vite dev server and builds the TypeScript web shells. |
| **npm** | Web players | Shipped with Node.js | Installs npm dependencies for the web shells. |

---

## E. NPM dependencies

### Runtime

These are internal workspace packages (not third-party):

| Package | Location | Type |
|---|---|---|
| `zmbc-decoder-wasm` | `zmbc-web-platform/pkg` | Compiled wasm + JS bindings |
| `zmbc-web-player-shared` | `zmbc-web-player-shared/` | Shared TypeScript modules (decoder, renderer, shaders, audio, theme, dom) |

### Dev / build tools

| Package | Version | Used by | Purpose |
|---|---|---|---|
| [`typescript`](https://www.npmjs.com/package/typescript) | ^7.0 | Web players | TypeScript type-checker (`tsc --noEmit`). |
| [`vite`](https://www.npmjs.com/package/vite) | ^8.1 | Web players | Build tool / dev server for the web shell. |
| [`vitest`](https://www.npmjs.com/package/vitest) | ^4.1 | Web players | Unit test runner for TypeScript modules. |
| [`@types/node`](https://www.npmjs.com/package/@types/node) | ^26.1 | Web players | TypeScript type definitions for Node.js APIs (used in vitest environment). |
| [`jsdom`](https://www.npmjs.com/package/jsdom) | ^29.1 | zmbc-web-player-shared | DOM environment for vitest (needed by `theme.test.ts`). |
| [`jszip`](https://www.npmjs.com/package/jszip) | ^3.10 | zmbc-web-platform | Binary fixture handling in vitest tests. |

---

## F. Platform-specific system dependencies (Linux only)

Required for compiling the desktop player (`zmbc-player`), which pulls in
`eframe` (egui → winit → x11/wayland) and `cpal` (→ ALSA).

Install on Ubuntu/Debian:
```bash
sudo apt-get install -y \
  libx11-dev libxkbcommon-dev libwayland-dev \
  libfontconfig1-dev libfreetype-dev libssl-dev \
  libgtk-3-dev libasound2-dev \
  ffmpeg
```

CI installs these via the `apt-get` step in [`.github/workflows/ci.yml`](../.github/workflows/ci.yml).

| Package | Needed by | Purpose |
|---|---|---|
| `libx11-dev` | eframe/winit (X11 backend) | X11 display server headers. |
| `libxkbcommon-dev` | eframe/winit (X11 backend) | X11 keyboard input. |
| `libwayland-dev` | eframe/winit (Wayland backend) | Wayland display server headers. |
| `libfontconfig1-dev` | egui | Font discovery and rendering. |
| `libfreetype-dev` | egui | FreeType font rasterization. |
| `libssl-dev` | eframe (networking) | TLS for any network features. |
| `libgtk-3-dev` | eframe (file dialog) | Native file-open/save dialogs (optional, egui fallback present). |
| `libasound2-dev` | cpal | ALSA audio backend. |
| `ffmpeg` | zmbc-encoder | Runtime dependency (see §C above). Also provides the `libavcodec` development headers if needed. |---

## G. CI-only dependencies

These tools are installed and used only in CI ([`.github/workflows/ci.yml`](../.github/workflows/ci.yml)).

| Tool / Crate | Version | Purpose |
|---|---|---|
| [`cargo-audit`](https://crates.io/crates/cargo-audit) | latest (installed via `cargo install`) | Vulnerability scan of the dependency tree against RustSec Advisory Database. |
| [`cargo-deny`](https://crates.io/crates/cargo-deny) | 0.18.1 (pinned) | License compliance + duplicate dependency + advisory check. Configured in [`deny.toml`](../deny.toml). |
| [`prek`](https://pypi.org/project/prek/) | 0.4.1 (pinned) | Pre-commit hook runner (config validation in CI; hook execution locally). |
| `clippy` | Shipped with Rust toolchain | Linting gate (`cargo clippy --workspace --all-targets -- -D warnings`). |
| `rustfmt` | Shipped with Rust toolchain | Formatting gate (`cargo fmt --all -- --check`). |

---

## H. Feature flags and optional dependencies

| Feature flag | Crate | What it enables |
|---|---|---|
| `wasm` | zstd (in zmbc-core) | Compiles zstd for `wasm32-unknown-unknown` (no ASM backends). Always enabled for zmbc-core. |
| `derive` | clap (in zmbc-encoder, zmbc-inspect) | Enables `#[derive(Parser)]` / `#[derive(Subcommand)]` derive macros for CLI structs. |
| `memory-budget-assert` | zmbc-core (optional) | Emits `eprintln!` warning when a GOP's decoded pixel buffer exceeds 1 GiB. Off by default. |

---

## I. RustSec / license notes

All dependencies are permissively licensed. The allow-list is defined in
[`deny.toml`](../deny.toml) and covers: MIT, Apache-2.0, BSD-3-Clause, ISC,
Zlib, Unicode-3.0, CC0-1.0, 0BSD, BSL-1.0.

No copyleft (GPL/LGPL/AGPL) dependencies are admitted. This is enforced by
`cargo deny` in CI.

---

## J. Browser API dependencies (web-player orchestration)

The web player (`zmbc-web-platform/`) and its shared library
(`zmbc-web-player-shared/`) rely on browser APIs that are **not** Rust
crates or npm packages — they are platform capabilities required at
runtime. See [ARCHITECTURE.md §2.4](ARCHITECTURE.md#24-codec-vs-orchestration--what-decoderts-actually-is)
for a quantified breakdown of the ~1,100-line browser orchestration layer
vs the true codec.

Each row below lists the API, the file(s) that consume it directly, and
what it enables. Absence of any one of these (e.g. a headless environment
without WebGL) disables the corresponding feature but does not crash the
app — every dependency is failable at the constructor / first-use call
site.

| API | File(s) | Role |
|---|---|---|
| **`WebAssembly`** | `decoder.ts` (via `wasm-bindgen` generated code) | Foundation API — loads and instantiates the compiled `zmbc_decoder_wasm_bg.wasm` binary. Every `initWasm()` call eventually reaches `WebAssembly.instantiate()` (or `WebAssembly.instantiateStreaming()`). Without `WebAssembly` in the global scope, no decoder, encoder, or renderer can initialise — **hard requirement** for all web-player routes. |
| **`fetch()`** | `decoder.ts`, `browse.ts`, `watch.ts`, `studio.ts`, `upload.ts`, `manifest.ts` | HTTP I/O for `.zmbc` file data (with `Range`/`Content-Range` headers), `catalog.json`, `.meta.json` sidecars, and Pouët API queries. The streaming pipeline in `decoder.ts::ZmbcRemoteFile` sends `Range` requests for header bytes followed by per-GOP block fetches — every frame served to the decoder arrives through a `fetch()` call. |
| **`Web Worker`** (`new Worker()`, `postMessage()`, `onmessage`) | `watch.ts`, `simple-player.ts`, `browse.ts`, `encode.ts`, `upload.ts`, `decode-worker.ts`, `encode-worker.ts` | Off-main-thread WASM decode (watch, browse thumbnails) and AVI→ZMBC encode (encode, upload). The main thread sends raw block bytes via `postMessage()` and receives decoded RGBA frames back — the animation loop never blocks on WASM. |
| **`requestAnimationFrame()`** | `watch.ts`, `simple-player.ts`, `browse.ts` | Browser-composited animation loop for playback. Each frame reads the next decoded frame from the queue and uploads it to WebGL. Falls back gracefully when the tab is backgrounded (browser throttles to ~1 fps). |
| **`AudioContext`** / Web Audio API (`decodeAudioData()`, `AudioBufferSourceNode`, `GainNode`, `createBufferSource()`, `AudioBuffer`) | `audio.ts` (shared), `audio-player.test.ts` | Decodes per-GOP FLAC bytes into PCM `AudioBuffer`s, manages GOP-boundary crossfade via `GainNode` gain ramps, and drives physical audio output. Created lazily on first `play()` call; state-managed through `resume()`/`close()`. |
| **`WebGL2RenderingContext`** (`canvas.getContext("webgl2")`, `texImage2D()`, shader compilation) | `renderer.ts`, `shaders.ts` | GPU-accelerated nearest-neighbour texture upload and optional CRT-post-processing fragment shaders. `canvas.getContext("webgl2")` is called once in the constructor; failure throws early and prevents playback. |
| **`URL.createObjectURL()`** | `studio.ts`, `browse.ts`, `encode.ts`, `simple-player.ts`, `upload.ts`, `storage.ts` | Creates downloadable blob URLs for encoded `.zmbc` files, `.meta.json` sidecars, and IndexedDB-stored videos. Each `createObjectURL()` call is paired with a `revokeObjectURL()` on cleanup or download. |
| **`localStorage`** | `theme.ts` | Persists the user's light/dark theme preference across sessions. Accessed via `localStorage.getItem()`/`setItem()` with a try/catch guard for private-browsing modes where writes throw. |
| **`indexedDB`** | `storage.ts`, `upload.ts` | Offline-capable storage for uploaded `.zmbc` files. Used as a fallback when S3 upload is unavailable (local dev) or as the primary store for in-browser encodes. Backs the browse grid's "Local" section. |
| **`canvas.toBlob()`** | `image-format.ts` | Encodes canvas pixels to PNG or AVIF for thumbnail generation (studio thumbnail picker, browse card captures). Attempts `image/avif` first with a PNG fallback. |
| **`AbortSignal.timeout()`** | `manifest.ts`, `studio.ts`, `browse.ts` | HTTP request timeout (typically 3–10 s) to prevent hung fetches from blocking the UI indefinitely. Used by `catalog.json` fetch, `.meta.json` fetch, and Pouët API calls. |
| **`HTMLCanvasElement`** | `renderer.ts`, `image-format.ts` | The rendering surface. Created by the player HTML template; sized by `Renderer.resize()` for integer-scale factor. Also used in `image-format.ts` as an off-screen canvas for `toBlob()` thumbnail extraction. |
| **`performance.now()`** | `audio.ts` | High-resolution timestamp for sequential-playback optimisation — distinguishes frame-by-frame advances (< 50 ms between calls) from seek-based restarts. |

**Key architectural invariants:**

- Every API in this table is accessed exclusively from the **browser main
 thread** or from a **dedicated Web Worker** — never from within WASM
 linear memory. The WASM decoder (`zmbc-decoder-wasm/`) has zero knowledge
 of `fetch()`, `AudioContext`, or `WebGL2RenderingContext`.
- The `fetch()` + `Range` header combination is the **only** data transport
 for streaming playback. No WebSocket, no Media Source Extension, no
 custom protocol handler.
- Audio is routed through `AudioContext.decodeAudioData()` (the browser's
 built-in FLAC decoder for per-GOP FLAC bytes) rather than a custom WASM
 FLAC pipeline — the browser already ships a hardware-accelerated
 decoder.
- `WebGL2RenderingContext` is **always** the rendering target. There is no
 2D canvas fallback; on systems without WebGL2 the player throws early.
