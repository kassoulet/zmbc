# ZMBC Video Platform — Archive, serve, and play pixel-perfect captures

[![CI](https://github.com/kassoulet/zmbv/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/kassoulet/zmbv/actions)
[![Rust](https://img.shields.io/badge/MSRV-1.97.0-dea584?logo=rust&logoColor=white)](rust-toolchain.toml)
[![License](https://img.shields.io/badge/license-MIT%2FApache--2.0-blue)](LICENSE-MIT)

> **⚠️ Pre-1.0.** The wire format is still evolving in place. No backward-compatibility shims.
> Pin to a commit if you need stability.

**A complete toolkit for encoding, serving, and playing `.zmbc` video files — lossless, streamable, and 5× smaller than raw DOSBox/Amiga captures.** This repo provides the platform: the container format, the codec, the encoder CLI, a desktop player, and a browser-based streaming web app. Everything you need to build your own `.zmbc` archive and viewing site.

[`zmbc.stream`](https://zmbc.stream) is an example deployment of this platform — an online gallery of demoscene captures. The platform is designed so you can stand up your own instance with different branding, S3 buckets, and content.

---

## What it does

Take any DOSBox capture (ZMBV-in-AVI with uncompressed PCM audio) —

```bash
zmbc-encoder pack --from-video capture.avi -o archive.zmbc
```

— and get a single `.zmbc` file that is:

| | Raw `.avi` | `.zmbc` (zstd + Opus) |
|---|---|---|
| Size | 2.1 GB | ~330 MB |
| Video | zlib-3 (stateful) | zstd-19 (planar + SUB pre-filter) |
| Audio | uncompressed PCM | Opus 160 kbps |
| Container | AVI (per-frame idx1 index) | GOP-atomic + footer seek index |
| Integrity | none | CRC-32C per GOP + whole-stream CRC |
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

ZMBC was designed to be the simplest possible container that can be decoded in a browser with zero server-side infrastructure:

- **No existing container** is simple enough for lightweight, zero-dependency Wasm decode.
- **Multi-file, multi-resolution** — a single `.zmbc` can hold multiple captures at different resolutions, concatenated into one archive via `--multi-res`.
- **Streamable & Seekable** — per-GOP footer seek index lets a browser fetch exactly one GOP at a time via `Content-Range`. No full download.
- **Self-describing** — the 36-byte header carries everything a decoder needs (resolution, framerate, audio config). No out-of-band metadata.
- **Parallelized Encoding** — multiple GOP blocks are encoded in parallel.

Full rationale in [`docs/FORMAT.md`](docs/FORMAT.md).

---

## Quick start

```bash
# 1. Encode (zstd compression, default)
zmbc-encoder pack --from-video demo.avi -o demo.zmbc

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
zmbc-encoder pack --from-video video.avi -o output.zmbc [FLAGS]
```

| Flag | Effect |
|---|---|
| `--audio-codec opus --opus-bitrate 160` | Opus audio (default: FLAC) |
| `--keyframe-interval 256` | GOP size (default: 256) |
| `--report report.html` | Self-contained HTML report with per-GOP stats |
| `--multi-res` | Keep each input's native resolution per GOP |
| `--loose-concat` | Coerce mismatched inputs to common spec |
| `--mode zlib` | Opt into zlib for compatibility (default: zstd) |

Also: `info -i file.zmbc` (dump header + frame count) and `verify -i file.zmbc` (CRC + decode walk).

### Desktop player (`zmbc-player`)

Nearest-neighbor rendering, keyboard-driven. Reads everything from the self-describing header — no CLI args for `bpp` or `framerate`.

`Space` play/pause · `←→` step frame · `PgUp/Dn` ±10 · `1-4` speed · `C` CRT platform · `X` CRT details · `Z` CRT destruction · `V` CRT settings · `F1` debug dashboard · `Ctrl+D` stats-for-nerds · `Ctrl+↑↓` volume

### Web player

`zmbc-web-player/` — a Vite + TypeScript browser shell that streams `.zmbc` files over HTTP `Content-Range` (trailer → index → keyframe → forward decode). No full download. Includes:

- **Browse grid** — reads `manifest.json` / `catalog.json` from a media server
- **Watch page** — WASM decoder + WebGL renderer, range-request streaming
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
| **`zmbc.stream`** | Online demoscene capture gallery | This repo (example config in `deploy/`) |
| **Your site** | Fork this repo, configure env vars, drop in your `.zmbc` files | Downstream guide (coming soon — scope 4) |

This repo is the **platform** — `zmbc.stream` is one deployment of it. You can fork this repo, set your own S3 buckets, brand name, and auth provider, and run your own `.zmbc` site. See the downstream onboarding guide (coming soon) for details.

---

## Compression

Running 18 demoscene captures through both compression types (`--keyframe-interval 256`):

- **Zstd vs Zlib:** ~25% smaller by weighted average. Gains are largest on high-motion XRGB8888 content. Zstd is the default; use `--mode zlib` for zlib compatibility.
- **Opus vs FLAC:** audio shrinks 72–86% at 160 kbps — transparent quality with lossless video.
- **vs raw DOSBox AVI:** total size drops from 2.1 GB → ~330 MB (zstd + Opus).

All files are lossless — bit-identical to source. Full breakdown: [`docs/COMPRESSION_BENCHMARK.md`](docs/COMPRESSION_BENCHMARK.md).

---

## Crate map

| Crate | Role |
|---|---|
| `zmbc-core` | Container + codec library (also compiles to wasm32) |
| `zmbc-encoder` | CLI transcoder: `pack` / `info` / `verify` |
| `zmbc-player` | Desktop viewer (`egui`/`eframe`) |
| `zmbc-inspect` | Multiformat analyzer for `.zmbc` |
| `zmbc-decoder-wasm` | `wasm-bindgen` browser decoder |
| `zmbc-encoder-wasm` | `wasm-bindgen` browser encoder |
| `zmbc-web-player` | Browse-and-watch web app (Vite + TypeScript) |
| `zmbc-web-player-shared` | Shared TS decoder/renderer/shaders |
| `zmbc-encode-farm` | Python FastAPI batch encode pipeline |

---

## Batch & scripting

| Script | Does |
|---|---|
| `scripts/zmbc-encode.sh` | Batch-encode with GOP/Opus variants in parallel |
| `scripts/zmbc-concat.sh` | Concatenate multi-file captures into one `.zmbc` |
| `scripts/local/up.sh` | Launch local dev infra (RustFS S3 + farm + web player) |

[`scripts/local/`](scripts/local/) contains development scripts: local infra, compression benchmarks, historical benchmark tracking, and GOP data generation.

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
