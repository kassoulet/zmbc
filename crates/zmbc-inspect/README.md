# zmbc-inspect

Multiformat analyzer for `.zmbc` files. Emits HTML reports with frame-size charts, decoded snapshots, and CRC verification.

## Subcommands

```bash
# HTML report (or --json)
zmbc-inspect zmbc demo.zmbc -n 16 --select spaced

# Fast accept/reject: header, ZIDX walk, first-GOP CRC spot-check
zmbc-inspect validate demo.zmbc

# Per-GOP keyframe thumbnails as one AVIF grid
zmbc-inspect thumbgrid demo.zmbc
```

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
