# zmbc-web-platform

Browser-based `.zmbc` player — Vite + TypeScript shell that streams `.zmbc` files over range requests.

## Features

- **Browse & watch** — `manifest.json`-driven landing page with capture cards; deep-linkable `#/watch?url=...` playback
- **Streaming** — fetches header → at-start index → nearest keyframe → forward decode via `Content-Range`. No full download.
- **Encoder** — in-browser AVI→ZMBC conversion via `encoder-wasm/` (Web Worker, progress bar, drag-drop)
- **Simple player** — minimal single-file player at `#/player?url=...`

## Quick start

```bash
cd zmbc-web-platform
npm ci
npm run build:wasm         # build the decoder wasm module
npm run build:wasm-encoder # build the encoder wasm module
npm run dev                # start dev server
```

## Routes

| Route | What |
|---|---|
| `/` | Browse landing page (from `public/manifest.json`) |
| `#/watch?url=...` | Full watch page with scrubber, audio, speed controls |
| `#/player?url=...` | Minimal player |
| `#/encode` | In-browser encoder (drag-drop AVI → .zmbc) |

## Test

```bash
npm test
```
