# zmbc-avi

In-process AVI demuxer + content zoom detection, shared by the native `zmbc-encoder` and the browser `zmbc-encoder-wasm`.

## What's inside

- **`avi`** — RIFF/AVI chunk-level demux of a ZMBV video stream plus optional PCM audio (`AviReader`, `AviInfo`, `AudioInfo`). No ffmpeg.
- **`zoom`** — detects integer-zoom pre-scaled captures (e.g. 640×400 = 2× 320×200) from decoded frames, per GOP (`gop_integer_zoom_factor`, `detect_zoom`).

Pair it with [`zmbv-decoder`](../zmbv-decoder/README.md) to turn a DOSBox capture into raw frames. Compiles for `wasm32-unknown-unknown`.
