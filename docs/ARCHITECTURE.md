# ARCHITECTURE — ZMBC Video Platform

> The single picture of how the system hangs together, using the
> [`lowres.stream`](https://lowres.stream) deployment as an example.
> Aimed at engineers onboarding. For the wire-format byte-by-byte details
> see [`FORMAT.md`](FORMAT.md); for the external-dependency reference see
> [`DEPS.md`](DEPS.md); for standing up your own instance see
> [`DOWNSTREAM.md`](DOWNSTREAM.md); for the project intro see
> [`README.md`](../README.md).

**Downstream deployment:** The primary deployment of this platform is
**lowres** at [`lowres.stream`](https://lowres.stream) — a demoscene capture
gallery. The architecture described here is platform-generic; `lowres.stream`
hostnames are used throughout as a concrete deployment reference. The operator
tooling used to run `lowres.stream` (catalog sync and admin) is not part of
this repo.

---

## 1. What we're building, and what we're not

This repo provides a **1:1-pixel preservation playback platform** for
archiving DOSBox, Amiga, and arcade captures. The example deployment at
`lowres.stream` shows the system in action with a gallery of demoscene
captures. The architecture decision tree starts from one question:
**"can this capture round-trip through a standard container without
losing information?"** When the answer is no (and for 50.12 Hz / `pal8` /
`RGB555` it almost always is), we ship our own.

The architecture is intentionally narrow:

| We DO | We DO NOT |
|---|---|
| A workspace of small native Rust crates + two wasm crates (decoder + encoder) | Churn media in a different format through the pipeline |
| A container header that carries pixel format and exact framerate | Make the consumer pass `bpp` / `framerate` as out-of-band args |
| An exact rational framerate (`num`/`den`, never decimal) | Quantize `5012/100` to `50.000` and cause cumulative drift |
| A per-GOP continuous FLAC/Opus audio stream inline in the GOPBlock | Store audio and video in independent tracks and rely on the consumer to interpolate |
| A per-chunk CRC-32C (fourcc-chunked container) | Trust TCP / TLS / external `.sha256` sidecars for integrity |
| A seekable at-start index for range-request streaming | Charge consumers a full-file download |
| Range-request streaming in the browser player | Run a server at point of decode |
| Encode-time concatenation of multi-file captures into one `.zmbc` (per-GOP dimensions absorb resolution switches; `--loose-concat` re-encodes mismatched inputs, `--multi-res` keeps native resolutions per GOP) | Chain separate files at playback time or require playlist sidecars for multi-part captures |
| Native Rust + `wasm-bindgen` for the web player | Ship a Matroska / EBML parser to Wasm |

The non-goals list is part of the architecture — by rejecting chroma
subsampling, predicted-B frames, multi-track audio, real-time streaming,
and HW-accelerated decode, the binary stays small, the rule set stays
pedestrian, and the user's captures stay bit-identical every time.

---

## 2. The two codec stacks (intentional, not a bug)

The most important architectural fact about this project is that **two
different codecs live in it** and they are NEVER to be confused:

### 2.1 `zmbv` — the DOSBox codec (decode-only, input side)

DOSBox and FFmpeg write the ZMBV bitstream inside `.avi` captures. It is
stateful across a stream (one continuous zlib inflate window). This repo
only ever **decodes** it, as an encoder input:

- `crates/zmbc-avi` demuxes the AVI (and detects integer content zoom).
- `crates/zmbv-decoder` decodes the ZMBV keyframes and delta / motion frames
  to raw pixels.

Both are shared by the native encoder (`zmbc-encoder`) and the in-browser
encoder (`zmbc-encoder-wasm`), so ZMBV+PCM AVIs are transcoded in-process
without ffmpeg. The ZMBV bitstream itself never appears inside a `.zmbc`
file — the stateful-zlib stream cannot be placed inside the per-GOP ZMBC
container, so every frame is re-encoded.

### 2.2 `zmbz` — the planar+zstd codec (encode + decode)

- Lives in **`crates/zmbc-core/src/{decode.rs, encode.rs}`** as
  `ZmbzDecoder` / `ZmbzEncoder`. Container types (`ZmbcReader`,
  `ZmbcHeader`, `ZmbcIndex`) use `Zmbc` as the canonical name with `Zmbz*`
  backward-compat aliases. `ZmbzError` keeps `Zmbz` as the canonical name
  (shared codec+container error). Codec types (`ZmbzDecoder`, `ZmbzEncoder`)
  use the `Zmbz` prefix directly (no `Zmbc*` alias — the codec layer stays
  under `zmbz`).
- The "z" stands for "planar+zstd". Each GOP is **independently
  compressed** — one zlib or zstd stream per GOP (selected in the container
  header), no compressor state carried across GOPs.
- Keyframe body for byte-per-channel pixel formats (RGB888 / XRGB8888 /
  pal8) is **planar** with optional PNG-Sub pre-filter; delta frames carry
  block-grid deltas (`SKIP` / `MOTION_VECTOR` / `XOR_DELTA` / `RAW`) — see
  [`FORMAT.md`](FORMAT.md#inner-video-bitstream).
- This is the only codec that ever lives **inside** a `.zmbc` GOP block's
  video payload.
- The encoder + decoder live in `zmbc-core` so the wasm build gets them
  for free.

### 2.3 The split's implications

- A decoder for the `zmbz` codec **cannot** decode a DOSBox `b"ZMBV"`
  fourcc'd chunk; it will error on the very first byte.
- A decoder for the `zmbv` codec **cannot** decode a `.zmbc` video payload;
  it will error on the very first byte.
- Any tool that claims "real ZMBV" / "DOSBox ZMBV" / "private dialect"
  must use the matching decoder, or it is by definition wrong.
- The `zmbv` decoder is an encode-side dependency only; no player or
  inspection tool links it.

### 2.4 Codec vs orchestration — what "decoder.ts" actually is

A common onboarding question is: "Why is `frontend/zmbc-web-player-shared/src/decoder.ts`
so large if all the pixel decoding lives in Rust WASM?" The answer is
that `decoder.ts` is **not a decoder** in the codec sense — it's a browser
orchestration layer. The actual pixel-for-pixel decompression lives entirely
in Rust:

| Layer | File(s) | What it does |
|---|---|---|
| **True codec** | `crates/zmbc-core/src/decode.rs`<br>`crates/zmbc-core/src/encode.rs` | ZMBZ pixel decode/encode: zstd/zlib decompress, planar deplanarize, palette apply, delta apply (motion-vector / XOR / RAW / SKIP), raw-to-RGBA conversion. Nothing here touches the network, the DOM, or a Web Worker. |
| **WASM bridge** | `crates/zmbc-decoder-wasm/src/decoder.rs` | Stateful `ZmbcWasmDecoder` wrapper — exposes the codec to JS via `wasm-bindgen`. Manages seek-and-replay, per-GOP-dim tracking, single-frame memoisation. Transports raw bytes across the JS↔WASM boundary. |
| **WASM exports + test fixtures** | `crates/zmbc-decoder-wasm/src/lib.rs` | Test fixture generators (used by both native and WASM test targets), the free-function API exports, and the `validate_header_bytes` standalone wasm export. |
| **Browser orchestration** | `frontend/zmbc-web-player-shared/src/decoder.ts` | Everything **except** pixel decode — see breakdown below. |

**Breakdown of `decoder.ts` by category:**

| Category | Could it move to WASM? |
|---|---|
| HTTP Range-request I/O (`fetchRange`, `probeFileSize`, `ZmbcRemoteFile.open`) | **No** — WASM can't make HTTP requests |
| Header validation (`parseHeader`) — duplicated from Rust | **No** — used before the WASM module loads, so the streaming path reports header errors early |
| Index discovery — one Range read of the at-start `ZIDX` chunk right after the header (`fetchFooterIndex`) | **No** — the read is HTTP-driven without the full buffer |
| On-demand GOP fetching (`fetchFrameRange` — GOP-batched exact spans) | **No** — `fetch()` + `Content-Range` |
| Streaming state machine (`decodeFrameStreaming`, `_openStream`, `_pullBatch`, `_closeStream`, frame window) | **No** — async orchestration of browser primitives (fetch, postMessage, animation frames) |
| Prefetch scheduling (`_ensurePrefetchPipeline`, `_maybeRefill`, `refreshPrefetch`, `setFetchPolicy`) | **No** — fire-and-forget promises against the fetch pipeline |
| Worker proxy (`_callWorker`, message routing, transferable management, `_workerState`) | **No** — WASM can't create or manage Web Workers |
| Frame cache + audio state tracking (`_cachedFrameIndex`, `_lastAudio`, stashed GOP dimensions) | **Partly** — a single-frame cache also exists in WASM (`cached_pixels` in `decoder.rs`). The TS cache avoids re-entering WASM for repeated frame requests (e.g. scrubber idle). The stashed GOP dimensions (`_currentGopWidth`/`_currentGopHeight`) protect against a race where the background decode of the *next* GOP overwrites the getters while the player still serves frames from the *current* GOP — WASM has no concept of "stashed vs live" for async JS consumers. |
| Full-file load + streaming init (`load`, `loadFromArrayBuffer`, `loadStreaming`) | **Partly** — header validation is duplicated; the rest is fetch/worker orchestration |
| Public API (`decodeFrame`, `decodeFrameAt`, getters) | **No** — routes between worker, streaming, and full-file paths based on runtime state |
| Constants & inner-chunk flag introspection | Already mirrored — intentional cross-language test helpers |

**Key takeaway:** almost all of `decoder.ts` is browser orchestration that
**cannot** move to WASM (HTTP I/O, streaming state machine, Web Worker
proxy). The `parseHeader` function and constants are duplicated from Rust —
a deliberate tradeoff that lets the streaming path report meaningful errors
before loading the WASM module. The actual pixel decode is 0 lines of
TypeScript — it all happens in `crates/zmbc-core/src/decode.rs` +
`crates/zmbc-core/src/encode.rs`.

---

## 3. Workspace + crate graph

```mermaid
graph BT
    subgraph CORE["zmbc-core"]
        H["Header / GOPBlock / ZIDX index"]
        CODEC["ZmbzDecoder / ZmbzEncoder
(planar+zstd codec)"]
        READER["SeekableZmbcReader
(random access)"]
        WASM["Wasm-friendly zstd"]
    end

    ENCODER["zmbc-encoder
(native CLI)"] --> CORE
    ENCODER --> AVI["zmbc-avi
(AVI demux)"]
    ENCODER --> ZMBV["zmbv-decoder
(DOSBox ZMBV)"]
    ENCODER_WASM["zmbc-encoder-wasm
(wasm-bindgen)"] --> CORE
    ENCODER_WASM --> AVI
    ENCODER_WASM --> ZMBV
    PLAYER["zmbc-player
(egui native)"] --> CORE
    DECODER_WASM["zmbc-decoder-wasm
(wasm-bindgen)"] --> CORE
    INSPECT["zmbc-inspect
(native CLI)"] --> CORE

    style CORE fill:#1a1a2e,stroke:#e94560,stroke-width:2px
```

Per-crate one-liner:

| Crate | Outputs | Purpose |
|---|---|---|
| `zmbc-core` | (library) | The only crate both web and native binaries depend on. Owns the `.zmbc` container header / GOP block / index types, the ZmbzDecoder + ZmbzEncoder (planar+zstd codec), and a `SeekableZmbcReader` for index-based random access. The `zstd` dep gets the `wasm` feature on so this crate compiles unmodified for `wasm32-unknown-unknown`. |
| `zmbv-decoder` | (library) | Self-contained DOSBox ZMBV bitstream decoder (keyframes + delta/motion frames) — encoder input only. |
| `zmbc-avi` | (library) | In-process AVI demuxer + content zoom detection, shared by the native and WASM encoders. |
| `zmbc-integer-zoom` | (library) | Detects integer zoom scaling in captures by analysing pixel patterns. |
| `zmbc-encoder` | native CLI binary | `encode` (source video → `.zmbc`), `info` (header + frame count + seek-index dump), `verify` (integrity check), `tags` (metadata) and `thumbgrid`. Decodes ZMBV+PCM AVIs in-process; shells out to `ffmpeg` / `ffprobe` for other sources. Does the re-encode + per-GOP FLAC/Opus encoding in-process (no external audio binaries required). Opus compresses to between a third and half of FLAC's file size at transparent-quality encoding (128 kbps). |
| `zmbc-player` | native `egui` / `eframe` binary | Desktop viewer. 1:1 nearest-neighbor texture blitter, hot-keys M / O / B / T / P, ±10 page-step, `ZMBC_PLAYER_SCREENSHOT=1` headless backdoor. Drives `SeekableZmbcReader` for fast seek; cpal for PCM output; claxon for FLAC decode; `opus` crate for Opus decode. |
| `zmbc-decoder-wasm` | `.wasm` (via `wasm-pack`) | `wasm-bindgen` bindings exposing a stateful `ZmbcWasmDecoder` (keeps `ZmbzDecoder` warm across calls). Consumers (the Vite + TypeScript web shell in `frontend/zmbc-web-platform/`) range-request the header + at-start index + GOP blocks and feed them to the decoder. |
| `zmbc-encoder-wasm` | `.wasm` (via `wasm-pack`, wasm32 only) | AVI (ZMBV)→`.zmbc` conversion in the browser. Exposes `probe_avi()`, `probe_avi_details()`, `encode_avi()`, `encode_avi_with_progress()`, `encode_avi_with_audio_codec_quality_and_thumbgrid()` (the encode pass also returns the AVIF grid + poster) and the thumbnail renderers `render_zmbc_thumbgrid()` / `render_zmbc_poster()`. Lives outside the workspace (`Cargo.toml` has it in `exclude`); build via `wasm-pack build crates/zmbc-encoder-wasm`. |
| `zmbc-inspect` | native CLI binary | Analyzer for `.zmbc` files: `zmbc` (HTML report via `SeekableZmbcReader` + `ZmbzDecoder`), `validate`, `thumbgrid`, and `container` (the AV1 + Opus Matroska upload check). |

---

## 4. Service architecture

The project is organized as a handful of services that map to separate
hosts in production; in development they can all run locally:

| Service | Host (lowres.stream deployment) | Role |
|---|---|---|
| **farm** | `farm.local` | Optional batch encode pipeline + Pouët auto-discovery |
| **web-player** | `lowres.stream` | Static SPA: browse grid, watch page, in-browser encoder, standalone player, studio, upload portal |
| **media** | `media.lowres.stream` | S3-compatible object store for `.zmbc`, `.meta.json`, thumbnails |
| **API** | `api.lowres.stream` | One Cloudflare Worker (`worker-ts`, §4.5): email/password auth + JWT, presigned upload `PUT` (`/api/presign-upload`), upload validation + catalog write-through, catalog reads, admin, daily operator report |
| **db** | Cloudflare D1 | Serverless SQLite: users, catalog (source of truth), pending uploads, tombstones, rate limits, operator reports |

The Worker is the only **public** D1 client: D1 is reachable only from the
Cloudflare runtime through a binding — there is no browser-safe credential —
so the Worker owns every public query and no DB credential ever reaches a
browser.

### Data flow

```mermaid
flowchart LR
    subgraph SPA["lowres.stream (web-player SPA)"]
        BROWSE["Browse grid"]
        WATCH["Watch + player"]
        ENCODE["In-browser encoder"]
        UPLOAD["Upload portal (#/upload)"]
        STUDIO["Studio (#/studio)"]
    end

    WORKER["API Worker (worker-ts)
auth · presign · upload-complete
catalog · admin · daily report"]
    D1["Cloudflare D1
users · catalog · uploads
rate limits · reports"]
    MEDIA["Media bucket
.zmbc · thumbgrids"]
    FARM["Encode farm (optional)
.zmbc + .meta.json"]

    ENCODE -->|".zmbc"| UPLOAD
    UPLOAD -->|"POST /api/presign-upload"| WORKER
    WORKER -->|"presigned PUT URL"| UPLOAD
    UPLOAD -->|"PUT .zmbc + thumbgrid"| MEDIA
    UPLOAD -->|"POST /api/upload-complete"| WORKER
    WORKER -->|"R2 binding: validate header + index"| MEDIA
    WORKER -->|"D1 binding"| D1
    BROWSE -->|"GET /api/catalog"| WORKER
    MEDIA -->|"range requests"| WATCH
    FARM -->|"operator upload"| MEDIA
    STUDIO -.->|"CORS"| POUET["Pouët API
api.pouet.net"]
```

### How media reaches the browser

The **media** service is an object store, not an application, and the player
talks to it in one of two ways. Both are supported; the SPA bundle is identical
either way, and the choice is expressed entirely by whether
`ZMBC_MEDIA_BASE_URL` is set (see
`frontend/zmbc-web-platform/src/media-base.ts`).

1. **Reverse proxy** — nginx or Caddy serves the SPA and proxies
   `/lowres-stream/*` to the store. Media is same-origin,
   so no CORS is involved and media paths stay relative. This is what
   `examples/self-host/prod/` builds, and what the Vite dev server emulates.

2. **Static host, direct read** — the SPA is published to a static host
   (Cloudflare Pages, Vercel, Netlify, S3 website hosting) with no server in the
   path, and the browser reads media straight from the store's public base URL.
   The store must allow the site's origin in CORS **and** expose
   `Content-Range`, `Content-Length` and `Accept-Ranges`, or Range-based seeking
   breaks. The upstream `lowres.stream` instance uses this topology.

**Content-Security-Policy.** One policy (`frontend/zmbc-web-platform/scripts/csp.mjs`)
ships as the build-injected `<meta>`, the `_headers` literal and the nginx
`add_header`; where both header and meta apply, both are enforced. `script-src`
has no `'unsafe-inline'` and no nonce. Cloudflare's Web Analytics beacon is an
external script and is allowed by origin. Cloudflare **JS detections** (always on
under Bot Fight Mode) inject an inline per-request loader that only a
header nonce could admit, so it is CSP-blocked by design: JS detections are
treated as **off**. Turn off Bot Fight Mode (Security → Settings → Bot traffic →
"Bot fight mode") to stop the injection; enabling them for real needs a Worker
in front of `index.html` minting per-request nonces.

Nothing above is provider-specific: any S3-compatible store works for media, and
any static host works for the bundle. See `docs/DOWNSTREAM.md` §4.5 and §5 for
the per-provider details.

### 4.1 Farm — encode pipeline

The farm (`backend/zmbc-encode-farm/`) is a Python FastAPI application with
background workers that scan an incoming directory, auto-discover Pouët
metadata (from a local SQLite dump, not the HTTP API), and encode captures
through two optional pipelines (MKV for YouTube, ZMBC for the web player).
Multi-file captures get concatenated into a single `.zmbc` via the concat
worker. The farm writes `.meta.json` sidecar files and a global
`catalog.json` alongside the encoded outputs.

**Key characteristics:**
- No metadata editing UI — that's the studio's job
- Retains `/api/metadata/confirm` and `/api/metadata/retry` endpoints
  for Pouët ID → production assignment
- `settings.html` template for pipeline infrastructure config (zstd level,
  audio codec, worker count)
- Pouët lookups use a local SQLite dump of pouet.net with FTS5 full-text
  search

### 4.2 Web player — browse, watch, encode, studio

The web player (`frontend/zmbc-web-platform/`) is a Vite + TypeScript shell that
consumes the `.wasm` decoder. In the `lowres.stream` deployment it serves
from `https://lowres.stream`; downstream operators can deploy it at any
domain. Routes:
- `#/` — browse grid, reads the catalog
- `#/watch?url=...` or `#/watch?id=...` — playback page with WASM decoder
  + WebGL renderer (id is the stable catalog id from the catalog API;
  `?url=` remains for direct links)
- `#/encode` — in-browser AVI→ZMBC encoder (Web Worker)
- `#/studio?url=...` or `#/studio?id=...` — metadata editing (see §4.3)
- `#/upload` — upload portal
- `#/player` — standalone player for direct `.zmbc` URL input, and for a
  Matroska AV1 + Opus rendition (see above)

**Key characteristics:**
- Range-request streaming of `.zmbc` files from the media server
- An **AV1 + Opus Matroska** rendition plays in the same page: `#/player?url=…`
  sniffs the container's magic bytes, and a browser-side demuxer
  (`zmbc-web-player-shared/src/mkv-demux.ts`) feeds `VideoDecoder` — and the
  Opus path the player already has — one `Cluster` per range request (a
  cluster the cue index brackets is read in one request, header and all; the
  64-byte header probe covers what the index cannot bound — `docs/PERF.md`
  §8), into the shared renderer/timeline.
  Without WebCodecs AV1 the same URL is played by a native `<video>` instead.
  A catalogued AV1 rendition (`mediaType: "av1_mkv"`) reaches this page
  through the same browse/watch routes as a `.zmbc`; it is listed only when the
  upload staged its thumbgrid sidecars
- The upload portal produces the **AV1 + Opus Matroska** rendition in two
  cases, by default (a deployment that would ship nothing but lossless
  `.zmbc` — transcoded at zstd level 6 with Opus at 128 kbps, quick to make in
  the browser — turns it off with `ZMBC_AV1_ENCODE=0`): when an AVI's input
  video bitrate is at or above the configured threshold
  (`ZMBC_AV1_THRESHOLD_BPS`, default 2 Mbps — a lossless `.zmbc` is sub-optimal
  there, so the HQ AV1 rendition is encoded up front and the pre-encode screen
  names the threshold), or when an AVI transcodes to a `.zmbc` over the served-size budget
  (`ZMBC_AV1_BUDGET_BYTES`, default 200 MiB): the wasm encoder's
  `AviFrameSource` hands out RGBA frames plus their per-frame PCM, WebCodecs
  `AudioEncoder` encodes Opus in the encode worker while a pool of workers
  encodes whole AV1 GOPs in parallel (one worker per GOP, each running the
  bundled wasm rav1e encoder; sized to the machine's cores minus two — the
  encode worker itself and the page — capped at six; chunks are muxed back in
  timestamp order; a browser that cannot give two workers an encoder falls
  back to one thread), and
  `zmbc-web-player-shared/src/mkv-writer.ts` muxes the file (SeekHead, Info,
  Tracks, keyframe-aligned Clusters, Cues). Video is **10-bit 4:4:4 High
  profile** (`AV1_QUANTIZER` is the q96 quality floor) with rav1e rate control
  targeting **3.8 Mbps mean and under 7.6 Mbps peaks** over a one-second reservoir
  (`AV1_BITRATE_KBPS`, `AV1_MAX_BITRATE_KBPS`, `AV1_RATE_CONTROL_WINDOW_SECS`,
  speed preset 6), so single-pixel
  pixel-art chroma survives and the quantiser keeps ten bits of precision;
  audio is Opus at 128 kbps. WebCodecs
  cannot encode 10-bit AV1 in any shipping browser, so the upload page always
  uses the wasm rav1e encoder (`av1WasmEncodeSupported()`); the 8-bit
  WebCodecs path remains for callers that do not pass a wasm factory. Decode
  coverage follows the browser: software dav1d decodes profile 1, some
  hardware AV1 decoders do not, and the player falls back to a native `<video>`
  when WebCodecs rejects the profile. A WebCodecs *decoder* may have no
  profile 1 either (it accepts `av01.0.*`, rejects `av01.1.*`), so for a 4:4:4
  stream the player decodes with dav1d compiled to wasm instead
  (`zmbc-web-player-shared/src/av1-wasm-video.ts`: a `VideoDecoder`-shaped
  shim over a decode worker, lazy-loaded so browsers that decode natively
  never download it; built from `wasm-dav1d/` with both bit depths and
  committed as `src/dav1d/dav1d.{js,wasm}` — rebuild with `npm run build:dav1d`
  in that package, which needs emsdk). The wasm decoder handles 8-, 10- and
  12-bit 4:4:4; any other stream still goes to the native `<video>` fallback.
  A browser that cannot decode profile 1 skips its in-browser decode check —
  it cannot decode what it just encoded.
  The AV1 encode happens in the browser and nowhere else — there is no
  server-side encoder — so a bitrate-selected AV1 source is transcoded only
  where the bundled wasm rav1e encoder can run
  (`av1WasmEncodeSupported()`); everywhere else Transcode is disabled with an
  explanation, and an over-budget `.zmbc` keeps its `.zmbc` with a warning.
  Shared decoder/renderer library in
  `frontend/zmbc-web-player-shared/`
- Every routed view registers a `__<view>Cleanup` on its container (detaches
  window/document listeners, frees wasm-bindgen objects), enforced by
  `tests/view-cleanup-convention.test.ts`
- Desktop player (`crates/zmbc-player/`) is a separate native egui binary

### 4.3 Studio — metadata editing

The studio (`#/studio` route) is the place where users edit video metadata,
search Pouët, pick thumbnails, and save `.meta.json` sidecars.

**Key characteristics:**
- Queries the Pouët API directly from the browser (client-side,
  with CORS-aware graceful fallback)
- Downloads `.meta.json` files that users place alongside their `.zmbc`
  files on the media server
- Pouët search + thumbnail generation are fully client-side

### 4.4 Media — static file storage

The media server (serving as `media.lowres.stream` in the lowres.stream
deployment, or any S3-compatible bucket) hosts `.zmbc` files,
`.meta.json` sidecars, thumbnails, and the catalog manifest.

**Key characteristics:**
- Requires `Range` request support for streaming
- Written to local disk by the farm (batch encode outputs) and uploaded by
  the operator, or written directly by the upload portal
- The upload portal (`#/upload`) uses presigned POST to write to the store
  in local dev (`backend/zmbc-s3-presign`); with the Worker it is a
  presigned `PUT` (§4.5)
- A transcode can keep the capture it was made from: `<stem>-source.avi`
  beside the video (one `<stem>-source-<n>.avi` per part for an upload joined
  from several AVIs), so the encoding can be redone later — a lower bitrate,
  a newer AV1 encoder — without asking the uploader for the file again. On by
  default on the upload page (the "Keep the .avi" box), best-effort: the
  rendition is catalogued whether or not the capture made it. Nothing serves
  it to a reader; it is not a video kind, and the Worker signs it only as a
  sidecar of a video the caller owns (`kind: 'source'`, capped at 2 GiB — the
  upload page's own transcode limit — rather than the 1 GiB rendition cap).

### 4.5 API Worker — `worker-ts` (live)

The production API is one Cloudflare Worker (`worker-ts/`, script
`lowres-stream`, on `api.lowres.stream`) bound to a D1 database and an R2
media bucket.

- **Identity.** A user is identified by a username, unique case-insensitively
  (`idx_users_name`, `COLLATE NOCASE`; a taken name answers 409). `user_id` is
  an opaque `u` + 8 hex handle used in keys and URLs.
- **Session.** Login/register set an HttpOnly cookie
  `__Host-zmbc_session` (`Secure; HttpOnly; SameSite=Strict; Path=/`, no
  `Domain` → host-only on `api.lowres.stream`, `Max-Age` = the 7-day JWT TTL;
  in `ENVIRONMENT=development` it is a plain `zmbc_session` without `Secure`,
  because a browser rejects a `__Host-`/Secure cookie over the plain-HTTP LAN
  origin the dev stack is reached on);
  the response body carries the user, never the token. `lowres.stream` and
  `api.lowres.stream` are same-site, so the SPA's `credentials: 'include'`
  fetches send it. The SPA holds no token (a stale `zmbc-auth-token` in
  localStorage is deleted on load) and learns its identity from
  `GET /api/auth/me` (`{id, name, email, admin}`), cached in memory only; any
  401 drops it. Logout (`POST /api/auth/logout`) bumps `token_version`
  (revoking every session) and clears the cookie. `Authorization: Bearer`
  is still accepted for non-browser tooling.
- **CSRF / CORS.** The cookie authenticates a GET/HEAD from anywhere it is
  sent, but a state-changing request only when it carries an allowlisted
  `Origin` (exact match; a missing Origin does not count) — enforced once in
  `authenticate()`, which every mutating route goes through; `verifyCSRF`
  also rejects a mismatching Origin/Referer, login and register included.
  The request's own origin is always accepted for the same-host Pages
  Functions deployment (SPA and API on one `*.pages.dev` host), so a staging
  or preview hostname needs no enumeration — a browser cannot forge `Origin`
  cross-site, and the separate Worker (cross-origin) still uses the explicit
  allowlist.
  CORS answers allowlisted origins only, always with the exact `Origin` and
  `Access-Control-Allow-Credentials: true`, never `*`. Local dev: vite
  `localhost:5173` → `wrangler dev` `localhost:8787` (with
  `ENVIRONMENT=development`) is same-site, and Chromium accepts a `Secure`
  `__Host-` cookie on `http://localhost`; other browsers may drop it — then
  use Chromium or `wrangler dev --local-protocol https`. Use `localhost` (not
  `127.0.0.1`) on both sides, or the two are cross-site.
- **Upload keys** are server-derived: `{prefix}u/<user_id>/<6 hex>-<name>.zmbc`.
  A drawn key that was ever granted or catalogued is redrawn, never reused.
  Older keys of the form `u/user_<32 hex>/<uuid>-…` stay valid.
- **Upload validation.** `/api/upload-complete` only accepts a key granted to
  the caller, parses the uploaded file's header and at-start index from R2,
  verifies the chunk CRCs, and takes every count (GOPs, frames, dimensions)
  from the file — never from the request body — before writing the catalog
  row.
- **Schema.** `docs/schema.sql` is the full schema (= `migrations/0000_baseline.sql`
  + every later migration, test-enforced); changes ship as numbered files in
  `worker-ts/migrations/`, applied by the deploy workflow with
  `wrangler d1 migrations apply <database> --remote`.
- **Modification trail** (`src/audit.ts`, D1 `audit_log`, migration 0013): one
  row per change — upload, metadata edit (per-field old → new), visibility,
  delete (with the trashed keys), admin and account actions, and the
  operations an external catalog poller pushes through D1. `audit()` is
  best-effort by contract: a failed row is logged, never surfaced as a failed
  upload or edit. Read it with `GET /api/admin/audit[?key=…&limit=…]`
  (admin-only); rows older than 180 days are pruned with the daily job.
- **Watch telemetry** (`src/watch.ts`, D1 `watch_events`, migration 0016): the
  web player posts one event per playback start to `POST /api/watch` —
  origin-checked and rate-limited per network, because most viewers are
  anonymous. Each row carries the video's object key, the session account when
  there is one, and the client address; the admin Stats tab shows the totals
  and the trace (`GET /api/admin/watch`, admin-only). The Worker stamps each
  event with the catalogued video's runtime, so watch time is a server-side
  sum — the client reports no duration and sends no second request. Raw
  addresses are personal data, so rows are pruned after 180 days with the same
  daily job.
- **Daily operator report** (`src/report.ts`, Cron Trigger `0 6 * * *`): sweeps
  the bucket against the catalog — **orphans** (objects that are no catalogued
  `.zmbc`, sidecar, thumbnail, manifest or in-flight upload) and **missing**
  (catalogued, no object); report only, never deletes — plus a digest of new
  users / videos / removals. Stored in D1 `operator_reports`, shown on the
  admin Stats tab (`/api/admin/report`), mailed via the `DIGEST_EMAIL` Email
  Routing binding when enabled.
- **Operator tooling.** Operator-only tools (outside this repo) may run the
  same SQL against D1 through the Cloudflare REST API with operator
  credentials. They never create or migrate the schema; the Worker remains
  the only public client.

---

## 5. The `.zmbc` container at the architecture level

A `.zmbc` file is a **fourcc-chunked stream**: a `"ZMBC"` header chunk, then
the at-start `"ZIDX"` seek-index chunk, then a sequence of `"GOP\0"` chunks
(one per GOP, each carrying keyframe + N − 1 deltas behind a 28-byte lead-in,
with one continuous FLAC/Opus audio stream), with an optional `"META"` chunk
appended after the GOPs. No boxes, no matryoshka layers — each chunk is a
12-byte envelope (`fourcc | length | CRC-32C`) with skip-by-length forward
compatibility. The full byte layout is in [`docs/FORMAT.md`](FORMAT.md); at
the architecture level only the **boundaries** matter:

```mermaid
block
    block["Header"]
        columns 4
        Magic("ZMBC") Version("1") Width Height
        PixelFormat("pal8/RGB555/...") Compression("zlib/zstd") AudioCodec("None/FLAC/Opus/PCM") AudioChannels
        AudioBitsPerSample AudioSampleRate FramerateNum FramerateDen FrameCount
        Flags DisplayAspectRatio GopCount("u24")
    end

    block["ZIDX Index (at start)"]
        columns 1
        IndexContent["u32 LE entry_count + M × 5-byte entries
u32 size | u8 frame_count"]
    end

    block["GOPBlock (one per GOP)"]
        columns 2
        LeadIn["28-byte lead-in"]
        LeadInContent["flags +
gop_video_compressed +
gop_video_uncompressed +
keyframe_decompressed +
frame_count +
gop_audio_compressed +
gop_audio_uncompressed +
gop_width + gop_height + gop_par"]
        VideoPayload["gop_video_payload
(zlib/zstd stream across K frames)"]
        AudioPayload["gop_audio_payload
(continuous FLAC/Opus stream)"]
    end

    More["... M GOPBlocks total ..."]

    block["META (optional, appended after GOPs)"]
        columns 1
        MetaContent["null-separated name=value pairs"]
    end
end
```

The index chunk sits immediately after the `"ZMBC"` header chunk (reserved at
encode time, rewritten in place at finalize) so header + index arrive in one
read. GOP frame counts are one byte per entry (GOPs cap at 255 frames); the
GOP stream end is derived from the Σ of entry sizes, and the `"META"` chunk is
appended after the GOPs.

Two things are worth flagging that don't show in the diagram:

1. **No track IDs, no presentation timestamps.** Audio is locked to its
   video frame by the deterministic floor math `floor((n+1)·R) − floor(n·R)`
   from the header's exact rational framerate. The GOP's audio is one
   continuous FLAC/Opus stream inside the same GOPBlock as its video;
   per-frame PCM boundaries are mathematically derived, not stored on disk.
   A/V sync is impossible to lose.
2. **One compression stream per GOP.** Each GOP's video is **one** zlib or
   zstd stream (selected by the header's `CompressionType` byte) spanning
   the K-frame GOP, so the compressor's dictionary amortises across the GOP;
   audio is one FLAC/Opus stream spanning the GOP's full PCM. A seek to a
   GOP boundary is one decompression of each; intra-GOP seek walks bytes
   from the per-GOP stream rather than from frame 0. This is what lets the
   seekable reader jump to an arbitrary GOP without a session setup.

### 5.1 Peak decode memory formula

Users can estimate the memory needed to decode and play a `.zmbc` file
from header fields alone — no need to decompress the file first.

> **GOP lead-in size:** The GOP lead-in is 28 bytes, 29 with the per-GOP
> pixel format byte, 43-byte with the optional per-GOP time/audio block
> (28 + 15), or 44 with both.

> **Multi-resolution note (`--multi-res`):** When a `.zmbc` carries per-GOP
> dimensions that differ from the header's `max(w)/max(h)`, the decoder must
> size its `ZmbzDecoder` from each GOP's own `gop_width`/`gop_height`, not
> the header. The player (`PlayerApp::new`) sizes the initial decoder +
> texture from the first GOP's dimensions and re-sizes when a GOP with
> different dimensions is encountered. The `verify` subcommand creates a
> fresh `ZmbzDecoder` per GOP block; using header dimensions for a smaller
> GOP would false-FAIL (output pixel count mismatch).

The formula is implemented as a library function:
[`crates/zmbc-encoder/src/estimate.rs`](../crates/zmbc-encoder/src/estimate.rs)
exposes `pub fn estimate_peak_memory(…) -> MemoryReport` with an
`ESTIMATOR_VERSION` constant (currently `1`) that is bumped when the formula
changes. The `encode --report` output includes an "Estimated peak decode
memory" subsection rendering the full breakdown via `MemoryReport::rows()`.
For per-GOP statistics (when `HeaderFlags` bits 3/4 are set), the estimator
uses piecewise-max-over-GOPs so the worst-case GOP drives the peak.

#### Streaming decoder (default path)

Every decode call site routes through `zmbc-core::decode::GopStreamDecoder`.
Peak video memory is strictly `O(W × H × bppb)` regardless of `K` — there is
no `K × framebuffer` term. The per-format profile is:

| Format | Delta Steady State (K−1 calls per GOP) | Keyframe Transient (first yield per GOP) |
|---|---|---|
| **pal8** | `5×` source-framebuffer (`1× prev + 4× RGBA`) | `5×` (matches delta — body drops before `raw_to_rgba`) |
| **RGB555/565** | `3×` (`2× prev + 4× RGBA`, 2bpp units) | `3×` (matches delta — direct `copy_from_slice`) |
| **RGB888** | `~2.3×` (`3× prev + 4× RGBA`, 3bpp units) | `~3×` (transient: `planes + deplanarize` coexist with `prev_frame`) |
| **XRGB8888** | `2×` (`4× prev + 4× RGBA`, 4bpp units) | `~2.75×` (transient: `planes + deplanarize` coexist with `prev_frame`) |

The streaming path's `~2× framebuffer` shorthand describes **only the
XRGB8888 delta steady-state corner** — the worst case is pal8 at `5×`
source-framebuffer, and the planar formats (RGB888, XRGB8888) briefly
overshoot the delta peak by `0.67–0.75×` during the keyframe's
de-planarization. See `zmbc-core::decode::GopStreamDecoder`'s
`## Peak-memory accounting` section for the arithmetic derivation per
code path. At 640×480, peak video is ~1.5–3.4 MB across formats, versus
hundreds of MB for a whole decoded GOP. The audio ring buffer term (below)
still applies.

#### Bulk-decode path formula

The formula below models a bulk decode that materialises a whole GOP
(`K` decoded frames) at once. No player does this any more, but
`estimate_peak_memory` still returns it as a worst-case pre-flight budget
for callers that need one.

**Formula (all components in bytes):**

| Component | Formula | Derivation |
|---|---|---|
| **Frame RGBA** | `W × H × 4` | `width` × `height` × 4 (always RGBA8888 output). One frame always resident as the front-buffer display surface. |
| **GOP cache front** | `W × H × 4 × K` | Same per-pixel cost, multiplied by `K` = max `frame_count` field across all GOP lead-ins (i.e. the largest GOP in the file). |
| **GOP cache back** | `W × H × 4 × K` | Same size when double-buffer prefetch is active (background decode). Zero when prefetch is disabled. |
| **Audio ring buffer** | `rate × ch × 2 × 10` | `audio_sample_rate` × `audio_channels` × 2 (s16le) × 10 seconds. Bounded by cpal's negotiated output rate; always allocated when audio is present (`AudioCodec ≠ None`). When the per-GOP time/audio block is present, `rate`/`ch` are the max over all GOPs' `gop_audio_sample_rate`/`gop_audio_channels` — equal to the header's value for a conformant writer (the encoder always emits uniform values; `verify`'s audit catches a non-conformant one). |
| **Decoder scratch** | `max(keyframe_decompressed)` | Largest `keyframe_decompressed` field across all GOP lead-ins — the decompressed keyframe body (planar + optional palette). Small relative to the GOP cache — typically a single frame's worth of raw pixels plus 769 bytes of overhead. |
| **Seek index (ZIDX)** | `4 + num_gops × 5` | At-start chunk: 4-byte count prefix + 5 bytes per GOP entry (u32 size + u8 frame_count). Negligible — even 100,000 GOPs ≈ 490 KiB. |
| **Wasm heap (web only)** | `≈ 2 MiB` overhead | The compiled `zmbc-core` Wasm binary. Not derivable from the header; add as a constant when targeting the browser player. |

**Total (desktop, single-buffer):**

```
peak ≈ W × H × 4 × (1 + K)                    ← video
      + rate × ch × 2 × 10                    ← audio
      + max(keyframe_decompressed)             ← scratch
      + 4 + num_gops × 5                       ← index
```

**Total (desktop, double-buffer):**

```
peak ≈ W × H × 4 × (1 + 2K)                   ← video (front + front-cache + back-cache)
      + rate × ch × 2 × 10                    ← audio
      + max(keyframe_decompressed)             ← scratch
      + 4 + num_gops × 5                       ← index
```

**Worked example (bulk-decode path) — 640×400 pal8, 48 kHz mono, 255-frame GOPs, double-buffer:**

```
frame_rgba       = 640 × 400 × 4         =   1,024,000 B  ≈   1.0 MiB
gop_cache_front  = 640 × 400 × 4 × 255   = 261,120,000 B  ≈ 249.0 MiB
gop_cache_back   = 640 × 400 × 4 × 255   = 261,120,000 B  ≈ 249.0 MiB
audio_ring       = 48000 × 1 × 2 × 10    =     960,000 B  ≈   0.9 MiB
keyframe_scratch = 640 × 400 × 1 + 769   =     256,769 B  ≈   0.2 MiB
zidx_index       = 4 + 100 × 5           =         504 B  ≈   0.0 MiB
──────────────────────────────────────────────────────────────────
peak ≈                                                    ≈ 500 MiB
```

> **Bulk decode: the GOP cache is the dominant term.** At 640×400 with
> K=255, the double-buffer GOP cache alone is ~498 MiB; halving the keyframe
> interval roughly halves peak memory.
>
> **Streaming decode: K is decoupled from peak memory.** Under
> `GopStreamDecoder`, peak is capped at `O(W × H × bppb)` per the per-format
> table above — worst case `5×` for pal8. `K` still dictates seek
> granularity and compression efficiency, but the Wasm heap fits comfortably
> regardless of K. See the `## Peak-memory accounting` section on
> `zmbc-core::decode::GopStreamDecoder` for the per-format derivation.

---

## 6. Data-flow paths

The architecture unfolds into a few distinct end-to-end flows. Drawing
each is the fastest way to see where the boundaries are and where
bugs / cleanup work belong.

### 6.1 Encode: source → `.zmbc`

```mermaid
flowchart LR
    SOURCE["Source Video
(.avi/.mp4/.mkv)"] --> DEMUX{"ZMBV+PCM AVI?"}
    DEMUX -->|"yes"| INPROC["zmbc-avi + zmbv-decoder
(in-process)"]
    DEMUX -->|"no"| FFMPEG["ffmpeg
(decode + probe)"]
    INPROC --> AUDIOENC["Audio encode
(FLAC/Opus)"]
    INPROC --> ZMBZ["ZmbzEncoder
(planar+zstd codec)"]
    FFMPEG --> AUDIOENC
    FFMPEG --> ZMBZ
    AUDIOENC --> WRITER
    ZMBZ --> WRITER["ZmbcWriter"]
    WRITER --> HEADER["Header"]
    WRITER --> ZIDX["[ZIDX Index] (reserved at start,
rewritten in place)"]
    WRITER --> BLOCKS["[GOPBlocks ...]"]
    HEADER --> OUTPUT["demo.zmbc"]
    ZIDX --> OUTPUT
    BLOCKS --> OUTPUT
```

Key facts:

- ZMBV+PCM AVIs are decoded in-process; other sources go through ffmpeg,
  which runs **outside** the Rust process (the encoder shells out).
- The ZMBC re-encode is mandatory — the codec on disk is always the
  project's own, never a verbatim DOSBox bitstream.
- Audio is sliced per frame exactly (`floor((n+1)·R) − floor(n·R)`, the
  rational-framerate audio sample math) — never a rounded fixed per-frame
  sample count.
- The encoder streams: it processes one GOP at a time via an `ffmpeg` pipe,
  so long captures never have to fit in memory.
- **Multi-input concat:** `--from-video` is repeatable. Both concat modes
  (auto-detected sequences AND explicit `--concat`) use per-GOP variants:
  mismatched (width, height, pixel_format, framerate) are tolerated — each
  GOP keeps its own native resolution + pixel format (header stores max
  dims + greedy-max pixel format; per-GOP `gop_width`/`gop_height` +
  `gop_pixel_format` byte), and mismatched framerates keep each GOP's own
  cadence (header states the first input's rate). Audio must still match
  (one audio stream per file). `--loose-concat` re-encodes every input to
  the first input's spec (per-input ffmpeg invocation with pix_fmt + scale,
  header keeps the first input's dims). The encoder flushes the pending
  GOP at each input boundary so input N+1 starts a fresh keyframe. The
  worker channel carries
  `(seq, gop_width, gop_height, pixel_format, frames, audio)` per GOP.

### 6.2 Desktop playback: `.zmbc` → screen

```mermaid
flowchart LR
    ZMBC["demo.zmbc"] --> READER["ZmbcReader"]
    READER --> SEEK["SeekableZmbcReader
seek_to_frame"]
    SEEK --> STREAM["GOP block stream"]
    STREAM --> DECODE["ZmbzDecoder::decode
(video payload)"]
    DECODE --> RGBA["RGBA8888
per frame"]
    RGBA --> TEXTURE["egui::ColorImage +
TextureHandle
(nearest-neighbor)"]
    TEXTURE --> SCREEN["Screen"]
    RGBA --> CPAL["cpal PCM output
(claxon/opus → FLAC/Opus → PCM)"]
```

Hot-keys (M / O / B / T / P / ±10 / Screenshot env) live in
`crates/zmbc-player/src/main.rs`. The seekable path uses the seek index to
jump to the nearest prior keyframe, then decodes forward — never from
frame 0, never based on `frame_count` alone.

### 6.3 Web playback: `.zmbc` → browser canvas

```mermaid
flowchart TD
    OPEN["ZmbcRemoteFile.open
ONE Range request: header + at-start index + first GOP blocks"] --> SIZE["Content-Range → total size
(response doubles as Range-support probe)"]
    SIZE --> PIPE["_ensurePrefetchPipeline
≥2 undecoded GOPs cached or in flight"]
    PIPE --> FETCH["fetchFrameRange
ONE exact GOP-aligned span
≥2 GOPs · 1 MiB floor · 8 MiB cap"]
    FETCH --> GOP["_gopBuffer
byte-bounded LRU of fetched blocks"]
    GOP --> DECODE["Streaming decoder
per-GOP decode → RGBA8888"]
    DECODE --> RGBA["RGBA8888
→ Uint8Array"]
    RGBA --> WEBGL["WebGL
nearest-neighbor sampler"]
    WEBGL --> CANVAS["Canvas"]
```

> **Fetch model (streaming — the default path).** Range-request streaming is
> the web player's normal mode. `ZmbcRemoteFile.open()` issues ONE initial
> `Range` request covering the header, the at-start index and the first GOP
> blocks; the same response doubles as the Range-support probe and reports
> the total file size via `Content-Range` (its surplus is retained as
> `_initialChunk`, so the first GOP batch never re-downloads it). A server
> that ignores `Range` and answers with the whole file (HTTP 200) is refused.
> Every subsequent read goes through `fetchFrameRange`, which fetches ONE
> exact GOP-aligned byte span covering at least `MIN_UNDECODED_GOPS` (2)
> GOPs, grown to the 1 MiB `MIN_BATCH_FETCH_SIZE` floor when two GOPs total
> less, capped at `MAX_BATCH_FETCH_BYTES` (8 MiB) — no fixed-size grid
> alignment, so a request is never smaller than 1 MiB and never wastes bytes
> on alignment padding. The prefetch pipeline (`_ensurePrefetchPipeline`)
> refills that span whenever fewer than 2 undecoded GOPs are cached or in
> flight, and fetched blocks live in the byte-bounded `_gopBuffer` LRU so
> seeking back into a recently-played block costs no HTTP request. A
> seek-miss (`decodeFrameAt`) fetches a fresh GOP-aligned span through
> `_fetchBlockBatch`. `bpp` comes from the file header
> (`bppFromPixelFormat`), not a hardcoded constant. The full-file path
> survives only for `loadFromArrayBuffer()` (a file already in memory, e.g.
> drag-and-drop).

### 6.4 Inspection: `.zmbc` → HTML report

```mermaid
flowchart LR
    subgraph DECODE["Decode"]
        M1["SeekableZmbcReader + ZmbzDecoder"]
    end

    subgraph REPORT["Report Generation"]
        SCAN["scan_zmbc()"]
        HTML["render_html
(embeds base64 PNG snapshots)"]
    end

    INPUT["demo.zmbc"] --> M1
    M1 --> SCAN
    SCAN --> HTML
    HTML --> OUT["demo.report.html"]

    style DECODE fill:#16213e,stroke:#0f3460
    style REPORT fill:#0f3460,stroke:#533483
```

The `zmbc` subcommand emits a single self-contained HTML report with
frame-size distribution charts, decoded snapshots (as base64-embedded
PNG), and CRC verification.

### 6.5 Thumbnail grids — 4:3 cell rendering

> **Player vs thumbnails.** Thumbnails always stretch to a fixed 4:3 cell
> (below). The web *player* follows the header's `display_aspect_ratio`
> instead: `PAR_4_3` stretches rows by 1.2 (320×200 → 4:3), `PAR_SQUARE`
> shows stored pixels, and the viewer can force square pixels with the
> 4:3 / 1:1 toggle (`Renderer.setPixelAspect`, `display-controls.ts`).

Thumbnail contact sheets are generated in four places, all sharing one
rendering rule so the studio slider, browse cards, and moderation view
agree on what a GOP looks like:

- **Encode-time** (`zmbc-encoder encode --thumbgrid`) — the
  `<stem>-thumbgrid.avif` contact sheet (fixed geometry: 8 columns × N
  rows of 160×120 cells, at most 64 cells — every GOP up to 64, else
  every Nth keyframe (stride = ceil(gop_count/64), ending on the final
  GOP's keyframe); no `layout.json`) and the
  `<stem>.thumb.avif` card (fixed 4:3 320×240 stretch) are written
  next to the output, and `thumbnail_frame=<N>` is stamped into the file's
  META chunk.
- **Upload page** (`zmbc-encoder-wasm`, driven by `encode-worker.ts` /
  `upload.ts`) — the browser-side mirror of `zmbc-inspect thumbgrid`: same
  keyframe early-stop, bilinear cells and fixed geometry. An AVI transcode
  captures each sampled GOP's keyframe as the encode pass runs
  (`encode_avi_with_audio_codec_quality_and_thumbgrid`) and composes the grid
  + poster from the frames already in memory at the end — no second parse of
  the finished `.zmbc`, and byte-identical to `render_zmbc_thumbgrid` /
  `render_zmbc_poster` over it. Direct `.zmbc` uploads (and the worker's
  `{type:"thumbgrid"}` render request) still call those renderers, which
  decode only the sampled keyframes; a direct upload renders in a
  one-off worker in parallel with the `.zmbc` upload (≤ 1 GiB — larger
  files keep the relay's grid, since the upload page never materialises
  multi-GB files). Real AVIF via Rust ravif in every browser (canvas
  AVIF export doesn't exist in Chromium/Firefox). The grid is uploaded
  as `<stem>-thumbgrid.avif` right after the `.zmbc` (overwriting the
  relay's grid), so the studio thumbnail picker / watch scrubber /
  browse cards have thumbnails the moment the post-upload redirect
  lands — no server-side wait; the transcode result card previews the
  exact grid uploaded. The browser's AV1 + Opus MKV path does the same
  during its WebCodecs encode: `av1-encode.ts` reports each sampled
  keyframe through `onKeyframe`, `ThumbgridBuilder` composes the grid +
  poster from those frames (same geometry, same cell resampler), and
  the sidecars are uploaded beside the `.mkv`. Every accepted upload is
  catalogued and listed: the relay renders a grid when none was staged, and
  the Worker path (no ffmpeg) lists a grid-less `.mkv` with a plain card
  until a grid is rendered.
- **Inspection** (`zmbc-inspect thumbgrid`) — the same fixed-geometry
  AVIF for any existing `.zmbc` or AV1 `.mkv` (used for upload moderation;
  the presign relay renders it at upload time).
- **In the player** (`zmbc-web-player-shared` `generateThumbnailGrid`) —
  the scrubber builds its own in-memory grid (50 evenly-spaced frames in a
  5-column sprite) for instant CSS-clip hover previews, avoiding a per-
  hover WASM decode.

#### The 4:3 cell rule

Every cell renders the **GOP keyframe stretched to the fixed 4:3 cell**
(160×120), so cells always fill the browse-card box regardless of the
source's aspect ratio:

- Non-4:3 content appears slightly stretched (the 4:3 display
  convention), matching how the browse cards display the cells — never
  letterboxed, no black bars.
- For the AVIF grids (`zmbc-encoder --thumbgrid`, `zmbc-inspect
  thumbgrid`), only the keyframe is decoded per GOP — the keyframe
  early-stop (`decompress_prefix` of `[0..keyframe_decompressed]`, no
  delta decoding). The browser grid decodes 50 evenly-spaced frames
  instead (via `decodeFrameAt`), applying the same stretch-to-fill
  geometry.
- `zmbc-encoder`, `zmbc-inspect`, and the browser's
  `generateThumbnailGrid` all stretch cells the same way, so the studio
  slider, browse cards, and scrubber agree on what a GOP looks like.

There is **no `layout.json` sidecar**: the grid geometry is fixed (8
columns × N rows of 160×120 cells) and the cell count equals the file's
GOP count (the `.zmbc` header's `gop_count`, carried in the catalog
manifest as `gopCount`), so consumers place cells with pure CSS. Frame
counts come from the manifest's `frameCount` / the decoder's ZIDX index.

---

## 7. Build pipeline

```mermaid
flowchart TB
    SOURCE["Source Code"] --> BUILD["cargo build --release --workspace"]

    BUILD --> ENC["zmbc-encoder
(CLI)"]
    BUILD --> PLAY["zmbc-player
(egui native)"]
    BUILD --> INSP["zmbc-inspect
(CLI)"]
    BUILD --> CORE["zmbc-core
(lib)"]

    SOURCE --> WASM["wasm-pack build crates/zmbc-decoder-wasm"]
    WASM --> WASM_OUT["zmbc_decoder_wasm_bg.wasm"]
    SOURCE --> ENC_WASM["wasm-pack build crates/zmbc-encoder-wasm"]
    ENC_WASM --> ENC_WASM_OUT["zmbc_encoder_wasm_bg.wasm"]

    WASM_OUT --> BROWSER["frontend/zmbc-web-platform/
(Vite + TS)
browse / watch / player / encode"]

    ENC_WASM_OUT --> BROWSER

    BROWSER --> STATIC["Static browser build"]
```

CI gates — deliberately cheap-first:

1. `cargo clippy --workspace --all-targets -- -D warnings` — every
   workspace target (lib + bin + tests) clippy-clean. Hard-fails a dead
   field or new public primitive with `too_many_arguments` before any
   compile-time spend. The excluded `zmbc-encoder-wasm` crate is linted
   separately for `wasm32-unknown-unknown`.
2. `cargo fmt --all -- --check` — rustfmt-clean tree-wide.
3. `cargo build --workspace --all-targets` — every target must still
   build so a broken `#[cfg(test)]` helper fails fast.
4. `cargo test --workspace` — runs everything in step 3's output.

The prek hooks mirror the cheap gates locally: the commit stage runs rustfmt
and the doc checks, the push stage runs clippy. `cargo test` and
`cargo build` are too slow for a commit gate and stay CI-only.

---

## 8. Invariants the architecture enforces

The design intends — and the code paths intend — to keep these
**non-negotiable** invariants. Any code that violates one is by
definition a bug, not a style issue.

### 8.1 Container invariants

- **Magic.** Every `.zmbc` file starts with the 4-byte ASCII magic `ZMBC`
  at offset 0. Wrong magic → `ZmbzError::BadMagic([u8; 4])`.
- **Version.** Always Version 1 (LE `0x01, 0x00`). The format is redefined in
  place while it is a work in progress; there is no back-compat layer.
- **Self-description.** A decoder never takes `bpp` / `framerate` /
  `audio_sample_rate` as CLI args. It's all in the header.
- **Exact rational framerate.** `Framerate.num > 0 && den > 0`. The
  uint32 pair is the source of truth; never convert through floating
  point for cadence math.

### 8.2 Integrity invariants

- **Per-chunk CRC-32C.** Every top-level block is wrapped in a
  fourcc-chunked `[name / length / CRC-32C / content]` envelope. Each
  chunk's CRC is verified independently at parse time as a hard error —
  see [`ChunkCrcMismatch`](../crates/zmbc-core/src/error.rs).
- **No unbounded decompress.** Per-GOP decompression is bounded by
  `gop_video_uncompressed` (declared by the GOP lead-in, hard error on
  mismatch). Per-keyframe body bytes are bounded by
  `keyframe_decompressed ≤ framebuffer_size + 769` — the 769 is the 1-byte
  inner flags prefix + the optional 768-byte pal8 palette picked up only
  when the inner keyframe's HAS_PALETTE bit is set (pal8 keyframes only).
  Per-delta opcode-stream bytes are bounded by **`framebuffer_size × 4`** —
  the worst-case ~3× bppb=1 per-pixel XOR plus 1× headroom for raw-block
  fallbacks (see [`FORMAT.md` — Parser Safety](FORMAT.md#parser-safety) for
  the formal derivation). The GOP block reader rejects sizes exceeding the
  remaining file bytes.

### 8.3 Audio invariants

- **Lockstep by deterministic math.** Per-frame audio boundaries are
  derived from the header's exact rational framerate via
  `floor((n+1)·R) − floor(n·R)`. The GOP's audio is one continuous
  FLAC/Opus stream in the same GOPBlock. No separate audio track; A/V
  drift is impossible by construction.
- **Standalone audio stream per GOP.** Each GOPBlock's `gop_audio_payload`
  is a complete FLAC stream (with one `STREAMINFO` metadata block per
  GOP) or an Opus packet stream spanning the GOP's full audio. A seek to a
  new GOP decodes its audio in isolation; intra-GOP seek decodes forward
  from the GOP's audio start.

  > **Opus vs FLAC size.** When size is critical, `--audio-codec opus`
  > trades lossless audio for a 50–70% reduction in the audio payload:
  > at 128 kbps (transparent quality for most capture content), Opus
  > compresses to between a third and half of FLAC's file size. See
  > the per-GOP breakdown in `encode --report` for real measurements per
  > capture.

### 8.4 Codec-stack invariants

- **State isolation.** The `zmbz` codec carries no state across GOPs. The
  stateful `zmbv` codec is decode-only and used only as an encoder input.
- **Re-export aliasing is symmetric across the type families:**
  - **Codec types.** `ZmbzDecoder` / `ZmbzEncoder` (live under the `zmbz`
    prefix; no `Zmbc*` alias — intentional: the codec layer stays `zmbz`).
  - **Container types.** `ZmbcReader`, `ZmbcHeader`, `ZmbcIndex` are the
    canonical names (`.zmbc` container types). `ZmbzHeader` → `ZmbcHeader`;
    `ZmbzIndex` → `ZmbcIndex` (symmetric backward-compat aliases).
    `ZmbzError` stays canonical (shared codec+container); `ZmbcError` is the
    backward-compat alias.
  - **Seekable reader.** `SeekableZmbcReader` (already carries the `Zmbc`
    prefix directly — no alias needed).
  - `ZmbcWasmDecoder` (in `crates/zmbc-decoder-wasm/`) holds a `ZmbzDecoder`
    as its `decoder` field.

---

## 9. Where to read next (engineer onboarding path)

If you just landed in the repo and want to understand it, read in this order:

1. **[README.md](../README.md)** — what this project is, why it exists,
   quick install + run.
2. **[ARCHITECTURE.md](ARCHITECTURE.md)** (this file) — the system
   structure + data flows.
3. **[FORMAT.md](FORMAT.md)** — the byte-by-byte container spec.
4. **[crates/zmbc-core/src/lib.rs](../crates/zmbc-core/src/lib.rs)** — the
   public surface area of the crate that everything depends on.
5. **[CHANGELOG.md](../CHANGELOG.md)** — what changed recently; open work is
   tracked in the issue tracker.

After those the codebase should be navigable end-to-end. From there,
read the relevant crate's `src/main.rs` for CLI surface, then dive
into the `crates/zmbc-core/src/{header,chunk,gop_block,footer,decode,encode,reader,seekable,error}.rs`
modules for the implementation.

---

## Format constants (reference)

The .zmbc container (Version 1) uses a 36-byte header parse unit with magic
bytes ZMBC (12-byte chunk wrapper + 32-byte content on disk), max dimension
8192, GOP default of 255 frames, and fixture guard threshold of 50 MiB.
