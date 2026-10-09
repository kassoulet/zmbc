# zmbc-encoder

CLI transcoder for creating `.zmbc` files. DOSBox ZMBV+PCM `.avi` captures are
decoded in-process; other sources go through `ffmpeg`. FLAC/Opus audio is
encoded in-process.

## Usage

```bash
# Encode a video to .zmbc (zstd, recommended)
zmbc-encoder encode --from-video input.avi -o demo.zmbc

# Encode with zlib compression
zmbc-encoder encode --from-video input.avi -o demo.zmbc --mode zlib

# Opus audio instead of FLAC
zmbc-encoder encode --from-video input.avi -o demo.zmbc --audio-codec opus --opus-bitrate 160

# Inspect header + frame count
zmbc-encoder info -i demo.zmbc

# Verify integrity (CRC + full decode walk)
zmbc-encoder verify -i demo.zmbc
```

## Key flags

| Flag | Effect |
|---|---|
| `--mode zlib` | Zlib compression (legacy; zstd is the default) |
| `--audio-codec opus --opus-bitrate N` | Opus audio at N kbps (default: lossless FLAC) |
| `--keyframe-interval N` | GOP size in frames (default `0` = ~10 s, max 255) |
| `--zstd-level N` / `--zlib-level N` | Compression level |
| `--report path.html` | Self-contained HTML report with per-GOP stats |
| `--multi-res` | Keep each input's native resolution per GOP |
| `--loose-concat` | Coerce mismatched inputs to a common spec |

## Pipeline

- **Streaming** — one GOP in memory at a time; peak RSS bounded, no OOM on long captures
- **Parallel** — GOPs encoded in a thread pool; CPU-bound workloads scale with `$(nproc)`
- **From-video** — ZMBV `.avi` is demuxed + decoded natively (`zmbc-avi` + `zmbv-decoder`); any other input shells out to `ffmpeg`/`ffprobe`
