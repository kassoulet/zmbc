# CLI Reference — `zmbc-encoder`

The `zmbc-encoder` binary is the primary tool for creating and inspecting
`.zmbc` container files. It has four subcommands: `encode`, `info`, `tags`,
and `verify`.

---

## Global options

```
zmbc-encoder <COMMAND> [OPTIONS]
```

Run `zmbc-encoder --help` for the full usage at any time.

---

## `encode` — Encode or re-encode `.zmbc` files

The `encode` subcommand has three mutually exclusive input sources:

| Input flag | Source type | Auto-detects |
|---|---|---|
| `--from-video <FILE>…` | Source video (AVI, MKV, MP4…) — ZMBV+PCM AVIs are decoded natively in-process; other containers use ffmpeg | Resolution, framerate, pixel format, audio |
| `--from-zmbc <FILE>` | Existing `.zmbc` file for re-encode | All params from source header |
| `--input <FILE>` | Flat size-prefixed binary (advanced/testing) | Nothing — all params required |

### Multiple inputs: concat vs per-input (auto-detection)

When several `--from-video` files are given, the default (**auto**) mode
detects numbered sequences and concatenates each group:

- Files sharing a `prefix_NNN.ext` pattern in the same directory form one
  **detected sequence** and are concatenated into `<dir>/<prefix>.zmbc`
  (members numerically sorted, e.g. `astral_001.avi … astral_006.avi`
  → `astral.zmbc`).
- Every other file encodes **independently** into `<dir>/<stem>.zmbc`.

Two flags force the behavior instead of relying on detection:

| Flag | Effect |
|---|---|
| `--concat` | Force concat: **all** inputs become one `.zmbc` (named after the first input's stem). |
| `--no-concat` | Force per-input: **each** input becomes its own `<dir>/<input-stem>.zmbc` (no concat uniformity checks, so mixed resolutions/framerates/pixel formats are fine). |

`--no-concat` requires `--output` to be a directory. `--batch` is no
longer needed — it is folded into `--no-concat`.

### `--from-zmbc` — Re-encode an existing `.zmbc`

Re-encode an existing `.zmbc` file with new compression or audio codec.
All encoding parameters are **auto-detected** from the source file's header
and can be overridden with the flags below.

```bash
# Change compression: zlib → zstd
zmbc-encoder encode --from-zmbc input.zmbc -o output.zmbc --mode zstd

# Change audio codec: FLAC → Opus at 96 kbps
zmbc-encoder encode --from-zmbc input.zmbc -o output.zmbc \
    --audio-codec opus --opus-bitrate 96

# Strip audio entirely
zmbc-encoder encode --from-zmbc input.zmbc -o output.zmbc \
    --audio-codec flac   # source has no audio → output has no audio

# Both recompress + change audio
zmbc-encoder encode --from-zmbc input.zmbc -o output.zmbc \
    --mode zstd --audio-codec opus --opus-bitrate 96

# Custom keyframe interval
zmbc-encoder encode --from-zmbc input.zmbc -o output.zmbc \
    --mode zstd --keyframe-interval 128

# Re-encode into a directory (auto-created): <dir>/<input-stem>.zmbc
zmbc-encoder encode --from-zmbc input.zmbc -o outdir/   # → outdir/input.zmbc
```

**Supported pixel formats:** RGB555, RGB565, RGB888, XRGB8888, Pal8 (with
palette preservation — first GOP's palette is used for all keyframes).

**Known limitations:**
- **Palette changes mid-stream** (a `.zmbc` with different palettes per GOP)
  are not supported. An error is raised if a pixel from a later GOP doesn't
  match the first GOP's palette.
- **`--opus-bitrate`** is wired through to the Opus encoder (use
  `--audio-codec opus --opus-bitrate <KBPS>`).

### `--from-video` — Encode from source video

Encode a video file (AVI, MKV, MP4, etc.). Supports concatenation of
multiple input files.

**ZMBV+PCM AVIs are decoded natively** — DOSBox-style captures (codec
fourcc `ZMBV` + uncompressed PCM audio) are demuxed with `zmbc-avi` and
frame-decoded with `zmbv-decoder` entirely in-process, with no ffmpeg
spawned at all (probe, zoom detection, audio extraction and frame decode
all run in Rust). The output is byte-identical to the ffmpeg path.
Non-ZMBV containers (MKV, MP4, …) keep the ffmpeg pipe; pal8 captures
use the stream's own palette (no palettegen).

```bash
# Single input
zmbc-encoder encode --from-video capture.avi -o archive.zmbc

# Write output into a directory (auto-created): <dir>/<input-stem>.zmbc
# A directory is selected when the path is an existing directory or ends in
# `/` — a nonexistent `-o outdir` without a slash would create a *file*.
zmbc-encoder encode --from-video capture.avi -o outdir/

# No-concat: one output per input in the directory (each input encodes
# independently, so mixed formats/resolutions/framerates are fine).
# A bare-list --from-video also works (shell-expanded glob form).
zmbc-encoder encode --from-video a.avi b.avi c.avi -o outdir/ --no-concat  # → outdir/a.zmbc + outdir/b.zmbc + outdir/c.zmbc
zmbc-encoder encode --from-video ./*.avi -o outdir/ --no-concat            # shell-expanded glob, one .zmbc per .avi
#
# When the run produces several independent outputs (--no-concat with N
# inputs, or auto mode with N detected units), a batch progress bar
# `[1/N] name` is shown above each file's spinner (hidden when not a
# tty). `scripts/zmbc-encode.sh` mirrors this with its own batch bar
# (--no-progress disables it).

# Auto-detection: a prefix_NNN sequence is concatenated by default
zmbc-encoder encode --from-video astral_001.avi astral_002.avi astral_003.avi -o outdir/
#   → outdir/astral.zmbc (all three concatenated, numerically sorted)
#
# Heterogeneous inputs (different resolution / pixel format per member) are
# handled with per-GOP variants in both concat modes — auto-detected
# sequences AND explicit --concat: each GOP keeps its own native resolution
# + pixel format (FLAG_PER_GOP_PIXEL_FORMAT + per-GOP dims), mismatched
# framerates keep their own cadence (header states the first input's rate),
# and the header's pixel format becomes the greedy maximum across inputs.
# Audio specs must still match (one audio stream per file).
zmbc-encoder encode --from-video astral_001.avi astral_004.avi -o outdir/   # 720x400 bgr0 + 800x600 rgb565le → one astral.zmbc

# Report next to the output — bare --report derives <output-stem>.html
zmbc-encoder encode --from-video capture.avi -o outdir/ --report   # → outdir/capture.html
zmbc-encoder encode --from-video capture.avi -o out.zmbc --report  # → out.html
# In no-concat mode, bare --report writes one <dir>/<input-stem>.html per input.
zmbc-encoder encode --from-video a.avi b.avi -o outdir/ --no-concat --report  # → outdir/a.html + outdir/b.html
# The report's Per-GOP detail table has a Zoom column — the encode-time
# integer-zoom decision per GOP ("2× (640×400 → 320×200)" = downscaled to
# the DOS base; "—" = kept source resolution).

# Thumbnails next to the output — bare --thumbgrid derives <output-stem>-thumbgrid.avif
zmbc-encoder encode --from-video capture.avi -o out.zmbc --thumbgrid
#   → out-thumbgrid.avif           (per-GOP AVIF contact sheet — 8 columns × N rows
#                                    of 160×120 cells, ≤ 64 cells, no layout.json)
#   → out.thumb.avif               (card thumbnail for browse/studio)
#
# 4:3 cell rendering: each grid cell is the GOP keyframe stretched to the
# fixed 4:3 cell (160×120) so every cell always fills the browse-card box,
# regardless of the source's aspect ratio — non-4:3 content appears slightly
# stretched (matching the 4:3 display convention), never letterboxed. The
# grid geometry is fixed (8 cols, 160×120 cells) — the cell count derives
# from the file's GOP count (`.zmbc` header `gop_count` / manifest
# `gopCount`): at most 64 cells, every GOP up to 64, else every Nth keyframe
# (stride = ceil(gop_count/64) — 65–128 GOPs keep exactly "one of every two
# pictures"), always ending on the final GOP's keyframe, so no layout.json
# sidecar is needed. zmbc-encoder and zmbc-inspect thumbgrid
# render identical grids (mirroring stretch_to_cell implementations). The
# separate card thumbnail (`<stem>.thumb.avif`, the first-keyframe poster) is
# likewise stretched to the fixed 4:3 poster (320×240) — cells and poster
# always fill the browse-card box.
# zmbc-inspect thumbgrid in.zmbc -o in-thumbgrid.avif --poster in.thumb.avif --poster-gop 3
# writes the same 320×240 card poster for GOP 3 (clamped to the last GOP).
# The container is sniffed, never taken from the extension: the same command
# renders the grid + card for a Matroska AV1 + Opus rendition, one cell per
# AV1 keyframe (whose count is the `gopCount` the manifest records), by
# shelling out to ffprobe (keyframe timestamps + geometry) and ffmpeg (one
# frame per sampled keyframe) — the frames then go through the same 4:3 cell
# resampler, so both paths frame a keyframe in its cell identically (the
# pixels differ only in what the codec did to them, AV1 being lossy).
# zmbc-inspect thumbgrid rendition.mkv -o rendition-thumbgrid.avif --poster rendition.thumb.avif
# in the grid's pass — e.g. a catalog poller's poster backfill.
#
# In no-concat mode, bare --thumbgrid writes one grid + card per input.
zmbc-encoder encode --from-video a.avi b.avi -o outdir/ --no-concat --thumbgrid
#   → outdir/a-thumbgrid.avif + outdir/a.thumb.avif + … (per input)
# --thumbgrid also stamps thumbnail_frame=<N> into the file's META chunk
# (the first GOP keyframe by default).

# Force concat of all inputs (one .zmbc, named after the first input)
zmbc-encoder encode --from-video clip1.avi --from-video clip2.avi -o merged.zmbc --concat

# Loose concat — re-encode mismatched inputs to first input's spec
zmbc-encoder encode --from-video a.mkv --from-video b.avi -o combined.zmbc --concat --loose-concat

# Multi-resolution concat — keep each input's native resolution
zmbc-encoder encode --from-video a.mkv --from-video b.mkv -o combined.zmbc --concat --multi-res

# External audio track replacement
zmbc-encoder encode --from-video video.avi -o out.zmbc \
    --external-audio soundtrack.flac

# Opus audio at 96 kbps
zmbc-encoder encode --from-video capture.avi -o out.zmbc \
    --audio-codec opus --opus-bitrate 96

# Force pal8 quantization (lossy — use only for real 8-bit captures)
zmbc-encoder encode --from-video capture.avi -o out.zmbc --force-pal8
```

### `--input` — Encode from flat binary (advanced)

Encode pre-demuxed size-prefixed frame chunks. Used by unit tests and
advanced workflows where ffmpeg is not available or desirable.

```bash
zmbc-encoder encode --input frames.bin -o out.zmbc \
    --width 320 --height 200 \
    --framerate 30000/1001 \
    --pixel-format xrgb8888
```

### Common `encode` flags

These flags work with all three input modes (`--from-video`,
`--from-zmbc`, `--input`) unless noted:

| Flag | Default | Description |
|---|---|---|
| `-o, --output <PATH>` | _(required)_ | Output `.zmbc` path or directory |
| `--concat` | _(off)_ | Force concat of all `--from-video` inputs into one `.zmbc` |
| `--no-concat` | _(off)_ | Force one `<dir>/<input-stem>.zmbc` per `--from-video` input |
| `--mode <MODE>` | `zstd` | Compression: `zlib` or `zstd` |
| `--keyframe-interval <N>` | `0` (auto = 255, the §E.7 GOP max) | Every Nth frame is a keyframe; values above 255 are clamped (GOP frame counts are one byte) |
| `--force-keyframe <FRAME>` | _(none)_ | Repeatable: force a keyframe at an absolute 0-based frame index, starting a new GOP there (hybrid layouts — large GOPs on static content, short GOPs at scene-change / loop boundaries). `--from-zmbc` / `--input` only; values past the last frame are dropped with a warning. Sparser-than-interval placements re-align the grid without adding keyframes (free); denser ones add GOPs and pay their keyframe cost |
| `--audio-codec <CODEC>` | `flac` | Audio codec: `flac` or `opus` |
| `--opus-bitrate <KBPS>` | `160` | Opus encoding bitrate (kbps) |
| `--no-footer-index` | _(off)_ | Suppress seek-index emission |
| `--zstd-level <N>` | `19` | Zstd level (0–22; 0→19) |
| `--zlib-level <N>` | `6` | Zlib level (0–9; 0→6) |
| `--per-gop-time-audio` | _(off)_ | Emit per-GOP framerate/audio block |
| `--report <PATH>` | _(off)_ | Generate HTML encode report (`--from-video` only). Its Per-GOP table carries a **Zoom** column: per-GOP encode-time integer-zoom decisions ("2× (640×400 → 320×200)" = downscaled to the DOS base, "—" = kept source resolution); the terminal per-GOP summary mirrors it |
| `--report-frames <N>` | _(auto)_ | Captures in HTML report |
| `--thumbgrid` | _(off)_ | Generate per-GOP AVIF grid + card thumbnail, and stamp `thumbnail_frame` META (`--from-video`). The grid is fixed-geometry: **8 columns × N rows of 160×120 cells, at most 64 cells, no `layout.json`** — every GOP up to 64, else every Nth keyframe (stride = ceil(gop_count/64): 65–128 GOPs keep exactly "one of every two pictures"), always ending on the final GOP's keyframe. Cells render each GOP keyframe **stretched to the fixed 4:3 cell** (160×120), and the card poster is a fixed 4:3 320×240 stretch — both always fill the browse-card box |
| `--no-audio` | _(off)_ | Suppress audio extraction (`--from-video`) |
| `--external-audio <FILE>` | _(off)_ | Replace audio track (`--from-video`) |
| `--force-pal8` | _(off)_ | Force 8-bit palettised encode (`--from-video`) |
| `--force-rgb888` | _(off)_ | Force 24-bit RGB888 for the whole encode — every frame is converted on the ffmpeg pipe (native ZMBV sources fall back to ffmpeg for the conversion), the header declares RGB888, and per-GOP PAL8 auto-detection is disabled. Measured size impact vs source format: rgb565→rgb888 ~+4–7 %, pal8→rgb888 ~+4–55 % depending on content (`--from-video`) |
| `--force-integer-zoom` | _(off)_ | Force integer-zoom PAR detection (`--from-video`) |
| `--no-per-gop-zoom` | _(off)_ | Disable per-GOP integer-zoom detection. Ambiguous DOS resolutions (e.g. 640×400 = 2×320×200) are normally examined frame-by-frame per GOP and downscaled when a GOP's frames confirm an integer zoom; pass this flag to keep every GOP at the source resolution (`--from-video`) |
| `--loose-concat` | _(off)_ | Allow mismatched concat inputs (`--from-video`) |
| `--multi-res` | _(off)_ | Preserve per-input resolution in concat (`--from-video`) |
| `-w, --width <N>` | _(auto)_ | Width in pixels (`--input` only) |
| `-H, --height <N>` | _(auto)_ | Height in pixels (`--input` only) |
| `--framerate <NUM/DEN>` | _(auto)_ | Exact rational framerate (`--input` only) |
| `--pixel-format <FMT>` | _(auto)_ | Pixel format (`--input` only) |
| `--audio <FILE>` | _(off)_ | Per-frame FLAC audio binary (`--input` only) |

---

## `info` — Display `.zmbc` header and seek index

Read and display the header of a `.zmbc` file, and
optionally the per-GOP seek index (at start, §E.7).

```bash
# Basic header info
zmbc-encoder info -i capture.zmbc

# With seek-index details
zmbc-encoder info -i capture.zmbc --footer-details

# Show only the 3 largest GOPs
zmbc-encoder info -i capture.zmbc --footer-details -n 3 --select largest

# Show 5 evenly-spaced GOP entries
zmbc-encoder info -i capture.zmbc --footer-details -n 5 --select spaced
```

**Output shows:** magic, version, resolution, pixel format, framerate
(exact rational), compression, audio codec + params, flags, frame count,
and (with `--footer-details`) the ZIDX chunk offset, per-GOP sizes,
and keyframe indices.

### `info` flags

| Flag | Default | Description |
|---|---|---|
| `-i, --input <PATH>` | _(required)_ | Path to `.zmbc` file |
| `-n, --frames <N>` | `0` (all) | Number of GOP entries to display |
| `--select <MODE>` | `spaced` | GOP selection: `largest` or `spaced` |
| `--footer-details` | _(off)_ | Print parsed seek index (ZIDX chunk) |

---

## `tags` — Read/write metadata tags

Metadata is stored as a `META` fourcc chunk (key=value pairs separated
by null bytes).

### tags show

```bash
zmbc-encoder tags show -i capture.zmbc
```

### tags set

```bash
# Set a single key
zmbc-encoder tags set -i capture.zmbc --meta title="My Demo"

# Set multiple keys
zmbc-encoder tags set -i capture.zmbc \
    --meta title="My Demo" \
    --meta author="Handle" \
    --meta description="A 64k intro from 2024"

# Remove a key (empty value)
zmbc-encoder tags set -i capture.zmbc --meta title=

# Remove all metadata
zmbc-encoder tags set -i capture.zmbc --clear
```

### `tags` flags

| Flag | Description |
|---|---|
| `-i, --input <PATH>` | Path to `.zmbc` file |
| `--meta <KEY=VALUE>` | Key=value pair (repeatable) |
| `--clear` | Remove entire metadata chunk |

---

## `verify` — Integrity check

Walk every fourcc chunk in the `.zmbc` file, verify per-chunk CRC-32C,
decode every video + audio payload, and report bit-rot status.

```bash
# Basic verification
zmbc-encoder verify -i capture.zmbc

# Verbose — print per-GOP §6.35 time/audio details
zmbc-encoder verify -i capture.zmbc --verbose
```

**Exit code:** `0` if all chunks are clean and no audit mismatches found.
Non-zero otherwise (the first failing line names the corrupted chunk).

### `verify` flags

| Flag | Default | Description |
|---|---|---|
| `-i, --input <PATH>` | _(required)_ | Path to `.zmbc` file |
| `--verbose` | _(off)_ | Print per-GOP time/audio mismatch details |

---

## Quick reference table

```
zmbc-encoder encode --from-video <AVI…>  -o <OUT> [FLAGS]   # Encode from source
zmbc-encoder encode --from-zmbc <ZMBC>   -o <OUT> [FLAGS]   # Re-encode existing
zmbc-encoder encode --input <BIN>        -o <OUT> [FLAGS]   # Encode from flat binary
zmbc-encoder info    -i <ZMBC> [FLAGS]                       # Show header info
zmbc-encoder tags    show  -i <ZMBC>                         # Show metadata
zmbc-encoder tags    set   -i <ZMBC> --meta K=V [--meta …]  # Set metadata
zmbc-encoder verify  -i <ZMBC> [FLAGS]                       # Integrity check
```

## Examples

### Common workflows

```bash
# 1. Encode a DOSBox capture from AVI to .zmbc
zmbc-encoder encode --from-video dosbox.avi -o capture.zmbc

# 2. Recompress an existing .zmbc from zlib to zstd
zmbc-encoder encode --from-zmbc old.zmbc -o new.zmbc --mode zstd

# 3. Convert audio from FLAC to Opus in an existing .zmbc
zmbc-encoder encode --from-zmbc capture.zmbc -o smaller.zmbc \
    --audio-codec opus --opus-bitrate 96

# 4. Verify a .zmbc file is healthy
zmbc-encoder verify -i capture.zmbc

# 5. Inspect a .zmbc header
zmbc-encoder info -i capture.zmbc --footer-details

# 6. Add metadata to a .zmbc file
zmbc-encoder tags set -i capture.zmbc \
    --meta title="My Demo" \
    --meta platform="MS-DOS" \
    --meta type="64k intro"

# 7. Batch-encode a folder of captures into one .zmbc each
zmbc-encoder encode --from-video ./*.avi -o avi-zmbc/ --no-concat

# 8. Replace the audio track of a video
zmbc-encoder encode --from-video video.avi -o out.zmbc \
    --external-audio replacement.flac
```
