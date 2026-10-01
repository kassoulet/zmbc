# External Dependencies — ZMBC Video Platform

This file lists every third-party dependency in the project, organized by
category and linked to its use site. The project deliberately minimizes
its dependency footprint (see [ARCHITECTURE.md §1](ARCHITECTURE.md#1-what-were-building-and-what-were-not) for the rationale).

---

## A. Rust crate dependencies (runtime)

Every crate in the workspace depends on [`zmbc-core`](../crates/zmbc-core/); its
dependencies are transitive to all consumers unless otherwise noted.

### zmbc-core

| Crate | Version | Purpose |
|---|---|---|
| [`byteorder`](https://crates.io/crates/byteorder) | 1 | Little-endian read/write for the fourcc-chunked container (header, GOP lead-in, at-start ZIDX index). |
| [`crc32c`](https://crates.io/crates/crc32c) | 0.6 | Per-chunk CRC-32C (each fourcc chunk's envelope: header, at-start ZIDX, every GOP block, META). Hardware-accelerated when available. |
| [`flate2`](https://crates.io/crates/flate2) | 1 | zlib decompression for `CompressionType::Zlib` payloads (keyframes + delta frames + audio). **Encoder-side `flate2` is deprecated** (ROADMAP Phase 1) — `--mode zlib` emits a stderr warning; zstd is the default and recommended path. Decoder-side support is permanent for `.zmbc` files. |
| [`zstd`](https://crates.io/crates/zstd) | 0.13 | Zstd decompression for `CompressionType::Zstd` payloads. Compiles for `wasm32-unknown-unknown` via the `wasm` feature. |

### zmbc-avi

In-process AVI demuxer + content-zoom detection shared by the native and WASM
encoders. **This is what lets ZMBV+PCM DOSBox captures encode without ffmpeg.**

| Crate | Version | Purpose |
|---|---|---|
| `zmbc-core` | — | (internal path dep) Frame/timing types for the demuxed stream. |
| `byteorder` | 1.5 | Reading the AVI RIFF structure (fourcc chunks, `movi` list, header-only frame count). |

### zmbv-decoder

Self-contained ZMBV bitstream decoder (keyframes + delta/motion frames) —
the in-process replacement for shelling out to ffmpeg's `libavcodec` ZMBV
decoder on DOSBox captures.

| Crate | Version | Purpose |
|---|---|---|
| `zmbc-core` | — | (internal path dep) Pixel-format + frame types. |
| `flate2` | 1 | Decompressing the zlib-compressed ZMBV keyframe/delta payloads. |

### zmbc-encoder

| Crate | Version | Purpose |
|---|---|---|
| `zmbc-core` | — | (internal path dep) Container types + codec for re-encode. |
| `zmbc-avi` | — | (internal path dep) In-process AVI demux for the native ZMBV ingest path. |
| `zmbv-decoder` | — | (internal path dep) In-process ZMBV bitstream decode — DOSBox captures skip ffmpeg entirely. |
| `byteorder` | 1 | Writing header / GOP lead-in / at-start ZIDX index in little-endian. |
| `crc32c` | 0.6 | Computing the per-chunk CRC-32C for each written chunk (header, ZIDX, GOP blocks, META). |
| [`clap`](https://crates.io/crates/clap) | 4 (derive) | CLI argument parsing (`encode`, `info`, `verify`, `tags` subcommands, plus the META `show`/`set` helpers; the old `pack` name was removed 2026-08-02). |
| [`claxon`](https://crates.io/crates/claxon) | 0.4 | FLAC decoder — used by the `verify` subcommand to validate per-GOP audio payloads. *Also a dev-dep of zmbc-core.* |
| `flate2` | 1 | zlib compression for `--mode zlib` re-encode. **Deprecated for new encoding** — ROADMAP Phase 1 emits a stderr warning on `--mode zlib`. Retained (not yet removed) for back-compat with the existing CLI surface. |
| `zstd` | 0.13 | Zstd compression (default) for re-encode. |
| [`flacenc`](https://crates.io/crates/flacenc) | 0.5.1 | FLAC encoder — compresses per-GOP PCM audio into the `gop_audio_payload` block. *Also a dev-dep of zmbc-core.* |
| [`opus`](https://crates.io/crates/opus) | 0.3 | In-process Opus **encoding** — raw §6.35 packet framing (no ffmpeg, no Ogg container) for `--audio-codec opus`. *Also a dev-dep of zmbc-decoder-wasm.* |
| [`signal-hook`](https://crates.io/crates/signal-hook) | 0.4 | Graceful shutdown on SIGINT/SIGTERM during long encodes. |
| [`png`](https://crates.io/crates/png) | 0.18 | PNG encoding for embedded capture snapshots in `--report` HTML. |
| [`base64`](https://crates.io/crates/base64) | 0.22 | Base64-encode PNG snapshots for inline `data:image/png;base64,...` URIs in reports. |
| [`ravif`](https://crates.io/crates/ravif) | 0.13 | AVIF encoding for the `--thumbgrid` contact sheets and report AVIF snapshots (`default-features = false`). |
| [`rgb`](https://crates.io/crates/rgb) | 0.8 | Pixel-buffer types fed to `ravif` (and re-exported by it). |
| [`serde_json`](https://crates.io/crates/serde_json) | 1 | Building the embedded thumbgrid JSON (base64 AVIF data URL + fixed grid geometry) for the `--report` HTML plot. |
| [`indicatif`](https://crates.io/crates/indicatif) | 0.18 | Progress bar during encode (frames processed / GOPs written). |

### zmbc-player

| Crate | Version | Purpose |
|---|---|---|
| `zmbc-core` | — | (internal path dep) Container parsing + codec decode for playback. |
| `claxon` | 0.4 | FLAC decode — decompresses per-GOP `gop_audio_payload` to PCM for audio output. |
| [`cpal`](https://crates.io/crates/cpal) | 0.18 | Cross-platform audio output (PCM ring buffer → physical device). |
| [`eframe`](https://crates.io/crates/eframe) | 0.35 | Desktop window + event loop (wraps egui + winit). Provides the player UI (toolbar, scrubber, OSD, debug dashboard, A/B compare). |
| [`egui_glow`](https://crates.io/crates/egui_glow) | 0.35 | egui's glow backend — the render backend that matches eframe 0.35. |
| [`glow`](https://crates.io/crates/glow) | 0.17 | Raw OpenGL ES wrapper used for the CRT shader post-processing pass. |
| [`opus`](https://crates.io/crates/opus) | 0.3 | Opus decode — decompresses per-GOP `gop_audio_payload` to PCM for audio output. |
| `png` | 0.18 | PNG screenshot export (`ZMBC_PLAYER_SCREENSHOT=1`). |
| [`ravif`](https://crates.io/crates/ravif) | 0.13 | AVIF frame export alongside the PNG path (`threading` feature enabled). |
| [`rgb`](https://crates.io/crates/rgb) | 0.8 | Pixel-buffer types fed to `ravif`. |

### zmbc-decoder-wasm (wasm)

| Crate | Version | Purpose |
|---|---|---|
| `zmbc-core` | — | (internal path dep) Container parsing + codec decode, compiled for `wasm32-unknown-unknown`. |
| [`wasm-bindgen`](https://crates.io/crates/wasm-bindgen) | 0.2 | JS ↔ Rust bindings. Exposes `ZmbcWasmDecoder` as a JavaScript class. |
| [`js-sys`](https://crates.io/crates/js-sys) | 0.3 | Low-level JS interop for typed array buffers. |
| [`console_error_panic_hook`](https://crates.io/crates/console_error_panic_hook) | 0.1 | Routes Rust panics to `console.error` with a readable message instead of a wasm abort trap. |
| ~~`opus-decoder`~~ | ~~0.1.1~~ | ~~Pure-Rust Opus packet decode for the raw §6.35 packet path~~ — **removed (2026-08-15, )**. It ran at 0.76× real-time in wasm (PERF §6), so the browser WebCodecs `AudioDecoder` is now the only Opus path (§J); the wasm decoder hands raw packets over and never decodes them itself. |

### zmbc-encoder-wasm (wasm, workspace-EXCLUDED)

Browser AVI (ZMBV) → `.zmbc` encoder. Not a workspace member — built via
`wasm-pack build crates/zmbc-encoder-wasm --target web` into
`frontend/zmbc-web-platform/pkg-encoder` (npm package name `zmbc-encoder-wasm`).

| Crate | Version | Purpose |
|---|---|---|
| `zmbc-core` | — | (internal path dep) Container types + codec for in-browser encode. |
| `zmbc-avi` | — | (internal path dep) In-process AVI demux (header-only frame count + per-frame chunk walk). |
| `zmbv-decoder` | — | (internal path dep) In-process ZMBV bitstream decode. |
| `wasm-bindgen` | 0.2 | JS ↔ Rust bindings for the encoder entry points. |
| `js-sys` | 0.3 | Typed-array interop for the input AVI bytes. |
| `flacenc` | 0.5.1 | Per-GOP FLAC audio encoding. |
| `zstd` | 0.13 | Zstd compression of keyframes/deltas (`wasm` feature). |
| `flate2` | 1 | zlib compression for the legacy `--mode zlib` path. |
| `byteorder` | 1.5 | RIFF chunk reading / little-endian output writing. |
| `serde_json` | 1 | Thumbgrid layout JSON in the encode report. |
| [`ravif`](https://crates.io/crates/ravif) | 0.13 | AVIF encoding for the in-browser per-GOP thumbgrid contact sheet (`render_zmbc_thumbgrid`; `default-features = false`). |
| [`rgb`](https://crates.io/crates/rgb) | 0.8 | Pixel-buffer types fed to `ravif`. |

### zmbc-inspect

| Crate | Version | Purpose |
|---|---|---|
| `zmbc-core` | — | (internal path dep) Container parsing + codec decode for ZMBC files. |
| `clap` | 4 (derive) | CLI argument parsing (`zmbc`, `validate`, `thumbgrid` subcommands). |
| `png` | 0.18 | PNG encoding for snapshot frames in HTML reports. |
| `base64` | 0.22 | Base64-encode PNG snapshots for inline `data:` URIs. |
| `flate2` | 1 | zlib decompression for `CompressionType::Zlib` payloads (inspect reads legacy `.zmbc` files). |
| `byteorder` | 1.5 | Little-endian read/write for flat binary container parsing. |
| [`ravif`](https://crates.io/crates/ravif) | 0.13 | AVIF encoding for `thumbgrid` / report AVIF snapshots (`default-features = false`). |
| [`rgb`](https://crates.io/crates/rgb) | 0.8 | Pixel-buffer types fed to `ravif`. |
| `serde` / `serde_json` | 1 | JSON report + `validate` output serialization (`--json`). |

### zmbc-worker-sheet

The Worker path's shared algorithm crate (workspace member, builds for
native tests and `wasm32-unknown-unknown`).

**Status (2026-10-01):** its only consumer, the Rust `zmbc-worker`, was
RETIRED and the crate **deleted** (OPUS.md W18). This crate survives as a
workspace member and its unit tests still run in `cargo test --workspace`, but
nothing deploys it: `zmbc-inspect thumbgrid` produces the AVIF grids that ship,
and in-browser generation covers the upload path. Kept as reusable,
natively-tested sheet-encoding code.

| Crate | Version | Purpose |
|---|---|---|
| `zmbc-core` | — | (internal path dep) Container parsing, `decompress_prefix` keyframe early-stop, `SeekableZmbcReader` for the in-memory extractor. |
| [`png`](https://crates.io/crates/png) | 0.18 | Indexed-PNG8 writing (`set_palette`/`set_trns`, 8-bit) — the exact-palette fallback codec. Also used in tests to round-trip-decode the PNG8 output. |
| [`gamut-webp`](https://crates.io/crates/gamut-webp) | 0.3.0 | Pure-Rust VP8 intra WebP encoding — the primary sheet codec (lossy q75). |
| `gamut-core` | 2.0.1 | `ImageRef`/`Rgba8`/`Dimensions` input types for `gamut-webp`. |
| `serde` / `serde_json` | 1 | `SheetValidateOutcome` layout descriptor serialization. |

### worker-ts — the production API

The Cloudflare Worker that actually ships (script `lowres-stream`).

| Package | Version | Purpose |
|---|---|---|
| [`hono`](https://hono.dev/) | ^4.6.0 | Router, middleware and `c.json`/`c.text` responses. |
| [`wrangler`](https://developers.cloudflare.com/workers/wrangler/) | **^4.36.0** | CLI + deploy. The floor is not cosmetic: the `[[ratelimits]]` binding that implements the W15 edge rate limiting is **silently dropped** by older versions, which would take the limiter offline with no error. CI runs `wrangler deploy --dry-run` to keep the binding from disappearing. |
| [`@cloudflare/workers-types`](https://www.npmjs.com/package/@cloudflare/workers-types) | ^5.20260930.2 | Worker runtime types for `tsc --noEmit`. Tracked to wrangler's `peerOptional` range — bumping wrangler past a major bumps this too, or `npm ci` fails with ERESOLVE. |
| `typescript` | ^5.6.0 | Type check. |
| `vitest` | ^2.1.0 | Unit tests — the upload-security suite (presign key policy, grant lifecycle, ownership takeover, tombstones, W4 container validation). Needs `skipLibCheck` in `tsconfig.json`: vitest's bundled types reference NodeJS globals this project deliberately does not install, and adding `@types/node` would collide with `@cloudflare/workers-types` (both declare `EventTarget`/`EventListener`). |

---

## B. Rust crate dependencies (dev/build only)

These are not linked in release builds.

| Crate | Version | Used by | Purpose |
|---|---|---|---|
| `claxon` | 0.4 | zmbc-core (dev) | FLAC decode in `flac_audio_pipeline_round_trip.rs` integration test. |
| `flacenc` | 0.5.1 | zmbc-core (dev) | FLAC encode in `multi_gop_flac_audio_slices.rs` integration test. |
| `flate2` | 1 | zmbc-core (dev), zmbc-avi (dev), zmbc-decoder-wasm (dev) | zlib compress for test fixture synthesis. |
| `zstd` | 0.13 | zmbc-core (dev) | Zstd compress for test fixture synthesis. |
| `opus` | 0.3 | zmbc-decoder-wasm (dev) | Opus packet synthesis for the raw §6.35 decoder tests. *(zmbc-encoder's runtime `opus` is listed in §A.)* |
| [`wasm-bindgen-test`](https://crates.io/crates/wasm-bindgen-test) | 0.3 | zmbc-decoder-wasm (dev) | Running Rust tests under a Node.js wasm runtime (`wasm-pack test --node`). |
| [`criterion`](https://crates.io/crates/criterion) | 0.8 | zmbc-core (bench) | Codec + per-frame math micro-benchmarks (`cargo bench -p zmbc-core`, `codec_bench`). |
| [`tempfile`](https://crates.io/crates/tempfile) | 3 | zmbc-player (dev) | Temporary files for player integration tests. |
| `zmbc-encoder` | — | zmbc-decoder-wasm (dev) | (internal path dep) `build_header` factory used to synthesize test fixtures in lockstep with the encoder. |

---

## C. Runtime system dependencies

These programs must be installed on the **host system** (not managed by Cargo).

| Tool | Required by | Version | Purpose |
|---|---|---|---|
| **`ffmpeg`** | zmbc-encoder (non-ZMBV `--from-video` ingest, external audio) | ≥ 4.x | Decodes **non-ZMBV** source formats (MKV, MPEG-TS, NUT, WebM, arbitrary audio files) — the streaming pipe in `streaming.rs::run_encode_from_video` and the PCM extraction in `audio.rs`. **ZMBV+PCM DOSBox captures do NOT need ffmpeg**: they are demuxed/decoded in-process by `zmbc-avi` + `zmbv-decoder` (commit `87e5917`). |
| **`ffprobe`** | zmbc-encoder (non-ZMBV `--from-video` ingest) | ≥ 4.x (shipped with ffmpeg) | Source video metadata extraction (width, height, pixel format, framerate, audio params, duration) via `-show_entries`; a second `-count_frames` pass recovers the exact frame count for containers that don't store `nb_frames`. The native ZMBV path derives everything from the AVI header instead. |

Check for ffmpeg availability (any stock build — the ZMBV codec is *not*
required, the native path decodes ZMBV in-process):
```bash
ffmpeg -version >/dev/null   # must exit 0
ffprobe -version >/dev/null  # must exit 0
```

---

## D. Build-time tools

| Tool | Required | Version | Purpose |
|---|---|---|---|
| **Rust toolchain** | All crates | `1.97.0` (pinned in [`rust-toolchain.toml`](../rust-toolchain.toml)) | Compiles all Rust crates. Managed via `rustup`. |
| **Cargo** | All crates | Shipped with Rust toolchain | Build system for all Rust code. |
| **`wasm-pack`** | zmbc-decoder-wasm, zmbc-encoder-wasm | ≥ 0.13 (CI pins 0.13.1) | Builds the wasm crates to `wasm32-unknown-unknown` for the web player (`npm run build:wasm*`). |
| **Node.js** | zmbc-web-platform, zmbc-web-player-shared | ≥ 20 (Vite 8 / Vitest 4 floor; CI pins Node 22) | Runs the Vite dev server and builds the TypeScript web shells. |
| **npm** | Web players | Shipped with Node.js | Installs npm dependencies for the web shells. |

**Dev-profile exception:** the root `Cargo.toml` sets `opt-level = 3` for
`[profile.dev.package.rav1e]` and `[profile.dev.package.ravif]` — rav1e is
~70× slower unoptimized, which made dev-build thumbgrid/report AVIF snapshots
take ~35 s per GOP grid instead of ~1 s.

---

## E. NPM dependencies

### Runtime

These are internal workspace packages (not third-party):

| Package | Location | Type |
|---|---|---|
| `zmbc-decoder-wasm` | `zmbc-web-platform/pkg` | Compiled wasm + JS bindings (decoder) |
| `zmbc-encoder-wasm` | `zmbc-web-platform/pkg-encoder` | Compiled wasm + JS bindings (AVI→ZMBC encoder) |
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
| [`@playwright/test`](https://www.npmjs.com/package/@playwright/test) | ^1.61 | zmbc-web-platform | End-to-end browser specs (`npm run test:e2e`). |
| [`pi`](https://www.npmjs.com/package/pi) | ^2.0 | root (stray) | Pi-digits calculator — **unused anywhere** (no imports); added accidentally in the `c2bfa08` docs commit. Candidate for removal from the root `package.json`. |

---

## F. Platform-specific system dependencies (Linux only)

Required for compiling the desktop player (`zmbc-player`), which pulls in
`eframe` 0.35 (egui → winit → x11/wayland) and `cpal` (→ ALSA).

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
| `ffmpeg` | zmbc-encoder | Runtime dependency for non-ZMBV sources (see §C above). Also provides the `libavcodec` development headers if needed. |

---

## G. CI-only dependencies

These tools are installed and used only in CI ([`.github/workflows/ci.yml`](../.github/workflows/ci.yml)).

| Tool / Crate | Version | Purpose |
|---|---|---|
| [`cargo-audit`](https://crates.io/crates/cargo-audit) | latest (installed via `cargo install`) | Vulnerability scan of the dependency tree against RustSec Advisory Database. |
| [`cargo-deny`](https://crates.io/crates/cargo-deny) | 0.20.2 (pinned; floor 0.18.6 for CVSS 4.0 support) | License compliance + duplicate dependency + advisory check. Configured in [`deny.toml`](../deny.toml). |
| [`prek`](https://pypi.org/project/prek/) | 0.4.1 (pinned) | Pre-commit hook runner (config validation in CI; hook execution locally). |
| `clippy` | Shipped with Rust toolchain | Linting gate (`cargo clippy --workspace --all-targets -- -D warnings`). |
| `rustfmt` | Shipped with Rust toolchain | Formatting gate (`cargo fmt --all -- --check`). |

---

## H. Feature flags and optional dependencies

| Feature flag | Crate | What it enables |
|---|---|---|
| `wasm` | zstd (in zmbc-core, zmbc-encoder-wasm) | Compiles zstd for `wasm32-unknown-unknown` (no ASM backends). Always enabled for zmbc-core. |
| `derive` | clap (in zmbc-encoder, zmbc-inspect) | Enables `#[derive(Parser)]` / `#[derive(Subcommand)]` derive macros for CLI structs. |
| `d1` | ~~worker (in zmbc-worker)~~ | Removed with the retired Rust Worker (2026-10-01). The production API uses `wrangler`'s own D1 bindings from TypeScript. |
| `threading` | ravif (in zmbc-player) | Parallel AVIF encode for player frame export. |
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
| **`AudioContext`** / Web Audio API (`decodeAudioData()`, `AudioBufferSourceNode`, `GainNode`, `createBufferSource()`, `AudioBuffer`) | `audio.ts` (shared), `audio-player.test.ts` | Decodes per-GOP **FLAC** bytes into PCM `AudioBuffers`, manages GOP-boundary crossfade via `GainNode` gain ramps, and drives physical audio output. Created lazily on first `play()` call; state-managed through `resume()`/`close()`. |
| **WebCodecs `AudioDecoder`** | `opus-webcodecs.ts`, `audio.ts` | Decodes raw §6.35 **Opus** GOP packets via the browser's native Opus decoder (since 2026-08-09; the pure-Rust wasm path was removed 2026-08-15, ). Hands packet payloads to `AudioDecoder` and collects decoded `AudioData` into GOP-aligned PCM buffers. The **only** Opus path — a browser without `AudioDecoder` gets silent Opus. |
| **`WebGL2RenderingContext`** (`canvas.getContext("webgl2")`, `texImage2D()`, shader compilation) | `renderer.ts`, `shaders.ts` | GPU-accelerated nearest-neighbour texture upload and optional CRT-post-processing fragment shaders. `canvas.getContext("webgl2")` is called once in the constructor; failure throws early and prevents playback. |
| **`URL.createObjectURL()`** | `studio.ts`, `browse.ts`, `encode.ts`, `simple-player.ts`, `upload.ts`, `storage.ts` | Creates downloadable blob URLs for encoded `.zmbc` files, `.meta.json` sidecars, and IndexedDB-stored videos. Each `createObjectURL()` call is paired with a `revokeObjectURL()` on cleanup or download. |
| **`localStorage`** | `theme.ts`, `user-preferences.ts` | Persists the user's light/dark theme and player-scaling preference across sessions. Accessed via `localStorage.getItem()`/`setItem()` with a try/catch guard for private-browsing modes where writes throw. |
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
- Audio decode is delegated to the browser wherever possible: **FLAC**
 GOPs route through `AudioContext.decodeAudioData()` (the browser's
 built-in FLAC decoder) and **Opus** GOPs through the WebCodecs
 `AudioDecoder` — the **only** Opus path since removed the
 pure-Rust wasm `opus-decoder` (it measured 0.76× real-time vs the
 browser's native decoder; see ROADMAP/PERF).
- `WebGL2RenderingContext` is **always** the rendering target. There is no
 2D canvas fallback; on systems without WebGL2 the player throws early.

---

## K. Python backend service dependencies

The FastAPI services under [`backend/`](../backend/) are Python 3 services
(pip-installed via their `requirements.txt`; not managed by Cargo).

### zmbc-encode-farm

Batch-encode orchestrator + web dashboard (AVI → ZMBC/MKV workers, Pouët
metadata review, concat groups). Shells out to the `zmbc-encoder` binary
and `ffmpeg` on the host.

| Package | Version | Purpose |
|---|---|---|
| [`fastapi`](https://pypi.org/project/fastapi/) | ≥ 0.115 | Web framework for the operator dashboard + API. |
| [`uvicorn[standard]`](https://pypi.org/project/uvicorn/) | ≥ 0.34 | ASGI server. |
| [`jinja2`](https://pypi.org/project/Jinja2/) | ≥ 3.1 | HTML templating for the `/metadata` review page. |
| [`pyyaml`](https://pypi.org/project/PyYAML/) | ≥ 6 | Parsing `config.yaml`. |

### zmbc-s3-presign

Presigned-POST upload relay (:8001) — receives uploads from the web
player's upload portal and relays them to an S3-compatible store with
SigV4, stamping `.meta.json` sidecars.

| Package | Version | Purpose |
|---|---|---|
| [`fastapi`](https://pypi.org/project/fastapi/) | ≥ 0.115 | Web framework for the `/`, `/upload`, `/health` routes. |
| [`uvicorn[standard]`](https://pypi.org/project/uvicorn/) | ≥ 0.34 | ASGI server. |
| [`boto3`](https://pypi.org/project/boto3/) | ≥ 1.28 | S3 client — `put_object` relay with SigV4 signing. |
| [`python-multipart`](https://pypi.org/project/python-multipart/) | ≥ 0.0.9 | Multipart upload parsing. |
