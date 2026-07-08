# zmbv.tv — PixelPerfect

A 1:1-pixel preservation playback engine for legacy demoscene captures.

Full specification: [`SPEC.md`](./SPEC.md) &nbsp;·&nbsp;
Format: [`docs/FORMAT.md`](docs/FORMAT.md) &nbsp;·&nbsp;
Roadmap: [`TASKS.md`](./TASKS.md) &nbsp;·&nbsp;
Crate layout: [Reference](#reference) below.

---

## Quick start checklist

Newcomer-friendly path through Phase 1. Tick boxes as you go; the whole pipeline
runs end-to-end with **only** the items in `Prerequisites` installed.

### Prerequisites

- [ ] **Rust ≥ 1.74** (edition 2021) — <https://rustup.rs>
- [ ] **`ffmpeg` ≥ 4.x** built with the **`zmbv` codec** — <https://ffmpeg.org/download.html>
      (FLAC audio encoding is done in-process via the pure-Rust `flacenc`
      crate — no `flac` binary required)
- [ ] **Optional**, only for the browser build:
      - [`wasm-pack` ≥ 0.12](https://rustwasm.github.io/wasm-pack/) — `cargo install wasm-pack`
      - **Node ≥ 18** — <https://nodejs.org>

Verify the toolchain has what we expect:

```bash
rustc   --version                          # 1.74 or newer
ffmpeg  -version                           # 4.x or newer
ffmpeg  -codecs 2>/dev/null | grep -i zmbv # must list "zmbv"
```

Then build the workspace once:

```bash
cargo build --release --workspace
```

### Quick pack — the canonical command

For the vast majority of demoscene captures, this single command is
**all you need** to go from a source video to a playable `.zmbz`:

```bash
cargo run -p zmbv-pack --release -- pack \
    --from-video input.avi \
    -o           demo.zmbz \
    -m           0
```

That runs `ffmpeg` + `ffprobe` end‑to‑end, auto‑detects width / height /
pixel format and the **exact rational framerate** (`num/den`, e.g.
`30000/1001` — never a rounded decimal), encodes per‑frame FLAC audio
slices in‑process, and writes a Mode 0 (zlib pass‑through) `.zmbz` next
to the source.

### Ingest — capture → `.zmbz`

The quick‑start command above runs the full pipeline; this subsection
documents the same flow in checklist form for readers who like to tick
boxes, plus the common **variations** on it.

- [x] Have a source video at hand (`input.avi` — any container ffmpeg
      can read: mp4, mkv, avi, …).
- [x] Pick a target path, e.g. `demo.zmbz`.
- [x] Run `cargo run -p zmbv-pack --release -- pack
      --from-video input.avi -o demo.zmbz -m 0`
      (see [Quick pack](#quick-pack--the-canonical-command) above).

Output should end with:

```
Wrote demo.zmbz (320x200 @ 50.12 Hz, 1234 frame(s))
```

If you see `failed to spawn ffmpeg`/`ffprobe`, recheck the
[Prerequisites](#prerequisites) section above.

**Variations** — keyframe interval and compression modes:

```bash
# Custom keyframe interval (every 30 frames).
cargo run -p zmbv-pack --release -- pack \
    --from-video    input.avi \
    -o              demo.zmbz \
    --keyframe-interval 30

# Mode 1 — zstd deep re-encode with proper K-D-K delta schedule
# (smaller files, slower pack).
cargo run -p zmbv-pack --release -- pack \
    --from-video input.avi \
    -o           demo.zmbz \
    -m           1

# Mode 1 with Zstd dictionary persistence — train once, reuse across sessions.
# First pass: encode and save the dictionary.
cargo run -p zmbv-pack --release -- pack \
    --from-video input.avi \
    -o           demo.zmbz \
    -m           1 \
    --dict-save  my.dict

# Subsequent encodes: load the pre-trained dictionary.
cargo run -p zmbv-pack --release -- pack \
    --from-video input2.avi \
    -o           demo2.zmbz \
    -m           1 \
    --dict-load  my.dict
```


### zmbv-prepack — drop-in ffmpeg re-pack for legacy DOSBox captures

If you have a **DOSBox-generated** AVI (raw ZMBV + PCM, the default the
emulator writes), the [`scripts/zmbv-prepack.sh`](./scripts/zmbv-prepack.sh)
helper re-packs it into a tighter ZMBV (zlib level 9) + FLAC Matroska
file in a single `ffmpeg` call. No Rust build required — just
`ffmpeg ≥ 4.x` with the `zmbv` encoder on `PATH`:

```bash
scripts/zmbv-prepack.sh capture.avi              # → capture.mkv
scripts/zmbv-prepack.sh capture.avi tight.mkv    # → tight.mkv
```

Pick this when you'd rather skip the `.zmbz` round-trip and just want a
leaner DOSBox Matroska file to keep around. For batch processing, use
[`scripts/zmbv-pipeline.sh`](./scripts/zmbv-pipeline.sh) which runs
prepack + `zmbv-inspect` on every `.avi` in `avi-raw/`, writing
results to `avi-repack/` and `reports/` respectively. For full `.zmbz`
ingestion (with ZMBZ framing, the exact rational framerate, and the
lockstep audio math) use [`pack --from-video`](#ingest--capture--zmbz)
above.

### Verify — the `.zmbz` is well-formed and plays back cleanly

- [ ] Dump the header + frame count (`info` walks the same path under
      the hood as `cargo test` does):

```bash
cargo run -p zmbv-pack --release -- info -i demo.zmbz
```

Expected output:

```
Magic:                ZMBZ
Version:              1
Resolution:           320x200
Pixel Format:         XRGB8888 (0x20, 32 bpp)
Framerate:            5012/100  (50.1200 Hz, exact rational)
Compression:          Zlib (0x00)
Audio:                FLAC — 2 ch, 44100 Hz, 16 bit   (also: PCM, Opus)
Flags:                0x01 (footer index present)
Frame Count:          1234
Frames seen:          1234
```

Add `--footer-details` to dump the seek index and recompute + compare
the whole-stream CRC-32C against the trailer.

- [ ] Play it in the native egui player. F1 opens the live debug dashboard
      (frame timing histogram, palette dump, bitstream stats). Pixel
      format, framerate, and audio parameters are all read from the
      self-describing `.zmbz` header — there is no `bpp` argument:

```bash
cargo run -p zmbv-desktop --release -- demo.zmbz
```

If playback stutters or shows tearing, compare the frame-timing histogram
(target line in green) against the per-frame decode ms (blue bars) — the
ratio tells you whether you're I/O bound or CPU bound.

- [ ] (Optional) Run the integration-test sweep against the bundled
      reference captures (or a synthetic `lavfi` fixture) to assert no
      drift between the source AVI and the `.zmbz`:

```bash
cargo test -p zmbv-pack -- --ignored --nocapture
```

If you don't have the `avi-repack/` reference captures on disk yet,
run `scripts/zmbv-pipeline.sh` to produce them, or the
reference tests will cleanly `[skip]` themselves and
the synthetic `lavfi` test still runs end-to-end.

---

## Reference

### Prerequisites (detailed)

| Tool                     | Purpose                                                                  | Install                                                  |
|--------------------------|--------------------------------------------------------------------------|----------------------------------------------------------|
| **Rust ≥ 1.74**          | Build the five workspace crates                                          | <https://rustup.rs>                                      |
| **`ffmpeg` ≥ 4.x**       | Demux / decode the origin video into ZMBV codec frames                   | <https://ffmpeg.org/download.html> (needs `zmbv` codec)  |
| **`wasm-pack` ≥ 0.12**   | Build the Wasm bindings (`zmbv-web`) for the browser player              | `cargo install wasm-pack`                                |
| **Node ≥ 18**            | Run the Vite + TypeScript web shell                                      | <https://nodejs.org>                                     |
| OS audio backend         | Decode FLAC and pump PCM through `cpal` for the desktop player           | ALSA / PulseAudio / CoreAudio / WASAPI                   |

FLAC encoding (ingest) uses the pure-Rust `flacenc` crate and FLAC
decoding (desktop playback) uses `claxon` — both in-process, no `flac`
binary involved.

### Crate layout

* `zmbv-core` — ZMBZ container (header / frame blocks / footer seek index)
  reader & writer, plus the 8/15/16/32 bpp video codec
* `zmbv-pack` — CLI transcoder with `pack` / `info` subcommands
  (`--from-video`, `--input`, mode 0 / 1, `--footer-details`)
* `zmbv-desktop` — `egui` / `eframe` native player with F1 debug dashboard
* `zmbv-web` — `wasm-bindgen` bindings for the browser decoder
* `zmbv-inspect` — analyzer for legacy DOSBox/FFmpeg ZMBV AVIs: decodes the
  real ZMBV bitstream, renders motion-block overlays, writes an HTML report
  (see `scripts/zmbv-pipeline.sh`)
* `web/` — Vite + TypeScript shell with WebGL renderer + CRT overlay

### Integrity & seeking

Every `.zmbz` frame block carries a mandatory **CRC-32C** over its
video ‖ audio payloads; readers verify it on every read and a mismatch
is a hard error (corruption / bitrot detected). By default `zmbv-pack`
also appends a **footer seek index** — one 9-byte entry per frame
(byte offset + keyframe flag) plus a 16-byte `ZIDX` trailer holding the
index offset and a whole-stream CRC-32C over the header + all frame
blocks. `SeekableZmbzReader::seek_to_frame(n)` uses the index to jump to
the nearest prior keyframe and decode forward — never from frame 0.
Inspect all of it with `zmbv-pack info -i demo.zmbz --footer-details`,
which also recomputes the stream CRC and flags any `[MISMATCH]`.

> Note: index-based seeking is implemented in `zmbv-core` and exercised
> by `zmbv-pack`. The desktop player uses the footer index for fast step-back
> and a scrub bar (FH.3). Web-player index seeking is tracked in
> `TASKS.md` (FH.4).

### Manual fallback — legacy flat-binary path (advanced)

If you can't install `ffmpeg` in your environment (sandbox CI, air‑gapped box,
etc.), the legacy `--input` mode still works. The `pack` subcommand will
accept a hand-built "flat binary" of size-prefixed chunks in this layout:

```
[u32 LE: chunk_size][chunk_size bytes of ZMBV-zlib payload]
[u32 LE: chunk_size][chunk_size bytes of ZMBV-zlib payload]
…
```

Every payload is one ZMBV video frame (zlib/DEFLATE-wrapped). The fastest
way to produce these is to re-encode through `ffmpeg`'s built-in ZMBV
codec:

```bash
# Re-encode any source video into a ZMBV-codec AVI.
# Every frame in the output is a fresh zlib-compressed ZMBV block.
ffmpeg -y \
  -i input.avi \
  -c:v zmbv -pix_fmt bgra \
  -an \
  intermediate.avi
```

Then strip the AVI `RIFF`/`LIST`/`movi` wrappers with `dd` + an `awk` /
`xxd` script to get the size-prefixed flat binary the CLI expects. Width,
height and the exact rational framerate (`num/den`) must be supplied on
the command line (no `ffprobe` auto-detect in this path):

```bash
cargo run -p zmbv-pack --release -- pack \
    -i video.frames -o demo.zmbz \
    -w 320 -H 240 --framerate 5012/100 \
    -m 0 --audio audio.frames
```

> The `--input` path requires an explicit `--pixel-format` argument
> (one of `pal8`, `rgb555`, `rgb565`, `rgb888`, `xrgb8888`) — the format
> is written into the self-describing header and validated at decode time.
> For the recommended ingestion flow, use `--from-video` which probes the
> real format automatically.

This path is **not** the recommended ingestion flow — `--from-video`
runs the same steps end-to-end and handles framerate, audio slicing, and
intermediate cleanup automatically. Use it only when `ffmpeg` genuinely
isn't available.
