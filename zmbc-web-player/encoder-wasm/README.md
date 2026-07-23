# zmbc-web-encoder

In-browser `.zmbc` encoder — converts DOSBox AVI (ZMBV codec) to `.zmbc` entirely in the browser via WebAssembly.

Runs in a Web Worker so the UI stays responsive. Uses a streaming GOP pipeline: only one GOP of decoded frames lives in WASM heap at a time, so peak memory is bounded.

## API

```js
import init, { encode_avi_with_progress } from './pkg-encoder/zmbc_web_encoder.js';

await init();

// Encode with progress callback (fires per GOP)
const result = await encode_avi_with_progress(
  aviBytes,
  1,        // compression: 0 = zlib, 1 = zstd
  19,       // zstd level
  256,      // GOP size
  ({ gop, total_gops, pct }) => console.log(`GOP ${gop}/${total_gops} (${pct}%)`)
);

// result is a Uint8Array — the complete .zmbc file
```

## Build

```bash
wasm-pack build --target web zmbc-web-player/encoder-wasm
```

## Test

```bash
cd zmbc-web-player && pnpm pretest  # builds wasm
pnpm test                            # vitest + node wasm tests
```
