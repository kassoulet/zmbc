# ZMBC - Pixel Perfect Video Encoder / Player

[![CI](https://github.com/kassoulet/zmbv/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/kassoulet/zmbv/actions)
[![Rust](https://img.shields.io/badge/Rust-1.97.0-dea584?logo=rust&logoColor=white)](rust-toolchain.toml)

**A 1:1-pixel playback engine for retro-gaming and demoscene captures.**

---

## ZMBC Engine

The legacy `ZMBV` codec, natively used by DOSBox, is a brilliant mathematical 
approach to lossless retro-gaming capture, but its default output is far from
optimal for modern archiving or web streaming. 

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
Roadmap ``

## ZMBV Optimization

`ZMBC` + `ZMBZ` is simplier and smaller, but we also provide a `zmbv-repack.sh` script
to convert existing `ZMBV` files to an optimized format.
`ZMBV` pixel data is recompressed using a brute-force motion-estimation,
zlib at maximum level, and audio converted to `FLAC`. Files are converted 
to `Mastroska` container, AVI is not compatible with `FLAC`.


### What this project is **not** (limitations / non-goals)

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
 embedded captions, no ID3-style sidecars; the 32-byte header is the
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

- **Rust ≥ 1.74** (edition 2021) — <https://rustup.rs>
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
> bytes at offset 0 are still `b"ZMBZ"` pending the rename audit in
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

### `zmbv-core`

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
| `M` | mute / unmute audio |
| `O` | toggle OSD codec-stats overlay |
| `B` | toggle A/B side-by-side (current vs. previous frame) |
| `T` | cycle Dark / Light theme |
| `P` | open `Save Frame as PNG` panel |
| `PgUp` / `PgDn` or `Shift+←/→` | step ±10 frames |
| `ZMBC_PLAYER_SCREENSHOT=1` env var | write the first frame as a PNG and exit (no egui launch) |

### `zmbc-server`

`wasm-bindgen` bindings for the browser decoder (`target: wasm32-unknown-unknown`).
Exposes a stateful `ZmbcWasmDecoder` that keeps `zmbv-core`'s decoder warm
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

---

## State of the experimental project

The spec marks all three phases ✓, but reality has live items. This section
reflects the **actual** state of the tree.

### Recently landed

- `7d15fc5` — **Consistent audio.clear() on retreat**: Applied the same
 conditional `!self.playing` guard to `retreat()` that was already in
 `seek_to()`, for defensive consistency.
- `5dbeb2b` — **Seeking no longer pauses or kills audio**: Removed
 `self.playing = false` from `seek_to()` so dragging the slider keeps
 playback going. Made `audio.clear()` conditional on `!self.playing` so
 the audio ring buffer isn't starved on every intermediate seek call.
- `4df2e13` — **Default GOP size changed to 500 frames**: The default
 keyframe interval is now a fixed 500 frames (1 keyframe + 499 deltas)
 regardless of framerate, instead of the variable `round(10 × fps)`.
- `7d64cb1` — **`-n/--frames` and `--select` flags on compare**: The
 `zmbc-inspect compare` subcommand now accepts `-n N` and `--select
 largest|spaced`, matching the Zmbc and Avi subcommands.
- `0ce5b4c` — **Default snapshots 5→16, selection `largest`→`spaced`**:
 `zmbc-inspect` now produces 16 snapshots by default, evenly spaced
 across the video duration rather than picking from identically-sized
 delta frames.
- `fde2ad7` — **O.9b GOP-block consolidation**: wire format collapses to
 one `GopBlock` per GOP (27-byte lead-in), audio consolidated into one
 continuous FLAC stream per GOP, `DeltaFrameBlock` removed. Encoder/writer
 side complete; reader migrated to `read_container_block` dispatch.
 Clippy-clean, all 218 tests passing.
- `6935de3` — `zmbc-inspect` resurrected as a multiformat binary
 (`.zmbc` + ZMBV-in-AVI + `compare` subcommand); recovered the AVI/ZMBV
 decoders that had been deleted in the `zmbv-* → zmbc-*` rename.
- `2abb061` — `zmbc-player` hot-keys (M / O / B / T / P), ±10
 page-step, headless `ZMBC_PLAYER_SCREENSHOT=1` backdoor for first-frame
 PNG export without launching egui.

### Known issues (open)

- **[CRITICAL]** **`zmbc-encoder` memory explosion** — `pack --from-video`
 currently loads the **entire decoded video** into RAM before writing a
 single frame. A 30-minute capture needs ~30 GB RSS. Tracked in
 `` as the #1 priority. The CLI dump (intermediate
 video frame buffer + audio dump) is also held in memory; both should
 become streaming / temp-file-backed.

- **[Critical — affects `seek_to_frame` correctness]** **`peek_frame_type` misclassification** (`O.1`) — a delta
 frame inflating past a hard-coded 64 KiB cap returns `Err`; the
 encoder falls through to "keyframe", stamping every frame as a
 keyframe in the container flag / footer index, which then breaks
 `SeekableZmbcReader`'s `NoKeyframeYet` recovery. Until this is
 fixed, do not rely on the footer index for seeks on Mode-1 captures.

### Validation (gated on hardware / fixtures)

- **Phase 1.5 frame-by-frame validation** — verify zero tearing, no
 interleaving artifacts, no timing drift over a 5+ minute playback on a
 physical machine. Reference captures (`xtal_004`, etc.) need to be on
 local disk; this is the only remaining `☐` in `` §1.5.
- **End-to-end tests against `avi-repack/` MKV fixtures** — already
 wired as `#[ignore]`d `e2e_fixture_*` tests (`R.2a`); gate is `ffmpeg`
 + fixture files present in the test working dir.

### External-blocked

- **Phase 3.3** Cloudflare Pages + R2 deployment — pending accounts /
 domain.

### Active exploration

- **Naming audit** — `zmbv` / `zmbz` / `zmbc` are mixed across docs /
 type names / wire magic / file extension. Audit complete (~40
 findings); user decision pending on scope (doc-only / doc + types /
 doc + types + wire). See the previous assistant turn for file:line
 citations and the proposed Class 1–5 action list.
- **CRITICAL streaming-encode refactor** — once memory is fixed, the
 whole encoder pipeline becomes a frame-at-a-time forward iterator with
 mmap'd intermediate dumps.

For the live point-in-time task list, see ``.
