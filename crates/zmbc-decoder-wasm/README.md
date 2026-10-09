# zmbc-decoder-wasm

`wasm-bindgen` bindings that decode `.zmbc` in the browser: header + ZIDX parsing, streaming GOP decode to RGBA, and per-GOP audio (FLAC/Opus/PCM) hand-off.

The main export is `ZmbcWasmDecoder` (`new` for a whole buffer, `new_streaming` for range-fetched GOP batches), plus `validate_header_bytes` and `parse_metadata_json`.

## Build

```bash
wasm-pack build crates/zmbc-decoder-wasm --release --target web
# or, from frontend/zmbc-web-platform: npm run build:wasm   (→ pkg/)
cd crates/zmbc-decoder-wasm && wasm-pack test --node
```

Consumed by `frontend/zmbc-web-player-shared` (decoder wrapper) and `frontend/zmbc-web-platform`. `examples/basic.html` is a minimal standalone page.
