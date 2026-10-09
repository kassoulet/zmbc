# zmbc-web-player-shared

Shared TypeScript library consumed by `zmbc-web-platform`. Provides the decoder wrapper, WebGL renderer, audio sync, and UI components.

## Modules

| Module | Purpose |
|---|---|
| `decoder.ts` | Wraps the wasm `ZmbcWasmDecoder` — sequential decode, seek, GOP block fetch |
| `renderer.ts` | WebGL renderer with nearest-neighbor texture sampler |
| `shaders.ts` | GLSL fragment/vertex shaders for the WebGL pipeline |
| `audio.ts` | Web Audio API playback from per-GOP FLAC/Opus |
| `audio-sync.ts` | Frame-accurate A/V sync using the decoder's `last_audio_start_frame` |
| `fetch-policy.ts` | Streaming fetch policy (GOP batch sizing, read-ahead) |
| `thumbnail-grid.ts` | Scrubber previews from per-GOP AVIF thumbgrids |
| `pouet.ts` | Pouët.net production lookup |
| `theme.ts` | Light/dark theme support |

All format fields (bpp, dimensions, framerate) are derived from the `.zmbc` header — no hardcoded parameters.

## Build

No separate build step: `zmbc-web-platform` imports its TypeScript sources directly.
Run its own suite with `npm test`.
