# ZMBC Video Platform — Archive, serve, and play pixel-perfect captures

[![CI](https://github.com/kassoulet/zmbc/actions/workflows/ci.yml/badge.svg?branch=develop)](https://github.com/kassoulet/zmbc/actions)
[![Rust](https://img.shields.io/badge/MSRV-1.97.0-dea584?logo=rust&logoColor=white)](rust-toolchain.toml)
[![License](https://img.shields.io/badge/license-MIT%2FApache--2.0-blue)](LICENSE-MIT)
[![Built with DeepSeek](https://vibecoded.fyi/badges/terminal/llms/deepseek.svg)](https://vibecoded.fyi/)

> **⚠️ Pre-1.0.** The wire format is still evolving in place. No backward-compatibility shims.
> Pin to a commit if you need stability.

**A complete toolkit for encoding, serving, and playing `.zmbc` video files — lossless, streamable, and ~6× smaller than raw DOSBox/Amiga captures.** This repo provides everything you need to build your own `.zmbc` archive and viewing site: the container format, the codec, the encoder CLI, a desktop player, and a browser-based streaming web app.

**Downstream deployment:** [**lowres**](https://lowres.stream) — a demoscene capture gallery — is the primary deployment of this platform. Fork the repo, swap the branding and S3 buckets, and you have your own site.

---

## What it does

Take any DOSBox capture (ZMBV-in-AVI with uncompressed PCM audio) —

```bash
zmbc-encoder encode --from-video capture.avi -o archive.zmbc
```

— and get a single `.zmbc` file that is:

| | Raw `.avi` | `.zmbc` (zstd + Opus) |
|---|---|---|
| Size | 2.1 GB | ~330 MB |
| Video | zlib-3 (stateful) | zstd-19 (planar + SUB pre-filter) |
| Audio | uncompressed PCM | Opus 128 kbps |
| Container | AVI (per-frame idx1 index) | GOP-atomic + at-start seek index |
| Integrity | none | CRC-32C per chunk (header, index, every GOP, META) |
| Streaming | full download | range-request one GOP at a time |

**Every pixel is bit-identical to the source.** Every frame. Every time.

Already have DOSBox `.avi` files and not ready to convert? `scripts/zmbv-repack.sh` repacks them in place — recompressed video + FLAC audio, wrapped in Matroska.

---

## Why this platform exists

### Why a new codec?

ZMBZ (planar+zstd) is:

- **Lossless** — every pixel is bit-identical to the source. No chroma subsampling, no rounding.
- **Compact** — zstd + planar pre-filter + Opus audio cuts a 2.1 GB raw DOSBox `.avi` to ~330 MB (6×).

### Why a new container?

No existing container meets every requirement simultaneously — Matroska/MP4 need non-trivial parsers in Wasm, AVI doesn't carry pixel format or exact framerate, and none provide per-block CRC integrity. ZMBC was designed from scratch for browser-based, zero-server playback:

- **Zero-dependency Wasm decode** — no tree walking, no chunk IDs, no padding. A few `read_u32_le` calls.
- **Multi-file, multi-resolution** — a single `.zmbc` can hold captures at different resolutions concatenated via `--multi-res`.
- **Streamable & Seekable** — per-GOP at-start seek index lets a browser fetch exactly one GOP at a time via `Content-Range`. No full download.
- **Parallelized Encoding** — multiple GOP blocks are encoded in parallel.

Full rationale in [`docs/FORMAT.md`](docs/FORMAT.md).

---

## Quick start

```bash
# 1. Encode (zstd compression, default)
zmbc-encoder encode --from-video demo.avi -o demo.zmbc

# 2. Play it
zmbc-player demo.zmbc

# 3. Verify integrity
zmbc-encoder verify -i demo.zmbc
```

**Prerequisites:** Rust ≥ 1.97.0, ffmpeg ≥ 4.x (with `zmbv` codec).

Build: `cargo build --release --workspace`

Sample `info` output:

```
Magic: ZMBC
Version: 1
Resolution: 320x200
Pixel Format: XRGB8888 (0x20, 32 bpp)
Framerate: 5012/100 (50.1200 Hz, exact rational)
Compression: Zstd (0x01)
Audio: FLAC — 2 ch, 44100 Hz, 16 bit
Frame Count: 1234
```

---

## What's inside

### Encoder (`zmbc-encoder`)

```
zmbc-encoder encode --from-video video.avi -o output.zmbc [FLAGS]
```

| Flag | Effect |
|---|---|
| `--audio-codec opus --opus-bitrate 128` | Opus audio (default: FLAC) |
| `--keyframe-interval 255` | GOP size (default: 255) |
| `--report report.html` | Self-contained HTML report with per-GOP stats |
| `--multi-res` | Keep each input's native resolution per GOP |
| `--loose-concat` | Coerce mismatched inputs to common spec |
| `--mode zlib` | Opt into zlib for compatibility (default: zstd) |

Also: `info -i file.zmbc` (dump header + frame count) and `verify -i file.zmbc` (CRC + decode walk).

### Desktop player (`zmbc-player`)

Nearest-neighbor rendering, keyboard-driven. No CLI args needed — everything the player needs is in the file header.

`Space` play/pause · `←→` step frame · `PgUp/Dn` ±10 · `1-4` speed · `C` CRT platform · `X` CRT details · `Z` CRT destruction · `V` CRT settings · `F1` debug dashboard · `Ctrl+D` stats-for-nerds · `Ctrl+↑↓` volume

### Web player

`frontend/zmbc-web-platform/` — a Vite + TypeScript browser shell that streams `.zmbc` files over HTTP `Content-Range` (header → at-start index → keyframe → forward decode). No full download. Includes:

- **Browse grid** — reads `manifest.json` / `catalog.json` from a media server
- **Watch page** — WASM decoder + WebGL renderer, range-request streaming, with three viewport scaling modes (Padding / Integer + Smooth / Subpixel Grid AA) and stable video ids (`#/watch?id=…`) that survive file renames
- **In-browser encoder** — AVI → ZMBC conversion via Web Worker
- **Upload portal** — drag-and-drop `.zmbc` upload via presigned POST to S3
- **Studio** — Pouët metadata search, thumbnail picker, `.meta.json` editor

See [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) §4 for the full service architecture.

### Inspector (`zmbc-inspect`)

Multiformat analyzer for `.zmbc` files — frame-size charts, decoded snapshots, CRC verification.

---

## Deployments

| Deployment | Description | Source |
|---|---|---|
| **`lowres.stream`** | Online demoscene capture gallery | This repo (example config in `backend/deploy/`) |
| **Your site** | Fork this repo, configure env vars, drop in your `.zmbc` files | [`docs/DOWNSTREAM.md`](docs/DOWNSTREAM.md) |

This repo is the **platform** — `lowres.stream` is one deployment of it. You can fork this repo, set your own S3 buckets, brand name, and auth provider, and run your own `.zmbc` site. See the [downstream onboarding guide](docs/DOWNSTREAM.md) for details.

---

## Compression

Running 18 demoscene captures through both compression types (`--keyframe-interval 255`):

- **Zstd vs Zlib:** ~25% smaller by weighted average. Gains are largest on high-motion XRGB8888 content. Zstd is the default; use `--mode zlib` for zlib compatibility.
- **Opus vs FLAC:** audio shrinks 72–86% at 128 kbps — transparent quality with lossless video.
- **vs raw DOSBox AVI:** total size drops from 2.1 GB → ~330 MB (zstd + Opus).

All files are lossless — bit-identical to source. Full breakdown: [`docs/COMPRESSION_BENCHMARK.md`](docs/COMPRESSION_BENCHMARK.md).

---

## Crate map

| Crate | Directory | Role |
|---|---|---|
| `zmbc-core` | `crates/zmbc-core` | Container + codec library (also compiles to wasm32) |
| `zmbc-avi` | `crates/zmbc-avi` | In-process AVI demuxer + content zoom detection (native & WASM encoders) |
| `zmbv-decoder` | `crates/zmbv-decoder` | Self-contained ZMBV bitstream decoder (DOSBox captures) |
| `zmbc-encoder` | `crates/zmbc-encoder` | CLI transcoder: `encode` / `info` / `verify` |
| `zmbc-player` | `crates/zmbc-player` | Desktop viewer (`egui`/`eframe`) |
| `zmbc-inspect` | `crates/zmbc-inspect` | Multiformat analyzer for `.zmbc` |
| `zmbc-decoder-wasm` | `crates/zmbc-decoder-wasm` | `wasm-bindgen` browser decoder |
| `zmbc-encoder-wasm` | `crates/zmbc-encoder-wasm` | `wasm-bindgen` browser encoder |
| `zmbc-worker-sheet` | `crates/zmbc-worker-sheet` | Server-side per-GOP thumbnail-sheet encoder (WebP q75 / PNG8) |
| `zmbc-worker` | `crates/zmbc-worker` | Cloudflare Worker: fast-validate uploads + thumbnail sheets + D1 catalog |
| `zmbc-web-platform` | `frontend/zmbc-web-platform` | Browse-and-watch web app (Vite + TypeScript) |
| `zmbc-web-player-shared` | `frontend/zmbc-web-player-shared` | Shared TS decoder/renderer/shaders |
| `zmbc-encode-farm` | `backend/zmbc-encode-farm` | Python FastAPI batch encode pipeline |
| `backend/deploy` | `backend/deploy` | Docker Compose + nginx + Containerfile |

---

## Batch & scripting

| Script | Does |
|---|---|
| `scripts/zmbc-encode.sh` | Batch-encode with GOP/Opus variants in parallel |
| `scripts/zmbc-concat.sh` | Concatenate multi-file captures into one `.zmbc` |
| [`scripts/dev/up.sh`](scripts/dev/up.sh) | Launch the local stack for testing (RustFS S3 + farm + presign relay + web player) |

[`scripts/local/`](scripts/local/) contains development scripts: compression benchmarks, historical benchmark tracking, and GOP data generation.

---

## Docs

| Doc | What's in it |
|---|---|
| [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) | System design, crate graph, pipelines, planned ecosystem |
| [`docs/ROADMAP.md`](docs/ROADMAP.md) | Prioritized open items + audit trail |
| [`docs/FORMAT.md`](docs/FORMAT.md) | Byte-level `.zmbc` container spec |
| [`docs/TESTS.md`](docs/TESTS.md) | Test catalogue |
| [`docs/COMPRESSION_BENCHMARK.md`](docs/COMPRESSION_BENCHMARK.md) | Per-fixture compression data |
| [`docs/KANBAN.md`](docs/KANBAN.md) | Visual kanban board + Gantt chart |
| [`docs/DEPS.md`](docs/DEPS.md) | External dependency reference |
| [`CONTRIBUTING.md`](CONTRIBUTING.md) | Contributor guidelines |

---

## License

MIT or Apache 2.0, at your option.
