# zmbc-decoder-wasm

Wasm bindings for the `.zmbc` browser decoder. Compiles `zmbc-core` to `wasm32-unknown-unknown` via `wasm-bindgen`.

## API

```js
import init, { ZmbcWasmDecoder } from './pkg/zmbc_decoder_wasm.js';

await init();

// Full-file mode
const decoder = new ZmbcWasmDecoder(zmbcBytes);
const header = decoder.header;          // { width, height, pixel_format, frame_count, … }
const rgba = decoder.decode_frame(42);  // Uint8Array of width×height×4 RGBA bytes
const audio = decoder.last_audio;       // FLAC bytes from the current GOP

// Streaming mode (range-request one GOP at a time)
const decoder = ZmbcWasmDecoder.newStreaming(headerBytes, indexEntries);
decoder.decode_frame_block(fetchedBlockBytes);  // decode a GOP fetched via Content-Range

// Read footer index for random access
decoder.footer_index;  // [{offset, is_keyframe}, …]
```

## Build

```bash
wasm-pack build --target web zmbc-decoder-wasm
```

## Example

See [`examples/basic.html`](examples/basic.html) — a standalone HTML page that loads a `.zmbc` file, parses the header, decodes frames to a canvas, and plays them back at native framerate.

## Test

```bash
wasm-pack test --node -p zmbc-decoder-wasm
```
