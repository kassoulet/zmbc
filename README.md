# ZMBC — Archive DOSBox captures at a fraction of the size

[![CI](https://github.com/kassoulet/zmbv/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/kassoulet/zmbv/actions)
[![Rust](https://img.shields.io/badge/MSRV-1.97.0-dea584?logo=rust&logoColor=white)](rust-toolchain.toml)
[![License](https://img.shields.io/badge/license-MIT%2FApache--2.0-blue)](LICENSE-MIT)

**A custom video container and codec for archiving DOSBox, Amiga, and arcade captures — 5× smaller than raw `.avi`, streamable from a browser, and provably pixel-perfect every frame.**

<p align="center">
  <img src="docs/assets/hero.png" alt="Pixel-perfect frame decoded from a .zmbc demoscene capture" width="768">
</p>

> ⚠️ **Pre-1.0.** The wire format is still evolving in place. No backward-compatibility shims.
> Pin to a commit if you need stability.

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

## Why a new codec?

ZMBZ is:

- Still **Lossless** — every pixel is bit-identical to the source. Every frame. No chroma subsampling, no rounding.
- Way **Smaller** — zstd + planar pre-filter + Opus audio cuts a 2.1 GB raw DOSBox `.avi` to ~330 MB (6×).

## Why a new container?

The goal was to create a web streaming platform. We created ZMBC because:

- No existing container is simple enough for lightweight, zero-dependency Wasm.
- **Multi-file, multi-resolution** — a single `.zmbc` can hold multiple DOSBox captures at different resolutions, concatenated into one archive via `--multi-res`.
- **Streamable & Seekable** — per-GOP footer seek index lets a browser fetch exactly one GOP at a time via `Content-Range`. No full download.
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
Compression: Zlib (0x00)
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
| `--mode zlib` | Opt into zlib (legacy) for compatibility; default is zstd (recommended, ~25% smaller) |
| `--audio-codec opus --opus-bitrate 160` | Opus audio (default: FLAC) |
| `--keyframe-interval 256` | GOP size (default: 256) |
| `--report report.html` | Self-contained HTML report with per-GOP stats |
| `--multi-res` | Keep each input's native resolution per GOP |
| `--loose-concat` | Coerce mismatched inputs to common spec |

Also: `info -i file.zmbc` (dump header + frame count) and `verify -i file.zmbc` (CRC + decode walk).

### Player (`zmbc-player`)

Nearest-neighbor rendering, keyboard-driven. Reads everything from the self-describing header — no CLI args for bpp or framerate.

`Space` play/pause · `←→` step frame · `PgUp/Dn` ±10 · `1-4` speed · `C` CRT platform · `X` CRT details · `Z` CRT destruction · `V` CRT settings · `F1` debug dashboard · `Ctrl+D` stats-for-nerds · `Ctrl+↑↓` volume

### Web player

`zmbc-web-player/` — a Vite + TypeScript browser shell. Streams `.zmbc` files over `Content-Range` (trailer → index → keyframe → forward decode). No full download. `manifest.json`-driven landing page with deep-linkable playback URLs.

### Inspector (`zmbc-inspect`)

Multiformat analyzer for both modern `.zmbc` and legacy DOSBox `.avi` files — frame-size charts, decoded snapshots, CRC verification, side-by-side comparison reports.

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
| `zmbc-inspect` | Multiformat analyzer for `.zmbc` and legacy `.avi` |
| `zmbc-decoder-wasm` | `wasm-bindgen` browser decoder |
| `zmbc-web-player` | Browse-and-watch web app (Vite + TypeScript) |
| `zmbc-web-player-shared` | Shared TS decoder/renderer/shaders |

---

## Batch & scripting

| Script | Does |
|---|---|
| `scripts/zmbc-encode.sh` | Batch-encode with GOP/Opus variants in parallel |
| `scripts/zmbc-concat.sh` | Concatenate multi-file captures into one `.zmbc` |
| `scripts/zmbv-repack.sh` | Repack legacy DOSBox `.avi` → optimized `.mkv` |

[`scripts/local/`](scripts/local/) contains personal/development scripts: compression benchmarks, historical benchmark tracking, and GOP data generation. These depend on local capture directories and aren't needed to use the project.

---

## Docs

| Doc | What's in it |
|---|---|
| [`docs/FORMAT.md`](docs/FORMAT.md) | Byte-level `.zmbc` spec |
| [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) | System design, crate graph, pipelines |
| [`docs/ROADMAP.md`](docs/ROADMAP.md) | Prioritized open items + audit trail |
| [`docs/TESTS.md`](docs/TESTS.md) | Test catalogue |
| [`docs/COMPRESSION_BENCHMARK.md`](docs/COMPRESSION_BENCHMARK.md) | Per-fixture compression data |
| [`CONTRIBUTING.md`](CONTRIBUTING.md) | Contributor guidelines |

---

## License

MIT or Apache 2.0, at your option.
