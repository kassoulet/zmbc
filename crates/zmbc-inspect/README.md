# zmbc-inspect

Multiformat analyzer for `.zmbc` files. Emits HTML reports with frame-size charts, decoded snapshots, and CRC verification.

## Subcommands

```bash
# HTML report (or --json)
zmbc-inspect zmbc demo.zmbc -n 16 --select spaced

# Fast accept/reject: header, ZIDX walk, first-GOP CRC spot-check
zmbc-inspect validate demo.zmbc

# Fast accept/reject of the other upload format: a Matroska (.mkv) AV1 + Opus
# rendition — EBML walk of its head, no ffprobe
zmbc-inspect container rendition.mkv

# Per-keyframe thumbnails as one AVIF grid (container sniffed by magic)
zmbc-inspect thumbgrid demo.zmbc
zmbc-inspect thumbgrid rendition.mkv --poster rendition.thumb.avif
```

`thumbgrid` renders the same artifact for either container: fixed 8-column
geometry of 160×120 cells (≤ 64 cells, no `layout.json` sidecar) plus the
320×240 browse-card poster with `--poster`. A `.zmbc` uses its GOP keyframes,
decoded in-process by the keyframe early-stop; a Matroska AV1 + Opus rendition
uses its AV1 keyframes, via `ffprobe` (timestamps, geometry) and `ffmpeg` (one
frame per sampled keyframe) — that path needs both binaries on `PATH`. The cell
resampler is shared, so both containers frame a keyframe in its cell the same
way; AV1 is lossy, so the pixels themselves differ.

## Output

`zmbc` writes a self-contained HTML report (default `<input-stem>.report.html`, `-o` to override):

- **Format table** — header fields, compression, audio params
- **Frame-size chart** — per-frame (or per-GOP) byte-size distribution
- **Decoded snapshots** — up to N evenly-spaced frames, embedded as base64 PNG

## Options

| Flag | Effect |
|---|---|
| `-n N` / `--frames N` | Number of snapshots (default: 16) |
| `--select spaced` | Evenly-spaced frames (default) |
| `--select largest` | Frames with largest payloads |
