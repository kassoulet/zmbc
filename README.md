# zmbv.tv — PixelPerfect

A 1:1-pixel preservation playback engine for legacy demoscene captures.

Full specification: [`SPEC.md`](./SPEC.md) &nbsp;·&nbsp;
Roadmap: [`TASKS.md`](./TASKS.md) &nbsp;·&nbsp;
Crate layout: [Reference](#reference) below.

---

## Quick start checklist

Newcomer-friendly path through Phase 1. Tick boxes as you go; the whole pipeline
runs end-to-end with **only** the items in `Prerequisites` installed.

### Prerequisites

- [ ] **Rust ≥ 1.74** (edition 2021) — <https://rustup.rs>
- [ ] **`ffmpeg` ≥ 4.x** built with the **`zmbv` codec** — <https://ffmpeg.org/download.html>
- [ ] **`flac` CLI** (only needed if the source video has audio) —
      `apt install flac` / `brew install flac`
- [ ] **Optional**, only for the browser build:
      - [`wasm-pack` ≥ 0.12](https://rustwasm.github.io/wasm-pack/) — `cargo install wasm-pack`
      - **Node ≥ 18** — <https://nodejs.org>

Verify the toolchain has what we expect:

```bash
rustc   --version                          # 1.74 or newer
ffmpeg  -version | grep -i 'zmbv'          # must list "zmbv"
flac    --version                          # any modern 1.x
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

That runs `ffmpeg` + `ffprobe` + `flac` end‑to‑end, auto‑detects width /
height / centi‑Hz framerate, encodes per‑frame FLAC audio slices, and
writes a Mode 0 (zlib pass‑through) `.zmbz` next to the source.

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

If you see `failed to spawn ffmpeg`/`ffprobe`/`flac`, recheck the
[Prerequisites](#prerequisites) section above.

**Variations** — when Mode 0 doesn't fit:

```bash
# Mode 1 — zstd-19 re-compress (smaller files, slower pack).
cargo run -p zmbv-pack --release -- pack \
    --from-video input.avi \
    -o           demo.zmbz \
    -m           1

# Video-only — skip the per-frame FLAC audio pipeline entirely
# (when the source is silent or you don't want the FLAC encode work).
cargo run -p zmbv-pack --release -- pack \
    --from-video input.avi \
    --no-audio  -o demo.zmbz
```

### xmbv-prepack — drop-in ffmpeg re-pack for legacy DOSBox captures

If you have a **DOSBox-generated** AVI (raw ZMBV + PCM, the default the
emulator writes), the [`scripts/xmbv-prepack.sh`](./scripts/xmbv-prepack.sh)
helper re-packs it into a tighter ZMBV (zlib level 9) + FLAC AVI in a
single `ffmpeg` call. No Rust build required — just `ffmpeg ≥ 4.x` with
the `zmbv` encoder on `PATH`:

```bash
scripts/xmbv-prepack.sh capture.avi              # → capture.prepacked.avi
scripts/xmbv-prepack.sh capture.avi tight.avi    # → tight.avi
```

Pick this when you'd rather skip the `.zmbz` round-trip and just want a
leaner DOSBox AVI to keep around. For full `.zmbz` ingestion (with
ZMBZ framing, centi-Hz validation, and the lockstep audio math) use
[`pack --from-video`](#ingest--capture--zmbz) above.

### Verify — the `.zmbz` is well-formed and plays back cleanly

- [ ] Dump the header + frame count (`info` walks the same path under
      the hood as `cargo test` does):

```bash
cargo run -p zmbv-pack --release -- info -i demo.zmbz
```

Expected output:

```
Magic:       ZMBZ
Version:     1
Width:       320 px
Height:      200 px
Framerate:   50.12 Hz
Compression: Zlib (0x00)
Audio:       FLAC (0x01)
Frames:      1234
```

- [ ] Play it in the native egui player. F1 opens the live debug dashboard
      (frame timing histogram, palette dump, bitstream stats).
      Pick the right `bpp` for the source — 8 (paletted), 15 (RGB555),
      16 (RGB565), or 32 (XRGB):

```bash
cargo run -p zmbv-desktop --release -- demo.zmbz 32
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

If you don't have `dope_003.avi` / `squeezed_007.avi` / `xtal_004.avi`
on disk yet, the reference tests will cleanly `[skip]` themselves and
the synthetic `lavfi` test still runs end-to-end.

---

## Reference

### Prerequisites (detailed)

| Tool                     | Purpose                                                                  | Install                                                  |
|--------------------------|--------------------------------------------------------------------------|----------------------------------------------------------|
| **Rust ≥ 1.74**          | Build the four workspace crates                                          | <https://rustup.rs>                                      |
| **`ffmpeg` ≥ 4.x**       | Demux / decode the origin video into ZMBV codec frames                   | <https://ffmpeg.org/download.html> (needs `zmbv` codec)  |
| **`flac` CLI**           | Per-frame FLAC audio encoding during ingest                              | `apt install flac` / `brew install flac`                 |
| **`wasm-pack` ≥ 0.12**   | Build the Wasm bindings (`zmbv-web`) for the browser player              | `cargo install wasm-pack`                                |
| **Node ≥ 18**            | Run the Vite + TypeScript web shell                                      | <https://nodejs.org>                                     |
| OS audio backend         | Decode FLAC and pump PCM through `cpal` for the desktop player           | ALSA / PulseAudio / CoreAudio / WASAPI                   |

### Crate layout

* `zmbv-core` — ZMBZ header/frame reader & writer, ZMBV 8/15/16/32 bpp decoder
* `zmbv-pack` — CLI transcoder with `pack` / `info` subcommands
  (`--from-video`, `--input`, `--no-audio`, mode 0 / 1)
* `zmbv-desktop` — `egui` / `eframe` native player with F1 debug dashboard
* `zmbv-web` — `wasm-bindgen` bindings for the browser decoder
* `web/` — Vite + TypeScript shell with WebGL renderer + CRT overlay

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
height and framerate must be supplied on the command line (no `ffprobe`
auto-detect in this path):

```bash
cargo run -p zmbv-pack --release -- pack \
    -i video.frames -o demo.zmbz \
    -w 320 -H 240 --framerate 5012 \
    -m 0 --audio audio.frames
```

This path is **not** the recommended ingestion flow — `--from-video`
runs the same steps end-to-end and handles framerate, audio slicing, and
intermediate cleanup automatically. Use it only when `ffmpeg` genuinely
isn't available.
