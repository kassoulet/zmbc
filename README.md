# ZMBC — Pixel Perfect Video Encoder / Player

[![CI](https://github.com/kassoulet/zmbv/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/kassoulet/zmbv/actions)
[![Rust](https://img.shields.io/badge/MSRV-1.97.0-dea584?logo=rust&logoColor=white)](rust-toolchain.toml)
[![License](https://img.shields.io/badge/license-MIT%2FApache--2.0-blue)](LICENSE-MIT)
[![OpenSSF Scorecard](https://api.securityscorecards.dev/projects/github.com/kassoulet/zmbv/badge)](https://securityscorecards.dev/viewer/?uri=github.com/kassoulet/zmbv)

**A 1:1-pixel playback engine for retro-gaming and demoscene captures.**

> ⚠️ **Early development (pre-1.0).** The wire format (`Version 1`) is WIP
> and gets redefined in place — no backward-compatibility shims. Files
> produced by old builds may silently mis-decode. Pin to a specific commit
> if you rely on stability.

---

## ZMBC Engine

The legacy `ZMBV` codec, natively used by DOSBox, is a brilliant  
approach to lossless retro-gaming capture, but its default output is far from
optimal for archiving or web streaming. 

Raw DOSBox captures are wrapped in an aging `.avi` container, pair massive 
uncompressed `PCM` audio with sub-optimal zlib-3 video compression, 
and frequently suffer from baked-in resolution doubling 
(wasting enormous amounts of data on unnecessarily duplicated pixels).

To solve this, we engineered the `ZMBC` (Zip Motion Block Container) and the
modernized `ZMBZ` codec. `ZMBC` completely discards the bloated `.avi` wrapper in 
favor of a flat-binary, WebAssembly-optimized format that multiplexes 
frame-locked `FLAC` audio and video at the GOP (Group of Pictures) level for 
zero-drift synchronization. Inside, the new `ZMBZ` codec upgrades the video 
payload by replacing `zlib` with continuous `zstd` compression (maintaining 
history across monolithic 500-frame blocks), introducing planar pixel 
separation to isolate spatial noise, and applying adaptive `SUB` pre-filtering
to keyframes—resulting in a smaller, streamable, and 
100% pixel-perfect format.

<!--
The build is small, the browser build is **zero-dependency** (Rust → wasm32
with no Matroska / EBML parser shipped), and a single `ffmpeg` call is the
only external runtime dependency, only for the encoder.
-->

`.zmbc` files are self-describing (pixel format + dimensions + audio 
parameters live the header), the framerate is stored as an **exact rational**
(`num/den`), every GOP block carries an **inline continuous FLAC audio stream**
that matches its exact time window, with per-frame PCM boundaries derived
mathematically from the header's exact rational framerate, and
every frame is verified by a **CRC-32C**. Playback is bit-identical to the
source every time. The web player streams individual GOP blocks over
`Content-Range` (using the footer seek index), so the full file is
never downloaded.

[Format reference `docs/FORMAT.md`](./docs/FORMAT.md) &nbsp;·&nbsp;
Roadmap [`docs/ROADMAP.md`](./docs/ROADMAP.md)</br>
Architecture [`docs/ARCHITECTURE.md`](./docs/ARCHITECTURE.md)

## Existing ZMBV Optimization

`ZMBC` + `ZMBZ` is simplier and smaller, but we also provide a `zmbv-repack.sh` script
to convert existing `ZMBV` files to an optimized format.
`ZMBV` pixel data is recompressed using a brute-force motion-estimation,
zlib at maximum level, and audio converted to `FLAC`. Files are converted 
to `Mastroska` container, AVI is not compatible with `FLAC`.

## What this project is **not** (limitations / non-goals)

- **No chroma subsampling.** Pixels are preserved as-is (`pal8`, packed
 RGB555/RGB565, BGR888, BGRA8888). YUV 4:2:0 / 4:2:2 sources are out of scope.
- **No hardware decode acceleration on the desktop player.** Decoding is
 single-threaded Rust; the renderer is `egui`'s nearest-neighbor texture
 blitter. A pixel-perfect 640x480 capture at 60 fps is fine; a 4K YUV
 source is out of scope. (The web player's WebGL render path IS
 hardware-accelerated — see `zmbc-server` below — but the wasm decoder
 itself is single-threaded.)
- **No real-time live streaming.** `.zmbc` is a self-contained archivable
 format; low-latency segment-streaming like HLS / DASH is not a goal.
- **No motion estimation beyond video block deltas.** The new codec is
 planar + Sub-filtered intra-only with block-grid deltas; no predicted-B
 frames, no optical-flow features. This is a preservation tool, not a
 video codec research project.
- **Up to one audio track per `.zmbc`.** The format carries video + zero
 or one audio stream (FLAC / PCM / Opus). Multi-track audio is not a goal.
 (See §4 Known issues for the open `peek_frame_type` bug that
 affects footer-index reliability on Mode-1 captures today.)
- **No subtitles / chapter markers / metadata beyond the header.** No
 embedded captions, no ID3-style sidecars; the 40-byte header is the
 only metadata, plus the optional FLAC stream-level metadata inside each
 slice.
- **No backward-compatibility shims.** The wire format is `Version 1`,
 WIP, and gets redefined in place. Files produced by old builds may
 silently mis-decode; there is no upgrade path.

(See also the **Known issues** list in §4 below — open items that go
beyond the design's stated non-goals.)

---

## Install & run

### 1. Prerequisites

- **Rust ≥ 1.97.0** (pinned via `rust-toolchain.toml`) — <https://rustup.rs>
- **`ffmpeg` ≥ 4.x** built with the **`zmbv` codec** — <https://ffmpeg.org/download.html>
 ```bash
 ffmpeg -codecs 2>/dev/null | grep -i zmbv # must list "zmbv"
 ```
 FLAC encode / decode is done **in-process** (pure-Rust) — no `flac`
 binary required.

Optional, only for the browser build:

- **`wasm-pack` ≥ 0.12** — `cargo install wasm-pack`
- **Node ≥ 18** — <https://nodejs.org>

### 2. Build

```bash
cargo build --release --workspace
```

This produces:

| Binary | Path |
|---|---|
| `zmbc-encoder` | `target/release/zmbc-encoder` |
| `zmbc-player` | `target/release/zmbc-player` |
| `zmbc-inspect` | `target/release/zmbc-inspect` |
| `zmbc-server` | `.wasm` only (built via `wasm-pack`) |

### 3. Run `info` — the canonical "is my.zmbc valid?" command

The `info` subcommand dumps a `.zmbc`'s full self-describing header, the
frame count it walks, and (with `--footer-details`) the seek index + the
whole-stream CRC-32C for an integrity check.

```bash
cargo run -p zmbc-encoder --release -- info -i demo.zmbc
```

Sample output:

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

> (The line `Magic: ZMBC` is what `info` prints — the on-disk magic
> bytes at offset 0 are `b"ZMBC"`
> §4. The two will line up once the audit lands.)

To get a `.zmbc` to point `info` at, encode any container `ffmpeg` can read
(`mp4`, `mkv`, `avi`, …):

```bash
cargo run -p zmbc-encoder --release -- pack \
 --from-video input.avi \
 -o demo.zmbc \
 -m 0 \
 --keyframe-interval 30
```

(`m 0` = zlib pass-through, fastest; `m 1` = zstd deep re-encode.DOSBox-style `.avi` captures can be re-packed to tighter Matroska via the
`zmbv_repack()` step inlined into `scripts/zmbv-pipeline.sh` — no need to run the
full pipeline.)

Play a `.zmbc`:

```bash
cargo run -p zmbc-player --release -- demo.zmbc
```

(See the `zmbc-player` description below for the full hot-key list.)

---

## The crates

### `zmbc-core`

Shared library at the bottom of the dependency graph. Exposes:

- `.zmbc` container header parsing + writing (`ZmbcHeader` re-exported from
 the implementation struct), with `MAGIC`, `VERSION`, the pixel-format /
 compression / audio enum types.
- GOP block iterator + raw-bytes write path (`ZmbcReader`, `ContainerBlock` / `GopBlock`).
- Random-access reader over the **footer seek index** (`SeekableZmbcReader`)
 — given a target frame, jumps to the nearest prior GOP's keyframe, decodes
 forward, never from frame 0.
- The new planar+zstd **codec** (encoder + decoder). Stateful across a
 stream so delta frames motion-reference the previous one and the zlib/zstd
 inflate state is carried forward per the convention.
- WASM-friendly `wasm` feature on `zstd` so the same library compiles for
 `wasm32-unknown-unknown`.

This is the only crate that has to compile cleanly for every target —
desktop, headless, browser, and future server-side decoder hosts.

### `zmbc-encoder`

CLI transcoder. Subcommands:

- `pack` — ingest a source video + audio and emit a `.zmbc`.
 - `--from-video` runs the full pipeline: `ffprobe` for header fields,
 `ffmpeg... -c:v zmbv` (DOSBox-style legacy envelope) or directly into
 the new planar+zstd codec; per-GOP FLAC streams via in-process encoder.
 - `--input` (advanced) reads a hand-built flat binary of zlib chunk
 payloads.
 - Mode `0` (zlib pass-through) and Mode `1` (zstd deep re-encode).
 - `--keyframe-interval` sets the K-D-K cadence.
 - `--zstd-level N` / `--zlib-level N` override default compression levels.
 - `--audio-codec opus --opus-bitrate N` encodes audio as Opus (default: FLAC).
 - `--report <path>` emits a self-contained HTML report with captures + space breakdown.
- `info` — dump the `.zmbc` header / frame count / footer index / CRC.

### `zmbc-player`

Native desktop viewer (`egui` / `eframe`). 1:1 nearest-neighbor texture
blitter, scratch F1 debug dashboard (`egui` widgets), theme cycle, OSD
codec-stats overlay, A/B frame compare, headless PNG export, optional
first-frame screenshot backdoor. Reads `bpp` / framerate / audio params
from the self-describing header — there is no `bpp` command-line argument.

**Seeking** (slider drag or click) **preserves the playback state**:
if the video was playing before the seek, it keeps playing after. Audio
plays through slider drags uninterrupted — the ring buffer is not cleared
on every intermediate seek call.

**Hot-keys inside the player:**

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
| `Ctrl+↑ / ↓` | volume ±10% (0–100% in 11 presses; auto-enables audio on raise) |
| `M` | mute / unmute audio (separate from volume=0; icon flips to 🔇/🔈/🔊) |
| `O` | toggle OSD codec-stats overlay |
| `B` | toggle A/B side-by-side (current vs. previous frame) |
| `T` | cycle Dark / Light theme |
| `P` | open `Save Frame as PNG` panel |

The control bar also has a **volume slider** (drag to adjust, changes take
effect immediately via lock-free atomic scaling in the audio callback) and
a **scrubber slider** for frame-accurate seeking.

### `zmbc-server`

`wasm-bindgen` bindings for the browser decoder (`target: wasm32-unknown-unknown`).
Exposes a stateful `ZmbcWasmDecoder` that keeps `zmbc-core`'s decoder warm
across calls so each range-requested GOP block decodes without a fullre-init. **Currently the browser shell (`zmbc-web-player-simple/`) still full-file-fetches the `.zmbc`** (`bpp` is hardcoded to 16 in `zmbc-web-player-simple/src/decoder.ts`); the design target is
`Content-Range` trailer → footer index → nearest prior keyframe →
forward-decode, tracked in `` FH.4. The Vite + TypeScript shell in
this repo consumes the produced `.wasm` and renders via WebGL (which is
itself hardware-accelerated at the browser layer). Two web shells are
provided: `zmbc-web-player-simple/` is the original single-file player,
and `zmbc-web-player/` is a richer browse-and-watch experience with a
manifest-driven landing page and deep-linkable playback URLs. The new
player reads `public/manifest.json` (or a deployed `manifest.json`) and
renders each capture as a card; clicking a card opens `#/watch?url=...`.

### `zmbc-inspect`

Multiformat analyzer with three subcommands:

- `zmbc <input.zmbc>` — inspect a modern container (format table, frame
 size over time, decoded snapshots, CRC verification). Defaults to
 **16 snapshots** evenly spaced (`--select spaced`), can be customized
 via `-n/--frames` and `--select largest|spaced`.
- `avi <input.avi>` — inspect a legacy DOSBox/FFmpeg **ZMBV-in-AVI**
 capture: stream chunks through the embedded RIFF reader, decode via
 the recovered stateful ZMBV bitstream decoder, write snapshots with a
 per-block motion-overlay (static / moved / diff / motion-vector).
 Same `-n/--frames` and `--select` flags as the `zmbc` subcommand.
- `compare <modern.zmbc> <legacy.avi> [-o compare.html]` — side-by-side
 HTML report with a diff table at the top and both sides' full reports
 below (default output: `<modern-stem>-<legacy-stem>.compare.html`).
 Supports the same `-n/--frames` and `--select` flags (default: 16, spaced).

For batch processing of legacy captures, the `scripts/zmbv-pipeline.sh`
helper runs the pipeline's built-in repack + standalone inspect on every `.avi` in a directory.

## State of the project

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

---

### Recently landed

- **zlib_level plumbing + batch-script parallelism + Opus + --kf50 GOP variants** (`a9b3731`):
  `--zlib-level`/`--zstd-level` CLI flags now plumbed through every encode
  path (was previously ignored). Fixed dead encoder in `encode_one_gop`.
  `scripts/zmbc-encode.sh` now runs jobs in parallel (`$(nproc)` instead
  of `max_jobs=1`). `--kf50` opt-in flag generates 50-frame GOP variants
  (`stem-m0-kf50.zmbc`). `--audio-codec opus --opus-bitrate N` for Opus
  audio support. Per-GOP audio size breakdown in reports.
- **Encode report V2** (`1afe8fd`): The HTML report generated by
  `pack --report <path>` now shows **up to 10 evenly-spaced
  captures** (always including frame 0 and the last frame),
  a **per-GOP video-bytes bar chart** (inline SVG with hover
  tooltips + dashed mean line) above the detail table, and the
  **complete per-GOP table** (no more "first 50 of N" cap).
  Fully self-contained HTML — opens identically offline.
- **Volume slider + scrubber resize** (`6da0e94`): Scrubber height
  increased from 28→40 px. Volume slider with `Arc<AtomicU32>` shared
  state in the cpal callback for instant changes; fast path skips float
  math at 100%.
- **§6.14 volume UX polish — Ctrl+↑/↓ + OSD readout + 3-state icon**:
  `Ctrl+↑` / `Ctrl+↓` bumps volume by ±10% (auto-enables audio),
  `PlayerApp::adjust_volume(delta)` helper threads through the
  cpal-callback atomic. OSD `audio=` line gained `vol={NN}% {suffix}`
  where `{suffix}` is `(M)` (muted) / `(zero)` (on-but-silent) / empty.
  Audio toolbar button promoted to 3-state icon (🔇 / 🔈 dim-grey /
  🔊) via `egui::RichText` color, replacing the binary mute-only state.
- **§6.12 AudioEngine doc-comment drift**: "ring buffer bounded to
  ~2 seconds" corrected to "~10 seconds" (matches
  `buffer_cap = final_rate × channels × 10` from `init_audio_output`).
- **§4.2 closed via §3.3 e2e work**: The "compare decoded output
  against reference files frame-by-frame" check was originally grouped
  under "hardware-blocked" pre-§3.3 — lifted in audit 2026-07-14 once
  the existing `e2e_lossless_round_trip.rs` matrix was confirmed to
  satisfy this in software (13 fixtures × 2 modes × 5+ pixel formats).
  §4.1 (visual tearing/timing) remains the genuinely hardware-blocked
  remaining check.
- **All six FABLE audio defects closed**: Device-rate fallback
  (`bbb730f`), PTS-based frame clock (`0fb3fbd`), stateful resampler
  (`6189734`), speed/seek audio clear + time-stretch (`4319a66`),
  PCM-path channels fix (`c00ea91`). FABLE.md removed — all resolved.
- **PTS-based frame clock** (`0fb3fbd`): Replaced `reset-to-now` clock
  with a PTS-based clock (`playback_start` + `pts`) that catches up
  naturally when decode latency falls behind — no chronic underruns.
- **O.9b GOP-block consolidation** (`fde2ad7`): One `GopBlock` per GOP
  with inline continuous FLAC audio stream per GOP.
- **Streaming-only encode path**: `pack --from-video` processes one GOP
  at a time via `ffmpeg` pipe — peak RSS bounded to one GOP.

### Known issues (open)

See [`docs/ROADMAP.md`](./docs/ROADMAP.md) for the full prioritised list.
Key open items:

- **§6.10** Split large `main.rs` files (zmbc-encoder >6,000 lines)
- **§6.11** Deduplicate web player `decoder.ts` (near-identical copies)
- **§6.13** Structured logging (211 `eprintln!` sites — deferred)
- **§4.1** Tearing/timing visual check (Phase 1.5) — blocked on hardware
- **§5.x** Cloudflare Pages + R2 deployment (Phase 3.3) — blocked on accounts

### External-blocked

- **Phase 1.5** tearing/timing validation — needs hardware + fixtures.
- **Phase 3.3** Cloudflare deployment — needs accounts / domain / R2.
