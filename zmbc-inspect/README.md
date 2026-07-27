# zmbc-inspect

Multiformat analyzer for `.zmbc` files. Emits HTML reports with frame-size charts, decoded snapshots, and CRC verification.

## Subcommands

```bash
# Inspect a .zmbc file
zmbc-inspect zmbc demo.zmbc -n 16 --select spaced
```

## Output

Writes a self-contained HTML report to stdout:

- **Format table** — header fields, compression, audio params
- **Frame-size chart** — per-frame (or per-GOP) byte-size distribution
- **Decoded snapshots** — up to N evenly-spaced frames, embedded as base64 PNG

## Options

| Flag | Effect |
|---|---|
| `-n N` / `--frames N` | Number of snapshots (default: 16) |
| `--select spaced` | Evenly-spaced frames (default) |
| `--select largest` | Frames with largest payloads |
