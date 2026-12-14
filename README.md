# ZMBC Video Platform — Archive, serve, and play pixel-perfect captures

[![CI](https://github.com/kassoulet/zmbc/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/kassoulet/zmbc/actions/workflows/ci.yml)
[![Rust](https://img.shields.io/badge/MSRV-1.97.0-dea584?logo=rust&logoColor=white)](rust-toolchain.toml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue)](LICENSE-MIT)
[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue)](LICENSE-APACHE)

> **⚠️ Pre-1.0.** The wire format is still evolving in place. No backward-compatibility shims.
> Pin to a commit if you need stability.

**A complete toolkit for encoding, serving, and playing `.zmbc` video files — lossless, streamable, and ~6× smaller than raw DOSBox/Amiga captures.** This repo provides everything you need to build your own `.zmbc` archive and viewing site: the container format, the codec, the encoder CLI, a desktop player, and a browser-based streaming web app.

**Live example:** [**lowres.stream**](https://lowres.stream) — a demoscene capture gallery — runs on this platform. Fork the repo, swap the branding and buckets, and you have your own site.

---

## What it does

Take any DOSBox capture (ZMBV-in-AVI with uncompressed PCM audio) —

```bash
zmbc-encoder encode --from-video capture.avi -o archive.zmbc
```

— and get a single `.zmbc` file that is:

| | Raw `.avi` | `.zmbc` (zstd + `--audio-codec opus`) |
|---|---|---|
| Size | 2.1 GB | ~330 MB |
| Video | zlib-3 (stateful) | zstd-19 (planar + SUB pre-filter) |
| Audio | uncompressed PCM | Opus 128 kbps (default: lossless FLAC) |
| Container | AVI (per-frame idx1 index) | GOP-atomic + at-start seek index |
| Integrity | none | CRC-32C per chunk (header, index, every GOP, META) |
| Streaming | full download | range-request one GOP batch at a time |

**Every pixel is bit-identical to the source.** Every frame. Every time.

Already have DOSBox `.avi` files and not ready to convert? `scripts/zmbv-repack.sh` repacks them in place — recompressed video + FLAC audio, wrapped in Matroska.

---

## Why this platform exists

### Why a new codec?

ZMBZ (planar+zstd) is:

- **Lossless** — every pixel is bit-identical to the source. No chroma subsampling, no rounding.
- **Compact** — zstd + planar pre-filter cuts the video ~25% below zlib; with opt-in Opus audio a 2.1 GB raw DOSBox `.avi` becomes ~330 MB (6×).

### Why a new container?

No existing container meets every requirement simultaneously — Matroska/MP4 need non-trivial parsers in Wasm, AVI doesn't carry pixel format or exact framerate, and none provide per-block CRC integrity. ZMBC was designed from scratch for browser-based, zero-server playback:

- **Zero-dependency Wasm decode** — no tree walking, no padding. A few `read_u32_le` calls.
- **Multi-file, multi-resolution** — a single `.zmbc` can hold captures at different resolutions concatenated via `--multi-res`.
- **Streamable & seekable** — the at-start per-GOP seek index lets a browser fetch exactly the GOPs it needs via HTTP range requests. No full download.
- **Parallel encoding** — GOP blocks are encoded in parallel.

Full rationale in [`docs/FORMAT.md`](docs/FORMAT.md).

---

## Install

**Prerequisites:** Rust (the toolchain is pinned by `rust-toolchain.toml`; `rustup` picks it up).
**ffmpeg is optional:** DOSBox ZMBV `.avi` captures are demuxed and decoded natively; ffmpeg ≥ 4.x is only needed to encode other sources (MKV, MP4, non-ZMBV AVI, `--external-audio`).

```bash
cargo install --path crates/zmbc-encoder   # zmbc-encoder
cargo install --path crates/zmbc-player    # desktop player
cargo install --path crates/zmbc-inspect   # analyzer (optional)
```

Web player (needs `wasm-pack` and Node ≥ 18; the wasm packages must be built before `npm ci`):

```bash
cd frontend/zmbc-web-platform
npm run build:wasm && npm run build:wasm-encoder
npm ci
npm run dev        # http://localhost:5173
```

Or run [`scripts/dev/setup.sh`](scripts/dev/setup.sh) to install and build everything at once.

## Quick start

```bash
# 1. Encode (zstd video + lossless FLAC audio by default)
zmbc-encoder encode --from-video demo.avi -o demo.zmbc

# 2. Play it
zmbc-player demo.zmbc

# 3. Verify integrity (CRC + full decode walk)
zmbc-encoder verify -i demo.zmbc

# 4. Dump the header
zmbc-encoder info -i demo.zmbc
```

---

## What's inside

### Encoder (`zmbc-encoder`)

```
zmbc-encoder encode --from-video video.avi -o output.zmbc [FLAGS]
```

| Flag | Effect |
|---|---|
| `--audio-codec opus --opus-bitrate 128` | Opus audio (default: lossless FLAC) |
| `--keyframe-interval N` | GOP size in frames (default `0` = ~10 s, max 255) |
| `--report report.html` | Self-contained HTML report with per-GOP stats |
| `--multi-res` | Keep each input's native resolution per GOP |
| `--loose-concat` | Coerce mismatched inputs to common spec |
| `--mode zlib` | Opt into zlib for compatibility (default: zstd) |

`--thumbgrid` also writes per-GOP AVIF thumbnails. Other subcommands: `info`, `verify`, `tags` (read/write the META chunk). Full reference: [`docs/CLI.md`](docs/CLI.md).

### Desktop player (`zmbc-player`)

Nearest-neighbor rendering, keyboard-driven. No CLI args needed — everything the player needs is in the file header.

`Space` play/pause · `←→` step frame · `PgUp/Dn` ±10 · `1-4` speed · `C` CRT platform · `X` CRT details · `Z` CRT destruction · `V` CRT settings · `F1` debug dashboard · `Ctrl+D` stats-for-nerds · `Ctrl+↑↓` volume

### Web player

`frontend/zmbc-web-platform/` — a Vite + TypeScript browser app that streams `.zmbc` files over HTTP range requests (header + at-start index → keyframe → forward decode, in a WASM decoder). No full download, no server-side decode. Includes:

- **Browse grid** — reads the catalog from the Worker API (D1)
- **Watch page** — WASM decoder + WebGL renderer, with three viewport scaling modes (Padding / Integer + Smooth / Subpixel Grid AA) and stable video ids (`#/watch?id=…`) that survive file renames
- **In-browser encoder** — AVI → ZMBC conversion in a Web Worker
- **Upload portal** and **Studio** (Pouët metadata search, thumbnail picker) — optional, per deployment

The production API is [`worker-ts/`](worker-ts/) — a Cloudflare Worker (catalog, auth, presigned uploads, admin). See [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) for the full service architecture.

### Inspector (`zmbc-inspect`)

Analyzer for `.zmbc` files — HTML/JSON reports with frame-size charts, a per-GOP table (frame ranges, keyframe/delta bytes, stored-vs-uncompressed ratio, and whether each keyframe body is PNG-Sub filtered or raw) and decoded snapshots — `--gops` prints that table alone to stdout for quick scanning, fast `validate`, and per-GOP AVIF `thumbgrid` (which also renders the grid + card poster for a Matroska AV1 + Opus rendition, one cell per AV1 keyframe). `container` validates the other upload format: a Matroska file (`.mkv`) carrying AV1 video + Opus audio, checked by walking its EBML head rather than with `ffprobe`.

---

## Deploying your own site

The supported deployment is Cloudflare: the `worker-ts/` API plus the static SPA on Cloudflare Pages, with media in R2 (or any S3-compatible bucket with CORS). [`docs/DOWNSTREAM.md`](docs/DOWNSTREAM.md) walks through forking, configuration, rebranding and deployment.

[`examples/self-host/`](examples/self-host/README.md) is a community example (nginx + containers) for people who would rather not use Cloudflare; it is not tested by CI.

---

## Compression

Running 18 demoscene captures through both compression types:

- **Zstd vs Zlib:** ~25% smaller by weighted average. Gains are largest on high-motion XRGB8888 content. Zstd is the default; use `--mode zlib` for zlib compatibility.
- **Opus vs FLAC:** audio shrinks 72–86% at 128 kbps. FLAC (lossless) is the default; Opus is opt-in.
- **vs raw DOSBox AVI:** total size drops from 2.1 GB → ~330 MB (zstd + Opus).

Video is always lossless — bit-identical to source. Full breakdown: [`docs/COMPRESSION_BENCHMARK.md`](docs/COMPRESSION_BENCHMARK.md).

---

## Crate map

| Crate | Directory | Role |
|---|---|---|
| `zmbc-core` | `crates/zmbc-core` | Container + codec library (also compiles to wasm32) |
| `zmbc-avi` | `crates/zmbc-avi` | In-process AVI demuxer + content zoom detection (native & WASM encoders) |
| `zmbv-decoder` | `crates/zmbv-decoder` | Self-contained ZMBV bitstream decoder (DOSBox captures) |
| `zmbc-encoder` | `crates/zmbc-encoder` | CLI transcoder: `encode` / `info` / `verify` / `tags` |
| `zmbc-player` | `crates/zmbc-player` | Desktop viewer (`egui`/`eframe`) |
| `zmbc-inspect` | `crates/zmbc-inspect` | Analyzer for `.zmbc` (`zmbc` / `validate` / `thumbgrid`) and the AV1 MKV upload check (`container`); `thumbgrid` also renders an AV1 MKV's grid + poster |
| `zmbc-integer-zoom` | `crates/zmbc-integer-zoom` | Standalone integer-zoom detector CLI (ffmpeg-based) |
| `zmbc-decoder-wasm` | `crates/zmbc-decoder-wasm` | `wasm-bindgen` browser decoder |
| `zmbc-encoder-wasm` | `crates/zmbc-encoder-wasm` | `wasm-bindgen` browser encoder (outside the Cargo workspace) |
| `worker-ts` | `worker-ts` | **The production Cloudflare Worker** (catalog, auth, presign, upload, admin) |
| `zmbc-web-platform` | `frontend/zmbc-web-platform` | Browse-and-watch web app (Vite + TypeScript) |
| `zmbc-web-player-shared` | `frontend/zmbc-web-player-shared` | Shared TS decoder/renderer/shaders |
| `zmbc-encode-farm` | `backend/zmbc-encode-farm` | Python FastAPI batch encode pipeline (local operator tool) |
| `zmbc-s3-presign` | `backend/zmbc-s3-presign` | Python presigned-upload relay (local dev / self-host) |

---

## Batch & scripting

| Script | Does |
|---|---|
| `scripts/zmbc-encode.sh` | Batch-encode with GOP/Opus variants in parallel |
| `scripts/zmbc-concat.sh` | Concatenate multi-file captures into one `.zmbc` |
| [`scripts/dev/up.sh`](scripts/dev/up.sh) | Launch the local stack for testing (RustFS S3 + farm + presign relay + web player) |

See [`scripts/README.md`](scripts/README.md) for the rest, including benchmarks in [`scripts/bench/`](scripts/bench/).

---

## Docs

| Doc | What's in it |
|---|---|
| [`docs/FORMAT.md`](docs/FORMAT.md) | Byte-level `.zmbc` container spec |
| [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) | System design, crate graph, pipelines |
| [`docs/CLI.md`](docs/CLI.md) | Command-line reference |
| [`docs/DOWNSTREAM.md`](docs/DOWNSTREAM.md) | Run your own site: config, rebranding, deployment |
| [`docs/PERF.md`](docs/PERF.md) | Performance notes and memory baselines |
| [`docs/TESTS.md`](docs/TESTS.md) | Test catalogue |
| [`CONTRIBUTING.md`](CONTRIBUTING.md) | Setup, hooks, conventions, PR workflow |
| [`CHANGELOG.md`](CHANGELOG.md) | What changed, per release |
| [Issues](https://github.com/kassoulet/zmbc/issues) | Open work, bugs and proposals |

---

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE), at your option.

Third-party components and the test-capture fixtures have their own terms; see
[`NOTICE`](NOTICE).
