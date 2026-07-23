# zmbc-encoder

CLI transcoder for creating `.zmbc` files from video sources via `ffmpeg` + in-process FLAC/Opus encoding.

## Usage

```bash
# Encode a video to .zmbc (zstd, recommended)
zmbc-encoder pack --from-video input.avi -o demo.zmbc

# Encode with legacy zlib compression
zmbc-encoder pack --from-video input.avi -o demo.zmbc --mode zlib

# Opus audio instead of FLAC
zmbc-encoder pack --from-video input.avi -o demo.zmbc --audio-codec opus --opus-bitrate 160

# Inspect header + frame count
zmbc-encoder info -i demo.zmbc

# Verify integrity (CRC + full decode walk)
zmbc-encoder verify -i demo.zmbc
```

## Key flags

| Flag | Effect |
|---|---|
| `--mode zlib` | Zlib compression (legacy; zstd is the default) |
| `--audio-codec opus --opus-bitrate N` | Opus audio at N kbps |
| `--keyframe-interval N` | GOP size in frames |
| `--zstd-level N` / `--zlib-level N` | Compression level |
| `--report path.html` | Self-contained HTML report with per-GOP stats |
| `--multi-res` | Keep each input's native resolution per GOP |
| `--loose-concat` | Coerce mismatched inputs to a common spec |

## Pipeline

- **Streaming** — one GOP in memory at a time; peak RSS bounded, no OOM on long captures
- **Parallel** — GOPs encoded in a thread pool; CPU-bound workloads scale with `$(nproc)`
- **From-video** — shells out to `ffmpeg`/`ffprobe` for decode + probe; FLAC/Opus is in-process
