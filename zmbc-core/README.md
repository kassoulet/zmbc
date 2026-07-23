# zmbc-core

Shared library for the ZMBC pipeline — container format types, header parsing, frame iteration, and the ZMBZ codec.

## What's inside

- **Container** — 40-byte self-describing header (`ZmbcHeader`), GOP blocks (`GopBlock`), legacy frame blocks (`FrameBlock`), footer seek index (`IndexEntry`, `Trailer`)
- **Codec** — Stateless `ZmbzDecoder` / `ZmbzEncoder` for keyframe + motion-vector / XOR-delta / raw-block encoding (bpp 8/15/16/24/32)
- **Readers** — `ZmbcReader` (sequential) and `SeekableZmbcReader` (footer-index random access)
- **Integrity** — CRC-32C per GOP + whole-stream CRC-32C in the footer trailer
- **Audio math** — `cumulative_samples()` for lockstep per-frame PCM boundaries from exact rational framerate

Compiles for `wasm32-unknown-unknown` (zstd with `features = ["wasm"]`).

## Quick start

```rust
use zmbc_core::{SeekableZmbcReader, ZmbzDecoder};

let file = std::fs::File::open("demo.zmbc")?;
let mut reader = SeekableZmbcReader::new(file)?;
let header = reader.header();

let mut decoder = ZmbzDecoder::new(header.width, header.height, header.pixel_format.bpp());
while let Some(block) = reader.next_frame()? {
    // decode frames from each container block
}
```

## Crate graph

This is the only library crate — every other Rust crate in the workspace depends on it.
