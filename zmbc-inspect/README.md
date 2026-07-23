# zmbc-inspect

Multiformat analyzer for `.zmbc` (modern) and legacy ZMBV-in-AVI captures. Emits HTML reports with frame-size charts, decoded snapshots, and CRC verification.

## Subcommands

```bash
# Inspect a modern .zmbc file
zmbc-inspect zmbc demo.zmbc -n 16 --select spaced

# Inspect a legacy DOSBox .avi (ZMBV codec)
zmbc-inspect avi capture.avi

# Side-by-side comparison report
zmbc-inspect compare demo.zmbc capture.avi
```

## Output

Each subcommand writes a self-contained HTML report to stdout:

- **Format table** — header fields, compression, audio params
- **Frame-size chart** — per-frame (or per-GOP) byte-size distribution
- **Decoded snapshots** — up to N evenly-spaced frames, embedded as base64 PNG
- **Compare mode** — side-by-side decoded frames from modern and legacy sources

## Options

| Flag | Effect |
|---|---|
| `-n N` / `--frames N` | Number of snapshots (default: 16) |
| `--select spaced` | Evenly-spaced frames (default) |
| `--select largest` | Frames with largest payloads |
