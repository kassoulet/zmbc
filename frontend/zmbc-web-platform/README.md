# zmbc-web-platform

Browser-based `.zmbc` player — Vite + TypeScript shell that streams `.zmbc` files over range requests.

## Features

- **Browse & watch** — `manifest.json`-driven landing page with capture cards; deep-linkable `#/watch?id=...` / `#/watch?url=...` playback
- **Streaming** — fetches header → at-start index → nearest keyframe → forward decode via `Content-Range`. No full download.
- **Encoder** — in-browser AVI→ZMBC conversion via `zmbc-encoder-wasm` (Web Worker, progress bar, drag-drop)
- **Simple player** — minimal single-file player at `#/player?url=...`

## Quick start

The wasm packages are gitignored `file:` dependencies, so build them **before**
`npm ci` (needs `wasm-pack`):

```bash
cd frontend/zmbc-web-platform
npm run build:wasm         # decoder wasm → pkg/
npm run build:wasm-encoder # encoder wasm → pkg-encoder/
npm ci
npm run dev                # vite dev server on :5173
```

## Routes

| Route | What |
|---|---|
| `#/` | Browse landing page (catalog `manifest.json` from the media store) |
| `#/watch?url=...` | Full watch page with scrubber, audio, speed controls |
| `#/player?url=...` | Minimal player |
| `#/encode` | In-browser encoder (drag-drop AVI → .zmbc) |
| `#/upload` | Upload portal (when enabled) |
| `#/studio` | Metadata / thumbnail editor (when enabled) |
| `#/about` | About page |

Every routed view must release what it acquires on route change — see
[CONTRIBUTING.md → View teardown](../../CONTRIBUTING.md#view-teardown).

## Test

```bash
npm test            # vitest
npm run test:e2e    # playwright
```
