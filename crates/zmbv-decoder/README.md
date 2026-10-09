# zmbv-decoder

Self-contained decoder for the ZMBV bitstream (DOSBox's capture codec): keyframes plus delta / motion-vector frames, 8/15/16/24/32 bpp.

## What's inside

- **`Decoder`** — stateful; feed it every frame in order (delta frames reference the previous frame and the zlib window carries over).
- **`raw_to_rgba`** — expand a decoded frame (any bpp, with palette) to RGBA.
- **`Decoder::fmt_to_pixel_format`** — map the ZMBV format byte to a `zmbc_core::PixelFormat`.

Used by `zmbc-encoder` (native AVI ingest, no ffmpeg) and `zmbc-encoder-wasm` (in-browser encode), with [`zmbc-avi`](../zmbc-avi/README.md) for demuxing. Compiles for `wasm32-unknown-unknown`.
