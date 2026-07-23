# ZMBC — Pixel-Perfect Video Encoder / Player

[![CI](https://github.com/kassoulet/zmbv/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/kassoulet/zmbv/actions)
[![Rust](https://img.shields.io/badge/MSRV-1.97.0-dea584?logo=rust&logoColor=white)](rust-toolchain.toml)
[![License](https://img.shields.io/badge/license-MIT%2FApache--2.0-blue)](LICENSE-MIT)
[![OpenSSF Scorecard](https://api.securityscorecards.dev/projects/github.com/kassoulet/zmbv/badge)](https://securityscorecards.dev/viewer/?uri=github.com/kassoulet/zmbv)

**A 1:1-pixel playback engine for retro-gaming and demoscene captures.**

> ⚠️ **Early development (pre-1.0).** The wire format (`Version 1`) is WIP
> and gets redefined in place — no backward-compatibility shims. Files
> produced by old builds may silently mis-decode. Pin to a specific commit
> if you rely on stability.

<p align="center">
  <img src="docs/assets/hero.png" alt="Pixel-perfect frame decoded from a .zmbc demoscene capture" width="768">
</p>


`ZMBC` is ~5x smaller than a DOSbox .avi, streamable, and still **100% pixel-perfect**.


> The legacy `ZMBV` codec, natively used by DOSBox, is a brilliant approach
> to lossless retro-gaming capture — but its default output is far from
> optimal for archiving or web streaming: an aging `.avi` wrapper, massive
> uncompressed PCM audio, sub-optimal zlib-3 video compression, and
> frequently baked-in resolution doubling. 
> And that's ok, it's meant for real-time encoding, not archiving.


`ZMBC` (Zip Motion Block Container) replaces the `.avi` wrapper with a
simple container format that multiplexes frame-locked audio
and video at the GOP (Group of Pictures) level, and the modernized `ZMBZ`
codec, uses the same motion-detection and xor-diff of `ZMBV`, and upgrades 
the video payload with:
- `zstd` compression, to have better size or speed, at your choice,
- planar pixel separation, and
  adaptive `SUB` pre-filtering, to reduce keyframes size.


## Highlights

- **Self-describing** — pixel format, dimensions, and audio parameters
  live in the 40-byte header; nothing is passed out-of-band.
- **Exact rational framerate** — `num/den` (e.g. `5012/100` for
  50.12 Hz), never a rounded decimal, so timing drift is provably zero.
- **Lockstep audio** — one continuous FLAC (or Opus) stream inline in
  each GOP block, with per-frame PCM boundaries derived mathematically
  from the rational framerate. Opus is optional (`--audio-codec opus`)
  and compresses to between a third and half of FLAC's file size with
  transparent-quality encoding at 160 kbps.
- **Integrity-checked** — a CRC-32C per GOP plus a whole-stream CRC-32C
  in the footer trailer.
- **Streamable / Seekeable** — a footer seek index lets the browser fetch exactly
  one GOP per `Content-Range` request.
- **Bit-identical playback** — decode output matches the source pixels,
  every frame, every time.
- **Parallelized Encoding** — multiple GOP blocks are encoded in parallel.


Why a custom container? Three reasons: **lossless** (every pixel bit-identical to source),
**way smaller** (zstd + pre-filter + Opus ≈ 6× smaller than raw AVI), and
**streamable** (per-GOP index lets a browser range-request one GOP at a time).
Full argument in [`docs/FORMAT.md`](./docs/FORMAT.md).

#### Compression benchmarks

Full per-fixture data, tables and a Mermaid chart are in
[`docs/COMPRESSION_BENCHMARK.md`](./docs/COMPRESSION_BENCHMARK.md).
The following conclusions come from running 18 legacy demoscene and DOS
captures through both encoding modes at `--keyframe-interval 256`.
All files are lossless — bit-identical to the source.

> **ZMBV vs. ZMBZ:** the legacy `ZMBV` codec (DOSBox) used a stateful
> zlib decoder inside an `.avi` container. The modern `ZMBZ` codec
> keeps zlib as an option (via `--mode zlib`, the closest proxy for the legacy
> codec's compression) alongside zstd (the default). All `.zmbc` files in
> this benchmark use the `ZMBZ` codec.

**Zstd vs. zlib (video codec)** — zstd produces files ~25%
smaller than zlib by weighted average (617 → 464 MiB across
all 18 captures). The most dramatic gains are on high-motion XRGB8888
captures where zstd's dictionary-based compression and the `SUB` planar
pre-filter have the most data to exploit (drift_002: −93 %, drift_001:
−85 %). Pal8 captures with large flat colour regions (1337, andropolis)
see smaller gains (~14–17 %) because zlib already compresses them
efficiently.

**FLAC vs. Opus (audio codec)** — switching from FLAC to Opus at 160 kbps
reduces the audio payload by 72–86 %, translating to significant total
file-size savings on audio-heavy captures where the audio track dominates
(e.g. 1337: 96 MB FLAC → 25 MB Opus, −74 %). Video payload is identical
between the two variants (both use zstd).

**RAW ZMBV-in-AVI vs. repack (legacy pipeline)** — the
`scripts/zmbv-repack.sh` helper converts the original DOSBox ZMBV-in-AVI
captures into Matroska+FLAC containers with max-level zlib re-compression.
Total size drops from 2.1 GB to 769 MB (−64 %), driven by the largest
captures (xtal_004: 495 → 67 MiB, dope_003: 452 → 89 MiB). 
The repack is a convenience for standard-tool compatibility; 
the `.zmbc` pipeline is the recommended path.

**Key takeaways:**

- **Zstd is the recommended default.** Weighted average 25 %
  space saving over zlib with nearly identical decode speed and memory
  footprint.
- **Opus is worth it when audio dominates.** FLAC is the default for
  archival integrity; `--audio-codec opus --opus-bitrate 160` cuts audio
  to a quarter for transparent-quality speech/music alongside
  lossless video.
- **Savings vary by content.** High-motion XRGB8888 captures see the
  biggest mode-1 gains; Pal8 captures with large flat colour regions
  benefit less because zlib already compresses them efficiently.

## Goals & non-goals

**Goals:**

- **Pixel-perfect preservation** of legacy low-resolution captures —
  MS-DOS modes, Amiga playfields, arcade layouts (`pal8`, RGB555,
  RGB565, BGR888, BGRA8888).
- **Native hardware timing** reconstructed from the exact rational
  framerate — 50.12 Hz plays at 50.12 Hz.
- **Serverless browser streaming** — static `.zmbc` files + range
  requests; no transcoding backend.
- **One file per capture** — multi-file DOSBox recordings (multi-part
  `.avi` segments, possibly at different resolutions) concatenate at
  encode time into a single `.zmbc`. Per-GOP dimensions (§6.34) carry
  mid-stream resolution switches; the streaming encoder validates
  shared framerate + pixel format + audio params per
  `validate_concat_inputs` (ROADMAP §6.32). Two opt-in flags relax
  the strict mode: `--loose-concat` re-encodes mismatched inputs to
  the first input's spec (lossy: frame drops/dups, audio resampling);
  `--multi-res` keeps each input's native resolution in its own GOP
  (header stores the max, each GOP carries its own
  `gop_width`/`gop_height`). The user-facing helper
  `scripts/zmbc-concat.sh` runs the probe + sub-batching + emit cycle
  on `avi-repack/<family>*.mkv`, grouping inputs strictly by the
  equality spec and producing one `*-concat.zmbc` per ≥2 sub-batch
  into `avi-zmbc/` (automatically picked up by
  `scripts/zmbc-encode.sh verify`).

**Non-goals:**

- No chroma subsampling — YUV 4:2:0 / 4:2:2 sources are out of scope.
- No hardware decode acceleration on the desktop player (the web
  player's WebGL render path is GPU-accelerated, the wasm decoder is not).
- No real-time live streaming (HLS / DASH) — `.zmbc` is an archival format.
- No predicted-B frames or motion-research features — this is a
  preservation tool, not a codec playground.
- At most one audio track (FLAC / PCM / Opus); no subtitles, chapters,
  or metadata beyond the header.
- No backward-compatibility shims while the format is pre-1.0.

The full DO / DO-NOT table lives in
[`docs/ARCHITECTURE.md`](./docs/ARCHITECTURE.md) §1.

## Quick start

### Prerequisites

- **Rust ≥ 1.97.0** (pinned via [`rust-toolchain.toml`](rust-toolchain.toml)) — <https://rustup.rs>
- **`ffmpeg` ≥ 4.x** built with the **`zmbv` codec** — used for source
  ingest (and Opus encode); FLAC is done in-process, no `flac` binary
  needed:

  ```bash
  ffmpeg -codecs 2>/dev/null | grep -i zmbv   # must list "zmbv"
  ```

- Optional, web player only: **`wasm-pack` ≥ 0.12** and **Node ≥ 18**.

### Build

```bash
cargo build --release --workspace
```

| Binary | Path |
|---|---|
| `zmbc-encoder` | `target/release/zmbc-encoder` |
| `zmbc-player` | `target/release/zmbc-player` |
| `zmbc-inspect` | `target/release/zmbc-inspect` |
| `zmbc-decoder-wasm` | `.wasm` only (built via `wasm-pack`) |

### Encode & play

Encode any container `ffmpeg` can read (`mp4`, `mkv`, `avi`, …):

```bash
zmbc-encoder pack --from-video input.avi -o demo.zmbc
```

Play it:

```bash
zmbc-player demo.zmbc
```

Check it:

```bash
zmbc-encoder info -i demo.zmbc
```

## Usage

### `zmbc-encoder` — transcoder CLI

Subcommands:

- **`pack`** — ingest a source video + audio and emit a `.zmbc`.
  - `--from-video` runs the full pipeline: `ffprobe` for header fields,
    `ffmpeg` for decode, per-GOP FLAC streams via the in-process encoder.
    Streaming: one GOP in memory at a time, no OOM on long captures.
  - `--input` (advanced) reads a hand-built flat binary of zlib chunk
    payloads.
    - `--mode zlib` (zlib legacy) for compatibility; default is zstd (recommended). Zstd compresses
    ~25% better than zlib at the cost of ~2.2× longer encode time; decode
    speed and memory are nearly identical between the two.
  - `--keyframe-interval N` sets the GOP size.
  - `--zstd-level N` / `--zlib-level N` override compression levels.
  - `--loose-concat` (multi-input only) relaxes the strict
    uniformity check — mismatched inputs are re-encoded to the first
    input's spec (pix_fmt, resolution, framerate, audio). Lossy: frame
    drops/dups on framerate mismatch, audio resampling, scale
    artefacts.
  - `--multi-res` (multi-input only) keeps each input's native
    resolution — the header stores `max(widths)/max(heights)`, each
    GOP carries its own `gop_width`/`gop_height`. Can combine with
    `--loose-concat`.
  - `--audio-codec opus --opus-bitrate N` encodes audio as Opus
    (default: FLAC). Opus reduces audio size to between a third and half of
    FLAC — useful when total file size is dominated by audio (see
    the per-GOP breakdown in `--report`).
  - `--report <path>` emits a self-contained HTML report with captures
    and a per-GOP space breakdown.
- **`info`** — dump the self-describing header, frame count, and (with
  `--footer-details`) the seek index + whole-stream CRC-32C.
- **`verify`** — walk the whole file, checking every GOP CRC and
  decoding every frame.

Sample `info` output:

```
Magic: ZMBC
Version: 1
Resolution: 320x200
Pixel Format: XRGB8888 (0x20, 32 bpp)
Framerate: 5012/100 (50.1200 Hz, exact rational)
Compression: Zlib (0x00)
Audio: FLAC — 2 ch, 44100 Hz, 16 bit
Flags: 0x01 (footer index present)
Frame Count: 1234
Frames seen: 1234
```

### `zmbc-player` — desktop viewer

Native `egui`/`eframe` player with 1:1 nearest-neighbor rendering.
Everything is read from the self-describing header — there are no
`bpp`/framerate arguments. Seeking preserves the playback state, and
audio plays through scrubber drags uninterrupted.

| Key | Action |
|---|---|
| `Space` | play / pause |
| `←` / `→` | step −1 / +1 frame |
| `PgUp` / `PgDn` or `Shift+←/→` | step ±10 frames |
| `Home` / `End` | jump to first / last frame |
| `1` / `2` / `3` / `4` | playback speed 0.5× / 1× / 2× / 4× |
| `L` | toggle loop |
| `F` / `F11` | toggle fullscreen |
| `F1` | toggle debug dashboard |
| `Ctrl+↑ / ↓` | volume ±10% (auto-enables audio on raise) |
| `M` | mute / unmute (separate from volume = 0) |
| `O` | toggle OSD codec-stats overlay |
| `B` | toggle A/B side-by-side (current vs. previous frame) |
| `T` | cycle Dark / Light theme |
| `P` | open `Save Frame as PNG` panel |

The control bar adds a volume slider (lock-free atomic scaling in the
audio callback) and a frame-accurate scrubber.

### `zmbc-inspect` — multiformat analyzer

- **`zmbc <input.zmbc>`** — inspect a modern container: format table,
  frame-size-over-time chart, decoded snapshots, CRC verification.
- **`avi <input.avi>`** — inspect a legacy DOSBox **ZMBV-in-AVI**
  capture via the embedded RIFF reader and the recovered stateful ZMBV
  decoder, with per-block motion overlays.
- **`compare <modern.zmbc> <legacy.avi>`** — side-by-side HTML report.

All three take `-n/--frames` and `--select largest|spaced`
(default: 16 snapshots, evenly spaced).

### Web players

`zmbc-decoder-wasm` compiles the decoder to `wasm32-unknown-unknown` via
`wasm-bindgen`, exposing a stateful `ZmbcWasmDecoder` that stays warm
across range-requested GOP decodes. Both browser shells stream `.zmbc`
files over `Content-Range` — trailer → footer index → nearest prior
keyframe → forward decode — so the full file is never downloaded:

- **`zmbc-web-player/`** — browse-and-watch experience: a
  `manifest.json`-driven landing page renders each capture as a card;
  clicking opens a deep-linkable `#/watch?url=...` player.
- **`zmbc-web-player/`** — the minimal single-file player.
- **`zmbc-web-player-shared/`** — the shared TypeScript decoder /
  renderer / shaders library both shells consume (all format fields,
  including bpp, are derived from the `.zmbc` header).

### Scripts

For existing `ZMBV` files there is also a repack path: `ZMBC` + `ZMBZ`
is simpler and smaller, but `scripts/zmbv-repack.sh` converts a legacy
capture in place — pixel data recompressed with brute-force motion
estimation and maximum-level zlib, audio converted to FLAC, wrapped in
Matroska (AVI cannot carry FLAC).

| Script | Purpose |
|---|---|
| `scripts/zmbv-import.sh` | Batch inspect + repack every legacy `.avi` in a directory |
| `scripts/zmbv-repack.sh` | Repack one DOSBox ZMBV+PCM `.avi` → optimized ZMBV+FLAC `.mkv` |
| `scripts/zmbc-encode.sh` | Batch-encode to `.zmbc` in both modes, parallel, with GOP/Opus variants |
| `scripts/zmbc-concat.sh` | FFprobe-based sub-batching helper — emits `avi-zmbc/<family>-concat[—opusN].zmbc` per `—from-video` ≥2 sub-batch (the multi-input concat code path). Pairs with `./scripts/zmbc-encode.sh verify` for the CRC/decode walk. |

[`scripts/local/`](scripts/local/) contains personal/development scripts: compression benchmarks (`zmbv-benchmark.sh`), historical benchmark tracking, and GOP data generation. These depend on local capture directories and aren't needed to use the project.

## Workspace

| Crate / package | What it is |
|---|---|
| `zmbc-core` | Container + `ZMBZ` codec library; compiles for every target incl. `wasm32` |
| `zmbc-encoder` | CLI transcoder: `pack` / `info` / `verify` |
| `zmbc-player` | Desktop player (`egui`/`eframe`) |
| `zmbc-inspect` | Analyzer for `.zmbc` and legacy ZMBV-in-AVI |
| `zmbc-decoder-wasm` | `wasm-bindgen` browser decoder bindings |
| `zmbc-web-player` | Browse-and-watch web shell (Vite + TypeScript) |
| `zmbc-web-player` | Minimal web shell |
| `zmbc-web-player-shared` | Shared TS decoder/renderer library |

## Documentation

| Document | Contents |
|---|---|
| [`docs/FORMAT.md`](./docs/FORMAT.md) | Byte-level `.zmbc` spec + why a custom container |
| [`docs/ARCHITECTURE.md`](./docs/ARCHITECTURE.md) | System design, crate graph, pipelines |
| [`docs/ROADMAP.md`](./docs/ROADMAP.md) | Prioritized open items + audit trail |
| [`docs/TESTS.md`](./docs/TESTS.md) | Test catalogue and how to run it |
| [`docs/COMPRESSION_BENCHMARK.md`](./docs/COMPRESSION_BENCHMARK.md) | kf256 compression benchmarks (zstd vs. zlib, FLAC vs. Opus, raw vs. repack) |
| [`CHANGELOG.md`](./CHANGELOG.md) | Notable changes per release |
| [`VERSIONING.md`](./VERSIONING.md) | SemVer policy, crate vs. wire-format versions |
| [`SECURITY.md`](./SECURITY.md) | Vulnerability disclosure policy |

## Status

Pre-1.0: the desktop and web players are functional, with range-request
streaming, seeking, and FLAC/Opus audio; the wire format (`Version 1`)
is still evolving in place. See [`CHANGELOG.md`](./CHANGELOG.md) for
what has landed and [`docs/ROADMAP.md`](./docs/ROADMAP.md) for
prioritized open and blocked items.

## License

Licensed under either of:

- **MIT** ([LICENSE-MIT](LICENSE-MIT))
- **Apache 2.0** ([LICENSE-APACHE](LICENSE-APACHE))

at your option.

## Contributing

Contributions are welcome! See [CONTRIBUTING.md](CONTRIBUTING.md) for
our guidelines. By contributing, you agree to license your work under
the same dual MIT/Apache 2.0 terms.

## Security

If you discover a security vulnerability, please report it privately via
a [GitHub Security Advisory](https://github.com/kassoulet/zmbv/security/advisories/new) —
do **not** file a public issue. See [SECURITY.md](SECURITY.md) for details.
