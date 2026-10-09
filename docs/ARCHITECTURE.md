# ARCHITECTURE — ZMBC Video Platform

> The single picture of how the system hangs together, using the
> [`lowres.stream`](https://lowres.stream) deployment as an example.
> Aimed at engineers onboarding. For the wire-format byte-by-byte details
> see [`FORMAT.md`](FORMAT.md); for the live point-in-time task list see
> [`ROADMAP.md`](ROADMAP.md); for the external-dependency reference see
> [`DEPS.md`](DEPS.md); for the project intro see
> [`README.md`](../README.md).
>
> **Infra split (2026-08-01):** Roadmap references to infra/platform work
> below (§B.2, , , , , , ) now live in a
> private companion repo (`lowres-platform`; milestones
> 0.1.0 / 0.2.0 / 0.3.0). § IDs kept verbatim; `ROADMAP.md`
> here holds stubs pointing at them.

**Downstream deployment:** The primary deployment of this platform is
**lowres** at [`lowres.stream`](https://lowres.stream) — a demoscene capture
gallery. The architecture described here is platform-generic; `lowres.stream`
hostnames are used throughout as a concrete deployment reference.

---

## 0. Planned ecosystem (future state)

The architecture is evolving toward a multi-service deployment with
several planned additions beyond the current encode + play pipeline.
The diagram below shows the **target state** for an example deployment
(using `lowres.stream` hostnames as a concrete reference):

```mermaid
flowchart LR
    subgraph CLIENTS["Clients"]
        WEB["Web Player
lowres.stream\nbrowse / watch / encode"]
        STUDIO["Studio
studio.lowres.stream\nmetadata edit / upload"]
        DESKTOP["Desktop Player
zmbc-player\nnative egui"]
        FARM["Farm
farm.local\nencode pipeline"]
    end

    subgraph AUTH["Authentication"]
        SCENEID["SceneID
id.scene.org\nOAuth 2.0 SSO"]
        JWT["SceneID JWT verify
api.lowres.stream"]
    end

    subgraph DATAAPI["API — one Cloudflare Worker (workers-rs)"]
        WORKER["D1 + R2 bindings
presign · upload validate\nGOP thumbnail sheets\ncatalog · greets\nwatchers · trending\nrate limits · viewed"]
    end

    subgraph STORAGE["Object Storage"]
        MEDIA["Media Bucket
media.lowres.stream\n.zmbc + thumbnails\n+ catalog.json"]
        UPLOAD_BUCKET["Upload Bucket
upload.lowres.stream\npresigned POST"]
    end

    subgraph DATA["Data Layer"]
        D1["Cloudflare D1
serverless SQLite\ncatalog (source of truth)\ngreets · watchers\ntrending · rate limits\nviewed state"]
    end

    subgraph EXTERNAL["External"]
        POUET["Pouët API
api.pouet.net\nmetadata search"]
    end

    %% Auth flows
    WEB -->|"OAuth login"| SCENEID
    STUDIO -->|"OAuth login"| SCENEID
    WEB -->|"session cookie"| JWT
    STUDIO -->|"session cookie"| JWT
    JWT -->|"verify signature"| SCENEID

    %% Upload flow
    FARM -->|"writes to local disk"| STUDIO
    STUDIO -->|"presigned POST (JWT)"| JWT
    JWT -->|"presigned URL (5min)"| STUDIO
    STUDIO -->|"uploads .zmbc"| UPLOAD_BUCKET
    UPLOAD_BUCKET -->|"moved to media"| MEDIA

    %% Data flows — the Worker is the ONLY public D1 client; no DB credential
    %% ever reaches a browser.
    WEB -->|"HTTP + session cookie"| WORKER
    STUDIO -->|"HTTP + session cookie"| WORKER
    JWT -->|"write-through on valid upload
(service credential)"| WORKER
    WORKER -->|"D1 binding"| D1

    %% Media serving
    MEDIA -->|"range requests"| WEB
    MEDIA -->|"range requests"| DESKTOP

    %% External API
    STUDIO -->|"CORS"| POUET

    style CLIENTS fill:#1a1a2e,stroke:#e94560
    style AUTH fill:#16213e,stroke:#0f3460
    style DATAAPI fill:#16213e,stroke:#533483
    style STORAGE fill:#0f3460,stroke:#533483
    style DATA fill:#2d1b69,stroke:#e94560
    style EXTERNAL fill:#1a1a2e,stroke:#555
```

**Legend:** Solid lines = current or near-term planned. Dashed lines =
future (gated on §B.2 S3 bucket, SceneID, Cloudflare D1).
Subgraph colors: ![#1a1a2e](https://placehold.co/12x12/1a1a2e/1a1a2e) Clients,
![#16213e](https://placehold.co/12x12/16213e/16213e) Auth + Data API,
![#0f3460](https://placehold.co/12x12/0f3460/0f3460) Storage,
![#2d1b69](https://placehold.co/12x12/2d1b69/2d1b69) Data layer,
![#555](https://placehold.co/12x12/555/555) External.

> **Note on the single API:** D1 is reachable only from the Cloudflare runtime
> through a binding — there is no browser-safe credential — so the Worker owns
> every query and is the only place SQL exists. It also owns the decode-heavy
> work: `zmbc-core` already builds to wasm32, so a `workers-rs` Worker runs the
> *same Rust* as `zmbc-inspect` for upload validation and per-GOP thumbnail
> sheets. That was benchmarked before being adopted — see for the numbers
> and the two constraints it imposes (WebP lossy q75 / PNG8 rather than AVIF
> on this path, and 64-GOP sheet shards).
> Because validation and the catalog write happen in one request, the row is
> written through in a local transaction: no internal service hop, no
> regeneration job, nothing to invalidate.
>
> **As built (2026-10):** the Worker that shipped is TypeScript
> (`worker-ts/`, script `lowres-stream`, Hono), not `workers-rs`, with
> email/password auth rather than SceneID; it is live on `api.lowres.stream`
> with D1 `lowres-stream-metadata` and R2 `zmbc-media`, uploads go by
> presigned `PUT` straight into the media bucket, and it is the only
> **public** D1 client. The operator apps (lowres-platform catalog-sync /
> catalog-admin) are a second, operator-only writer through the Cloudflare
> D1 REST API — see §4.5.

> **Note on bucket architecture:** The `upload.lowres.stream` and `media.lowres.stream`
> buckets are separate S3 buckets (names reflect the lowres.stream deployment).
> Uploads land in `upload.lowres.stream` via presigned POST. A lightweight
> worker (the Worker API, or a farm endpoint) copies the object to
> `media.lowres.stream` on completion, then deletes the upload copy. This keeps
> the write-facing surface (presigned POST ACL) isolated from the serving
> surface (public-read ACL). Downstream deployments can use any bucket names.

| Component | Status | Roadmap ref |
|---|---|---|
| Web player (browse/watch/encode) | ✅ Shipped | — |
| Studio (metadata editing) | ✅ Shipped | — |
| Desktop player | ✅ Shipped | (ideas) |
| Farm (encode pipeline) | ✅ Shipped | — |
| Media bucket (S3) | ✅ Live (R2 `zmbc-media`) | §B.2 |
| Upload bucket (S3) | ❌ Blocked | §B.2 |
| SceneID OAuth | 🔜 Planned | |
| API — one Worker (`worker-ts`, TypeScript; D1 + R2 bindings) | ✅ Live (`api.lowres.stream`) — §4.5 | , , |
| Cloudflare D1 (catalog + users; social still planned) | ✅ Live (`lowres-stream-metadata`) | , |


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
| A per-chunk CRC-32C (fourcc-chunked container, ) | Trust TCP / TLS / external `.sha256` sidecars for integrity |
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

### 2.1 `zmbv` — the prior DOSBox codec (decode-only — removed)

The prior DOSBox ZMBV decoder (`zmbv.rs`) and AVI RIFF reader
(`avi.rs`) were part of `zmbc-inspect` for side-by-side HTML report
comparison. Both modules have been **removed** — the inspect tool now
focuses solely on the modern `.zmbc` container format.

The prior codec was stateful across a stream (one continuous zlib
inflate window), used as the DOSBox / FFmpeg ZMBV bitstream carried
inside `.avi` captures. Re-encoding into the new container was never
supported — the stateful-zlib bitstream cannot be placed inside the
stateless-per-frame ZMBC container.

For reference, the removed modules live in the repository's git
history; the pre-rename commit `f623abb~10` in `zmbv-inspect` was
the last revision that carried a working decoder.

### 2.2 `zmbz` — the new planar+zstd codec (encode + decode)

- Lives in **`crates/zmbc-core/src/{decode.rs, encode.rs}`** as `ZmbzDecoder` / `ZmbzEncoder` (renamed from the historical `ZmbvDecoder` / `ZmbvEncoder` in the §9.4 naming audit (resolved)). Container types (`ZmbcReader`, `ZmbcHeader`, `ZmbcIndex`) use `Zmbc` as the canonical name with `Zmbz*` backward-compat aliases. `ZmbzError` keeps `Zmbz` as the canonical name (shared codec+container error). Codec types (`ZmbzDecoder`, `ZmbzEncoder`) use the `Zmbz` prefix directly (no `Zmbc*` alias — the codec layer stays under `zmbz`).
- The "z" stands for "planar+zstd" but the codec spec is actually more
 general: each frame is **independently compressed** (no cross-frame
 zlib / zstd state), with optional zlib or zstd per frame as marked in
 the container header.
- Keyframe body for byte-per-channel pixel formats (RGB888 / XRGB8888 /
 pal8) is **planar** with optional PNG-Sub pre-filter; delta frames
 carry block-grid deltas (`SKIP` / `MOTION_VECTOR` / `XOR_DELTA` / `RAW`)
 — see `docs/FORMAT.md` §Inner Video Bitstream.
- This is the only codec that ever lives **inside** a `.zmbc` frame
 block's video payload.
- The encoder + decoder live in `zmbc-core` so the wasm build gets them
 for free.

### 2.3 The split's implications

- A decoder for the new codec **cannot** decode a DOSBox
 `b"ZMBV"` fourcc'd chunk; it will error on the very first byte.
- A decoder for the prior codec **cannot** decode a `.zmbc` video
 payload; it will error on the very first byte.
- Any tool that claims "real ZMBV" / "DOSBox ZMBV" / "private dialect"
 must use the matching decoder, or it is by definition wrong.
- The legacy `zmbv` decoder and `avi` subcommand have been **removed**
 from `zmbc-inspect`. The tool now inspects only the modern `.zmbc`
 container format.

### 2.4 Codec vs orchestration — what "decoder.ts" actually is

A common onboarding question is: "Why is `frontend/zmbc-web-player-shared/src/decoder.ts`
~1,500 lines if all the pixel decoding lives in Rust WASM?" The answer is
that `decoder.ts` is **not a decoder** in the codec sense — it's a browser
orchestration layer. The actual pixel-for-pixel decompression lives entirely
in Rust. Here's the quantified split:

| Layer | File(s) | Lines | What it does |
|---|---|---|---|
| **True codec** | `crates/zmbc-core/src/decode.rs`<br>`crates/zmbc-core/src/encode.rs` | 3,696 + 1,695 = **5,391** | ZMBZ pixel decode/encode: zstd/zlib decompress, planar deplanarize, palette apply, delta apply (motion-vector / XOR / RAW / SKIP), raw-to-RGBA conversion. Nothing here touches the network, the DOM, or a Web Worker. |
| **WASM bridge** | `crates/zmbc-decoder-wasm/src/decoder.rs` | **879** | Stateful `ZmbcWasmDecoder` wrapper — exposes the codec to JS via `wasm-bindgen`. Manages seek-and-replay, per-GOP-dim tracking, single-frame memoisation. Transports raw bytes across the JS↔WASM boundary. |
| **WASM exports + test fixtures** | `crates/zmbc-decoder-wasm/src/lib.rs` | **868** | Test fixture generators (used by both native and WASM test targets), the free-function API exports, and the `validate_header_bytes` standalone wasm export (eliminates the previously-duplicated header parse). The fixture generators account for ~430 of these lines. |
| **Browser orchestration** | `frontend/zmbc-web-player-shared/src/decoder.ts` | **1,566** | Everything **except** pixel decode — see breakdown below. |

**Breakdown of `decoder.ts` (1,566 lines) by category:**

| Category | Lines | Could it move to WASM? |
|---|---|---|
| HTTP Range-request I/O (`fetchRange`, `probeFileSize`, constructor) | ~50 | **No** — WASM can't make HTTP requests |
| Remote-file streaming init (`ZmbcRemoteFile.open`) | ~50 | **No** — browser `fetch()` API |
| Header validation (`parseHeader`) — duplicated from Rust | ~100 | **No** — used before WASM module loads (streaming path validates header bytes to give early errors without requiring WASM) |
| Index discovery — single Range read of the §E.7 at-start `ZIDX` chunk right after the header (`fetchFooterIndex`) | ~30 | **No** — the read is HTTP-driven without the full buffer |
| On-demand GOP fetching (`fetchFrameRange` — GOP-batched exact spans) | ~50 | **No** — `fetch()` + `Content-Range` |
| **Subtotal: I/O (cannot move)** | **~370** | |
| Streaming state machine (`decodeFrameStreaming` — frame queue, prefetch, background decode, queue swap) | ~220 | **No** — async orchestration of browser primitives (fetch, postMessage, AnimationFrame) |
| Decode-ahead scheduling (`_kickOffPrefetchAndBackgroundDecode`, `_decodeNextBlockInBackground`) | ~60 | **No** — fire-and-forget promises, catch-and-discard error handling |
| Queue management (`_swapInNextQueue`, `pushBlockFrames`, `frameInQueue`, `resetStreamingState`) | ~100 | **No** — manages JS arrays of Uint8Arrays that the player consumes synchronously |
| Worker proxy (`_callWorker`, message routing, transferable management) | ~70 | **No** — WASM can't create or manage Web Workers |
| **Subtotal: Streaming orchestration (cannot move)** | **~450** | |
| Web Worker state caching (`_workerState`, worker-mode getter routing) | ~60 | **No** — JS-side worker coordination |
| Frame cache + audio state tracking (`_cachedFrameIndex`, `_lastAudio`, `_lastAudioStartFrame`, GOP dimension stashing) | ~80 | **Partly** — single-frame cache already exists in WASM (`cached_pixels` in `decoder.rs`). TS cache avoids re-entering WASM for repeated frame requests (e.g. scrubber idle), while the WASM cache exists within a single decode call. The stashed GOP dimensions (`_currentGopWidth`/`_currentGopHeight`) protect against a race where the background decode of the *next* GOP overwrites the getters while the player still serves frames from the *current* GOP — WASM has no concept of "stashed vs live" for async JS consumers. |
| Full-file load + streaming init (`load`, `loadFromArrayBuffer`, `loadStreaming`) | ~80 | **Partly** — header validation is duplicated; the rest is fetch/worker orchestration |
| Public API (`decodeFrame`, `decodeFrameAt`, getters) | ~130 | **No** — routes between worker, streaming, and full-file paths based on runtime state |
| Constants & inner-chunk flag introspection | ~80 | Already mirrored — intentional cross-language test helpers |
| **Subtotal: Lifecycle & API (mixed)** | **~430** | |
| **Comments, whitespace, blank lines** | **~315** | — |

**Key takeaway:** ~1,100 of the 1,566 lines in `decoder.ts` are pure
browser orchestration that **cannot** move to WASM (HTTP I/O, streaming
state machine, Web Worker proxy). ~150 lines are duplicated from Rust
(the `parseHeader` function and constants) — a deliberate tradeoff that
lets the streaming path report meaningful errors before loading the WASM
module. The actual pixel decode is 0 lines in TypeScript — it all happens
in `crates/zmbc-core/src/decode.rs` (3,696 lines) + `crates/zmbc-core/src/encode.rs`
(1,695 lines).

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
    PLAYER["zmbc-player
(egui native)"] --> CORE
    DECODER_WASM["zmbc-decoder-wasm
(wasm-bindgen)"] --> CORE
    INSPECT["zmbc-inspect
(native CLI)"] --> CORE

    style CORE fill:#1a1a2e,stroke:#e94560,stroke-width:2px
```

Per-crate one-liner, in build-dependency order:

| Crate | Outputs | Purpose |
|---|---|---|
| `zmbc-core` | (library) | The only crate both web and native binaries depend on. Owns the `.zmbc` container header / frame / footer / index types, the ZmbzDecoder + ZmbzEncoder (new planar+zstd codec), and a `SeekableZmbcReader` for index-based random access. The `zstd` dep gets the `wasm` feature on so this crate compiles unmodified for `wasm32-unknown-unknown`. |
| `zmbc-encoder` | native CLI binary | `encode` (source video → `.zmbc`), `info` (header + frame count + seek-index dump), `verify` (integrity check), and `tags` (metadata). Shells out to `ffmpeg` / `ffprobe` for source demux / probe / decode; does the new-codec re-encode + per-GOP FLAC/Opus encoding in-process (no external audio binaries required). Opus compresses to between a third and half of FLAC's file size at transparent-quality encoding (128 kbps). |
| `zmbc-player` | native `egui` / `eframe` binary | Desktop viewer. 1:1 nearest-neighbor texture blitter, hot-keys M / O / B / T / P, ±10 page-step, `ZMBC_PLAYER_SCREENSHOT=1` headless backdoor. Drives `SeekableZmbcReader` for fast seek; cpal for PCM output; claxon for FLAC decode; `opus` crate for Opus decode. |
| `zmbc-decoder-wasm` | `.wasm` (via `wasm-pack`) | `wasm-bindgen` bindings exposing a stateful `ZmbcWasmDecoder` (keeps `ZmbzDecoder` warm across calls). Consumers (the Vite + TypeScript web shell in `frontend/zmbc-web-platform/`) range-request the header + §E.7 at-start index + GOP blocks and feed them to the decoder. |
| `zmbc-encoder-wasm` | `.wasm` (via `wasm-pack`, wasm32 only) | Encoder crate: AVI (ZMBV)→.zmbc conversion in the browser. Exposes `probe_avi()`, `probe_avi_details()`, `encode_avi()`, and `encode_avi_with_progress()`. Lives outside the workspace (`Cargo.toml` has it in `exclude`); build via `wasm-pack build zmbc-encoder-wasm`. |
| `zmbc-inspect` | native CLI binary | Multiformat analyzer for `.zmbc` files. Supports `zmbc` subcommand → `SeekableZmbcReader` + `ZmbzDecoder` + snapshot HTML. The legacy `avi` and `compare` subcommands (with `zmbv::Decoder` and `AviReader`) were removed in the cleanup. |

---

## 4. Service architecture

The project is organized as four distinct services that map to separate
subdomains. In production these would each live on their own host; in
development they can all run locally:

| Service | Target host | Role |
|---|---|---|
| **farm** | `farm.local` | Encode pipeline + Pouët auto-discovery |
| **web-player** | `lowres.stream` | Browse grid, watch page, in-browser encoder, standalone player, studio |
| **studio** | `studio.lowres.stream` (future) | Pouët metadata search, edit, thumbnail picker, `.meta.json` save — currently a `#/studio` route in web-player |
| **media** | `media.lowres.stream` | Static file server for `.zmbc`, `.meta.json`, thumbnails, `catalog.json` |
| **API**
(live) | `api.lowres.stream` | One Cloudflare Worker (`worker-ts`, §4.5): email/password auth + JWT, presigned upload `PUT` (`/api/presign-upload`), upload validation + catalog write-through, catalog reads, admin, daily operator report. Greets / watchers / trending / viewed still planned |
| **db**
(live) | Cloudflare D1 | Serverless SQLite: users, catalog (source of truth), pending uploads, tombstones, rate limits, operator reports |

### How media reaches the browser

The **media** service is an object store, not an application, and the player
talks to it in one of two ways. Both are supported; the SPA bundle is identical
either way, and the choice is expressed entirely by whether
`ZMBC_MEDIA_BASE_URL` is set (see
`frontend/zmbc-web-platform/src/media-base.ts`).

1. **Reverse proxy** — nginx or Caddy serves the SPA and proxies
   `/manifest.json` and `/lowres-stream/*` to the store. Media is same-origin,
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
in front of `index.html` minting per-request nonces (F-E).

Nothing above is provider-specific: any S3-compatible store works for media, and
any static host works for the bundle. See `docs/DOWNSTREAM.md` §4.5 and §5 for
the per-provider details.

### Current data flow (today)

```mermaid
flowchart LR
    subgraph FARM["farm.local"]
        ENC["Scanner + encode workers
(MKV / ZMBC / Concat)"]
        META["Metadata worker
(Pouët auto-discovery)"]
        WRITEMETA["Write .meta.json
+ catalog.json"]
    end

    subgraph LOCAL["Local output dir"]
        FILES[".zmbc files
.meta.json sidecars
thumbnails
catalog.json"]
    end

    subgraph PLAYER["lowres.stream (web-player)"]
        BROWSE["Browse grid"]
        WATCH["Watch + player"]
        ENCODER["In-browser encoder"]
        STUDIO["Studio (#/studio)
(metadata edit / upload)"]
    end

    FARM -->|"writes"| LOCAL
    LOCAL -->|"operator uploads via #/upload"| STUDIO
    STUDIO -->|"presigned POST"| S3["S3 Bucket
(upload.lowres.stream)"]
    S3 -->|"serves via range requests"| PLAYER
    PLAYER -.->|"CORS"| POUET["Pouët API
api.pouet.net"]
```

### Planned data flow (with auth + D1)

```mermaid
flowchart LR
    subgraph PLAYER["lowres.stream (web-player)"]
        BROWSE["Browse grid"]
        WATCH["Watch + player"]
        STUDIO2["Studio (#/studio)
(metadata edit)"]
        UPLOAD2["Upload portal
(#/upload)"]
    end

    subgraph WORKER["API — one Worker (workers-rs, D1 + R2 bindings)"]
        PRESIGN["/api/presign-upload
JWT-gated"]
        VALIDATE["/api/upload-complete
validate + GOP sheets
+ catalog write-through"]
        CATAPI["/api/catalog
read"]
        GREET["/api/greet
JWT + rate-limited"]
    end

    subgraph S3["S3 Object Storage"]
        MEDIA["media.lowres.stream\n.zmbc · thumbnails
· meta.json
· manifest.json (no-Worker forks)"]
        UPLOAD["upload.lowres.stream\npresigned POST target"]
    end

    subgraph D1["Cloudflare D1 (serverless SQLite)"]
        T_CATALOG["catalog
(source of truth)"]
        T_GREETS["greets"]
        T_WATCHING["watching
(expires_at)"]
        T_RATE["rate_limits
(window_start)"]
        T_VIEWED["viewed
(+ progress)"]
    end

    subgraph AUTH["SceneID"]
        SCENEID["id.scene.org\nOAuth 2.0"]
    end

    %% Auth
    PLAYER -->|"OAuth redirect"| SCENEID
    PLAYER -->|"session cookie"| WORKER

    %% Upload
    UPLOAD2 -->|"POST /api/presign-upload"| PRESIGN
    PRESIGN -->|"verify JWT"| SCENEID
    PRESIGN -->|"presigned URL (5min)"| UPLOAD2
    UPLOAD2 -->|"presigned POST"| UPLOAD
    UPLOAD --->|"moved"| MEDIA

    %% One API — the browser holds no DB credential; the Worker owns all SQL
    PLAYER -->|"HTTP + session cookie"| WORKER
    UPLOAD2 -->|"POST /api/upload-complete"| VALIDATE
    VALIDATE -->|"sheets (R2 binding)"| MEDIA
    WORKER -->|"D1 binding — the only public client"| D1

    %% Media serving
    MEDIA -->|"range requests"| PLAYER

    %% External
    PLAYER -.->|"CORS"| POUET["Pouët API\napi.pouet.net"]
```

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
- Pouët lookups use a local SQLite database (`pouet/dump/pouet.sqlite`,
  102,506 productions) with FTS5 full-text search

### 4.2 Web player — browse, watch, encode, studio

The web player (`frontend/zmbc-web-platform/`) is a Vite + TypeScript shell that
consumes the `.wasm` decoder. In the `lowres.stream` deployment it serves
from `https://lowres.stream`; downstream operators can deploy it at any
domain. Routes:
- `#/` — browse grid, reads `catalog.json` from the media server
- `#/watch?url=...` or `#/watch?id=...` — playback page with WASM decoder
  + WebGL renderer (id is the stable catalog id from `manifest.json`;
  `?url=` remains for direct links)
- `#/encode` — in-browser AVI→ZMBC encoder (Web Worker)
- `#/studio?url=...` or `#/studio?id=...` — metadata editing (see §4.3)
- `#/player` — standalone player for direct `.zmbc` URL input

**Key characteristics:**
- Range-request streaming of `.zmbc` files from the media server
- Shared decoder/renderer library in `frontend/zmbc-web-player-shared/`
- Every routed view registers a `__<view>Cleanup` on its container (detaches
  window/document listeners, frees wasm-bindgen objects) — see
  [`docs/KANBAN.md`](./KANBAN.md) → "Frontend conventions — view teardown",
  enforced by `tests/view-cleanup-convention.test.ts`
- Desktop player (`crates/zmbc-player/`) is a separate native egui binary

### 4.3 Studio — metadata editing

The studio (`#/studio` route, future `studio.lowres.stream` in the
lowres.stream deployment) is the place where users edit video metadata,
search Pouët, pick thumbnails, and save `.meta.json` sidecars.

**Key characteristics:**
- Queries the Pouët API directly from the browser (client-side,
  with CORS-aware graceful fallback)
- Downloads `.meta.json` files that users place alongside their `.zmbc`
  files on the media server
- The same Pouët search + thumbnail generation that farm's `edit.html`
  used to provide — now fully client-side

### 4.4 Media — static file storage

The media server (serving as `media.lowres.stream` in the lowres.stream
deployment, or any S3-compatible bucket) hosts `.zmbc` files,
`.meta.json` sidecars, thumbnail PNGs, and the `catalog.json` index file.

**Key characteristics:**
- Requires `Range` request support for streaming
- Written to local disk by the farm (batch encode outputs). Uploaded to S3
  by the operator via the studio upload portal
- Studio upload portal (`#/upload`) uses presigned POST to write to the store
  in local dev; with the Worker it is a presigned `PUT` (§4.5)

### 4.5 API Worker — `worker-ts` (live)

The production API is one Cloudflare Worker (`worker-ts/`, script
`lowres-stream`, on `api.lowres.stream`) bound to D1 `lowres-stream-metadata`
and R2 `zmbc-media`.

- **Identity.** A user is identified by a username, unique case-insensitively
  (`idx_users_name`, `COLLATE NOCASE`; a taken name answers 409). `user_id` is
  an opaque `u` + 8 hex handle used in keys and URLs.
- **Session (F3/F-D).** Login/register set an HttpOnly cookie
  `__Host-zmbc_session` (`Secure; HttpOnly; SameSite=Strict; Path=/`, no
  `Domain` → host-only on `api.lowres.stream`, `Max-Age` = the 7-day JWT TTL);
  the response body carries the user, never the token. `lowres.stream` and
  `api.lowres.stream` are same-site, so the SPA's `credentials: 'include'`
  fetches send it. The SPA holds no token (a pre-F3 `zmbc-auth-token` in
  localStorage is deleted on load) and learns its identity from
  `GET /api/auth/me` (`{id, name, email, admin}`), cached in memory only; any
  401 drops it. Logout (`POST /api/auth/logout`) bumps `token_version`
  (revoking every session, S14) and clears the cookie. `Authorization: Bearer`
  is still accepted for non-browser tooling.
- **CSRF / CORS.** The cookie authenticates a GET/HEAD from anywhere it is
  sent, but a state-changing request only when it carries an allowlisted
  `Origin` (exact match; a missing Origin does not count) — enforced once in
  `authenticate()`, which every mutating route goes through; `verifyCSRF`
  also rejects a mismatching Origin/Referer, login and register included.
  CORS answers allowlisted origins only, always with the exact `Origin` and
  `Access-Control-Allow-Credentials: true`, never `*`. Local dev: vite
  `localhost:5173` → `wrangler dev` `localhost:8787` (with
  `ENVIRONMENT=development`) is same-site, and Chromium accepts a `Secure`
  `__Host-` cookie on `http://localhost`; other browsers may drop it — then
  use Chromium or `wrangler dev --local-protocol https`. Use `localhost` (not
  `127.0.0.1`) on both sides, or the two are cross-site.
- **Upload keys** are server-derived: `{prefix}u/<user_id>/<6 hex>-<name>.zmbc`.
  A drawn key that was ever granted or catalogued is redrawn, never reused.
  Keys issued before 2026-10-06 (`u/user_<32 hex>/<uuid>-…`) stay valid.
- **Schema.** `docs/schema.sql` is the full schema (= `migrations/0000_baseline.sql`
  + every later migration, test-enforced); changes ship as numbered files in
  `worker-ts/migrations/`, applied by the deploy workflow with
  `wrangler d1 migrations apply lowres-stream-metadata --remote` (S18).
- **Daily operator report** (`src/report.ts`, Cron Trigger `0 6 * * *`): sweeps
  the bucket against the catalog — **orphans** (objects that are no catalogued
  `.zmbc`, sidecar, thumbnail, manifest or in-flight upload) and **missing**
  (catalogued, no object); report only, never deletes — plus a digest of new
  users / videos / removals. Stored in D1 `operator_reports`, shown on the
  admin Stats tab (`/api/admin/report`), mailed via the `DIGEST_EMAIL` Email
  Routing binding when enabled.
- **Second writer.** lowres-platform's catalog-sync and catalog-admin run the
  same SQL directly against this D1 through the Cloudflare REST API (operator
  credentials, bound to localhost). They never create or migrate the schema;
  the Worker remains the only public client.

---

## 5. The `.zmbc` container at the architecture level

A `.zmbc` file is a **fourcc-chunked stream**: a `"ZMBC"`
header chunk, then the §E.7 at-start `"ZIDX"` seek-index chunk, then
a sequence of `"GOP\0"` chunks (one per GOP, each carrying keyframe +
N − 1 deltas inside a single 28-byte-lead-in container with one
continuous FLAC audio stream), with an optional `"META"` chunk
appended after the GOPs. No boxes, no matryoshka layers — each chunk
is a 12-byte envelope (`fourcc | length | CRC-32C`) with skip-by-length
forward compatibility. The full byte layout is in
[`docs/FORMAT.md`](FORMAT.md) under **GOP Block Layout — exactly
one `GOPBlock` per GOP**; at the architecture level only the
**boundaries** matter:

```mermaid
block
    block["Header"]
        columns 4
        Magic("ZMBC") Version("1") Width Height
        PixelFormat("pal8/RGB555/...") Compression("zlib/zstd") AudioCodec("None/FLAC/Opus/PCM") AudioChannels
        AudioBitsPerSample AudioSampleRate FramerateNum FramerateDen FrameCount
        Flags DisplayAspectRatio Reserved(3 bytes)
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
gop_audio_uncompressed"]
        VideoPayload["gop_video_payload
(zlib/zstd stream across K frames)"]
        AudioPayload["gop_audio_payload
(continuous FLAC/Opus stream)"]
    end

    More["... M GOPBlocks total ..."]

    block["ZIDX Index (§E.7, at start)"]
        columns 1
        IndexContent["u32 LE entry_count + M × 5-byte entries
u32 size | u8 frame_count"]
    end

    block["META (optional, appended after GOPs)"]
        columns 1
        MetaContent["null-separated name=value pairs"]
    end
end
```

> **§E.7 (2026-08-06):** the index chunk now sits immediately after the
> `"ZMBC"` header chunk (reserved at encode time, rewritten in place at
> finalize) so header + index arrive in one read; the legacy at-EOF
> `"ZIDX"` layout (8/4-byte entries + `"ZMBC"` sentinel) is still
> supported for backward compatibility. GOP frame counts are one byte per
> entry (GOPs cap at 255 frames); the GOP stream end is derived from the Σ
> of entry sizes, and the `"META"` chunk is appended after the GOPs.
```

Two things are worth flagging that don't show in the diagram:

1. **No track IDs, no presentation timestamps.** Audio is locked to its
 video frame by the deterministic floor math `floor((n+1)·R) − floor(n·R)`
 from the header's exact rational framerate. The GOP's audio
 is one continuous FLAC/Opus stream inside the same GOPBlock as its video;
 per-frame PCM boundaries are mathematically derived, not stored on disk.
 A/V sync is impossible to lose.
2. **One compression stream per GOP.** Each GOP's video + audio are each
 **one** zlib or zstd stream (selected by the header's `CompressionType`
 byte). Video spans the K-frame GOP so the compressor's dictionary
 amortises across the GOP; audio spans the GOP's full PCM. A seek to a
 GOP boundary is one decompression of each; intra-GOP seek walks bytes
 from the per-GOP stream rather than from frame 0. This is what lets
 the seekable reader jump to an arbitrary GOP without a session setup.

### 5.1 Peak decode memory formula

Users can estimate the memory needed to decode and play a `.zmbc` file
from header fields alone — no need to decompress the file first. The
peak resident set is dominated by the GOP cache (front buffer holds one
full GOP's worth of decoded RGBA frames) and the audio ring buffer.

> **GOP lead-in size:** The GOP lead-in is 28 bytes, or 43-byte with
> the optional §6.35 `GopTimeAudio` block (28 + 15).

> **Multi-resolution note (§6.32 `--multi-res`):** When a `.zmbc`
> carries per-GOP dimensions that differ from the header's `max(w)/max(h)`,
> the decoder must size its `ZmbzDecoder` from each GOP's own
> `gop_width`/`gop_height`, not the header. The player (`PlayerApp::new`)
> sizes the initial decoder + texture from the FIRST container block's
dimensions and re-sizes when a GOP with different dimensions is
> encountered. The `verify`
> subcommand creates a fresh `ZmbzDecoder` per GOP block. Using header
dimensions for a smaller GOP would false-FAIL (output pixel count
> mismatch) — fixed in commit `4134ed2`.

The formula below has been implemented as a reusable library function:
[`crates/zmbc-encoder/src/estimate.rs`](../crates/zmbc-encoder/src/estimate.rs) exposes
`pub fn estimate_peak_memory(…) -> MemoryReport` with an `ESTIMATOR_VERSION`
constant (currently `1`) that can be bumped when the formula changes. The
`encode --report` output includes an "Estimated peak decode memory" subsection
rendering the full 8-component breakdown via `MemoryReport::rows()`.
For per-GOP statistics (when `HeaderFlags` bits 3/4 are set), the estimator
uses piecewise-max-over-GOPs so the worst-case GOP drives the peak.

#### Streaming decoder (modern path — default since )

Since commit `04c7eb5`, every call site routes through
`zmbc-core::decode::GopStreamDecoder`. Peak video memory is strictly
`O(W × H × bppb)` regardless of `K` — the `K × framebuffer` bulk-decode
term is gone. The per-format profile is:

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
code path. At 640×480, peak video drops from ~256 MB (K=256 GOP-atomic
`Vec<DecodedFrame>`) to ~1.5–3.4 MB across formats. The audio ring
buffer term (below) is unchanged.

#### Bulk-decode path formula

The formula below models the bulk-decode path (`decode_gop_atomic`
returning `Vec<DecodedFrame>` of length K — the `Vec` is gone after
streaming adoption, but `estimate_peak_memory` still returns this as a
worst-case pre-flight budget for callers that need it).

**Formula (all components in bytes):**

| Component | Formula | Derivation |
|---|---|---|
| **Frame RGBA** | `W × H × 4` | `width` × `height` × 4 (always RGBA8888 output). One frame always resident as the front-buffer display surface. |
| **GOP cache front** | `W × H × 4 × K` | Same per-pixel cost, multiplied by `K` = max `frame_count` field across all GOP lead-ins (i.e. the largest GOP in the file). |
| **GOP cache back** | `W × H × 4 × K` | Same size when double-buffer prefetch is active (the player's background decode path). Zero when prefetch is disabled. |
| **Audio ring buffer** | `rate × ch × 2 × 10` | `audio_sample_rate` × `audio_channels` × 2 (s16le) × 10 seconds. Bounded by cpal's negotiated output rate; always allocated when audio is present (`AudioCodec ≠ None`). When `ROADMAP.md` §6.35 (Recently Landed entry)'s optional 47-byte-lead-in per-GOP audio block is active, `rate`/`ch` are strictly the max over all GOPs' `gop_audio_sample_rate`/`gop_audio_channels` — equal to the header's uniform value for a conformant writer (milestone-1 writer always emits uniform values; `verify`'s audit is what catches a non-conformant one). |
| **Decoder scratch** | `max(keyframe_decompressed)` | Largest `keyframe_decompressed` field across all GOP lead-ins — the decompressed keyframe body (planar + optional palette). Small relative to the GOP cache — typically a single frame's worth of raw pixels plus 769 bytes of overhead. |
| **Seek index (ZIDX)** | `4 + num_gops × 5` | At-start chunk: 4-byte count prefix + 5 bytes per GOP entry (u32 size + u8 frame_count). Negligible — even 100,000 GOPs ≈ 490 KiB. |
| **Wasm heap (web only)** | `≈ 2 MiB` overhead | The compiled `zmbc-core` Wasm binary. Not derivable from the header; add as a constant when targeting the browser player. |

**Total (desktop, single-buffer):**

```
peak ≈ W × H × 4 × (1 + K)                    ← video
      + rate × ch × 2 × 10                    ← audio
      + max(keyframe_decompressed)             ← scratch
      + num_gops × 4                           ← index
```

**Total (desktop, double-buffer):**

```
peak ≈ W × H × 4 × (1 + 2K)                   ← video (front + front-cache + back-cache)
      + rate × ch × 2 × 10                    ← audio
      + max(keyframe_decompressed)             ← scratch
      + num_gops × 4                           ← index
```

**Worked example (bulk-decode path) — 640×400 pal8, 48 kHz mono, 256-frame GOPs, double-buffer:**

```
frame_rgba       = 640 × 400 × 4         =  1,024,000 B  ≈   1.0 MiB
gop_cache_front  = 640 × 400 × 4 × 256   = 262,144,000 B  ≈ 250.0 MiB
gop_cache_back   = 640 × 400 × 4 × 256   = 262,144,000 B  ≈ 250.0 MiB
audio_ring       = 48000 × 1 × 2 × 10    =   960,000 B    ≈   0.9 MiB
keyframe_scratch = 640 × 400 × 1 + 769   =   256,769 B    ≈   0.2 MiB
zidx_index       = 4 + 100 × 5           =       504 B    ≈   0.0 MiB
──────────────────────────────────────────────────────────────────
peak ≈                                               ≈ 502 MiB
```

> **Key insight (bulk-decode): the GOP cache is the dominant term.**
> At 640×400 with K=256, the double-buffer GOP cache alone is ~500 MiB.
> Halving the keyframe interval to K=250 roughly halves peak memory.
> For browser playback, keep K small enough that the Wasm heap (typically
> 128–256 MiB) can hold the front GOP cache.
>
> **Key insight (modern streaming): K is decoupled from peak memory.**
> Under `GopStreamDecoder`, peak is capped at `O(W × H × bppb)` per the
> per-format table above — worst case `5×` for pal8. The "halve K to halve
> peak" advice is gone for the streaming path. `K` still dictates seek
> granularity and compression efficiency, but the Wasm heap fits comfortably
> regardless of K. The streaming-memory work that shipped as supersedes
> the earlier §6.33 streaming-decode audit (which covered the web-player
> `newStreaming` default + the `memory-budget-assert` feature flag); see
> `ROADMAP.md` (the `[current]:` Recently Landed audit-trail entry near the top of that file)
> and the `## Peak-memory accounting` section on
> `zmbc-core::decode::GopStreamDecoder` for the per-format table. See
> `ROADMAP.md` §6.35 (Recently Landed entry)
> for the per-GOP audio-ring-buffer nuance above.

---

## 6. Data-flow paths (the four pipelines)

The architecture unfolds into four distinct end-to-end flows. Drawing
each is the fastest way to see where the boundaries are and where
bugs / cleanup work belong.

### 6.1 Encode: source → `.zmbc`

```mermaid
flowchart LR
    SOURCE["Source Video
(.avi/.mp4/.mkv)"] --> FFMPEG["ffmpeg
(deinterleave + probe)"]
    FFMPEG --> AUDIOENC["Audio encode
(FLAC/Opus)"]
    FFMPEG --> ZMBZ["ZmbzEncoder
(planar+zstd codec)"]
    AUDIOENC --> WRITER
    ZMBZ --> WRITER["ZmbcWriter"]
    WRITER --> HEADER["Header"]
    WRITER --> BLOCKS["[GOPBlocks ...]"]
    WRITER --> ZIDX["[ZIDX Index] (reserved at start,
rewritten in place)"]
    HEADER --> OUTPUT["demo.zmbc"]
    BLOCKS --> OUTPUT
    ZIDX --> OUTPUT
```

Key facts:

- ffmpeg runs **outside** the Rust process; the encoder shells out.
- The ZMBC re-encode is mandatory — see `` R.1 — the codec on
 disk is always the project's own, never a verbatim DOSBox bitstream.
- Audio frames are sliced per VFR step exactly (`floor((n+1)·R) − floor(n·R)`
 per `` R.8) — never the header's sample rate.
- **Multi-input concat (§6.32 / ):** `--from-video` is repeatable.
 Both concat modes (auto-detected sequences AND explicit `--concat`)
 use per-GOP variants: mismatched (width, height, pixel_format,
 framerate) are tolerated — each GOP keeps its own native resolution +
 pixel format (header stores max dims + greedy-max pixel format; per-GOP
 `gop_width`/`gop_height` + `gop_pixel_format` byte), and mismatched
 framerates keep each GOP's own cadence (header states the first input's
 rate; removed the old `-r` coercion). Audio must still match (one
 audio stream per file). `--loose-concat` re-encodes every input to the
 first input's spec (per-input ffmpeg invocation with pix_fmt + scale,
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

Hot-keys (M / O / B / T / P / ±10 / Screenshot env) livein `crates/zmbc-player/src/main.rs`. The seekable path uses the seek index to
jump to the nearest prior keyframe, then decodes forward — never from
frame 0, never based on `frame_count` alone.

### 6.3 Web playback: `.zmbc` → browser canvas

```mermaid
flowchart TD
    OPEN["ZmbcRemoteFile.open
ONE Range request: header + §E.7 index + first GOP blocks"] --> SIZE["Content-Range → total size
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
> the web player's normal mode, not a design target. `ZmbcRemoteFile.open()`
> issues ONE initial `Range` request covering the header, the §E.7 at-start
> index and the first GOP blocks; the same response doubles as the
> Range-support probe and reports the total file size via `Content-Range`
> (its surplus is retained as `_initialChunk`, so the first GOP batch never
> re-downloads it). Every subsequent read goes through `fetchFrameRange`,
> which fetches ONE exact GOP-aligned byte span covering at least
> `MIN_UNDECODED_GOPS` (2) GOPs, grown to the 1 MiB `MIN_BATCH_FETCH_SIZE`
> floor when two GOPs total less, capped at `MAX_BATCH_FETCH_BYTES` (8 MiB)
> — no fixed-size grid alignment, so a request is never smaller than 1 MiB
> and never wastes bytes on alignment padding. The prefetch pipeline
> (`_ensurePrefetchPipeline`) refills that span whenever fewer than 2
> undecoded GOPs are cached or in flight, and fetched blocks live in the
> byte-bounded `_gopBuffer` LRU so seeking back into a recently-played block
> costs no HTTP request. `bpp` comes from the file header
> (`bppFromPixelFormat`), not a hardcoded constant.

### 6.4 Inspection: `.zmbc` and/or `.avi` → HTML report

```mermaid
flowchart LR
    subgraph DEOCODE["Decode"]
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

    style DEOCODE fill:#16213e,stroke:#0f3460
    style REPORT fill:#0f3460,stroke:#533483
```

The `zmbc` subcommand emits a single self-contained HTML report with
frame-size distribution charts, decoded snapshots (as base64-embedded
PNG), and CRC verification. The legacy `avi` and `compare` subcommands
were removed; for historical AVI comparison, use the archived
`zmbc-inspect` binary from before commit `a321b94`.

### 6.5 Thumbnail grids — 4:3 cell rendering

> **Player vs thumbnails.** Thumbnails always stretch to a fixed 4:3 cell
> (below). The web *player* follows the header's `display_aspect_ratio`
> instead: `PAR_4_3` stretches rows by 1.2 (320×200 → 4:3), `PAR_SQUARE`
> shows stored pixels, and the viewer can force square pixels with the
> 4:3 / 1:1 toggle (`Renderer.setPixelAspect`, `display-controls.ts`).

Thumbnail contact sheets are generated in four places, all sharing one
rendering rule so the studio slider, browse cards, and moderation view
agree on what a GOP looks like:

- **Encode-time** (`zmbc-encoder encode --thumbgrid`, ) — the
  `<stem>-thumbgrid.avif` contact sheet (fixed geometry: 8 columns × N
  rows of 160×120 cells, at most 64 cells — every GOP up to 64, else
  every Nth keyframe (stride = ceil(gop_count/64), ending on the final
  GOP's keyframe); no `layout.json`) and the
  `<stem>.thumb.avif` card (fixed 4:3 320×240 stretch) are written
  next to the output, and `thumbnail_frame=<N>` is stamped into the file's
  META chunk.
- **Upload page** (`zmbc-encoder-wasm` `render_zmbc_thumbgrid`, driven
  by `encode-worker.ts` / `upload.ts`) — the browser-side mirror of
  `zmbc-inspect thumbgrid`: same keyframe early-stop, bilinear
  cells and fixed geometry, but decoding only the sampled keyframes.
  After an AVI transcode the grid renders INSIDE the encode worker
  before the result is posted; direct `.zmbc` uploads render it in a
  one-off worker in parallel with the `.zmbc` POST (≤ 1 GiB — larger
  keep the relay's grid, since the upload page never materialises
  multi-GB files). Real AVIF via Rust ravif in every browser (canvas
  AVIF export doesn't exist in Chromium/Firefox). The grid is uploaded
  as `<stem>-thumbgrid.avif` right after the `.zmbc` (overwriting the
  relay's grid), so the studio thumbnail picker / watch scrubber /
  browse cards have thumbnails the moment the post-upload redirect
  lands — no server-side wait; the transcode result card previews the
  exact grid uploaded.
- **Inspection** (`zmbc-inspect thumbgrid`) — the same fixed-geometry
  AVIF for any existing `.zmbc` (the upload-moderation path; the
  presign relay renders it at upload time).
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

    ENC --> ENC_BIN["$ZmbcEncode$"]
    PLAY --> PLAY_UI["Desktop UI"]
    INSP --> INSP_BIN["$ZmbcInspect$"]

    BUILD --> WASM["wasm-pack build crates/zmbc-decoder-wasm"]
    WASM --> WASM_OUT["zmbc_decoder_wasm_bg.wasm"]
    BUILD --> ENC_WASM["wasm-pack build crates/zmbc-encoder-wasm"]
    ENC_WASM --> ENC_WASM_OUT["zmbc_encoder_wasm_bg.wasm"]

    WASM_OUT --> BROWSER["frontend/zmbc-web-platform/
(Vite + TS)
browse / watch / player / encode"]

    ENC_WASM_OUT --> BROWSER

    BROWSER --> STATIC["Static browser build"]
```

CI gates (mirrored locally by prek) — deliberately cheap-first:

1. `cargo clippy --workspace --all-targets -- -D warnings` — every
 workspace target (lib + bin + tests) clippy-clean. Hard-fails a dead
 field or new public primitive with `too_many_arguments` before any
 compile-time spend.
2. `cargo fmt --all -- --check` — rustfmt-clean tree-wide.
3. `cargo build --workspace --all-targets` — every target must still
 build so a broken `#[cfg(test)]` helper fails fast.
4. `cargo test --workspace` — runs everything in step 3's output.

The prek pre-commit mirrors steps 1 + 2 locally; `cargo test` and
`cargo build` are too slow for a commit gate and stay CI-only.

---

## 8. Invariants the architecture enforces

The design intends — and the code paths intend — to keep these
**non-negotiable** invariants. Any code that violates one is by
definition a bug, not a style issue.

### 8.1 Container invariants

- **Magic.** Every `.zmbc` file starts with the 4-byte ASCII magic at
 offset 0. Wrong magic → `ZmbzError::BadMagic(magic: [u8; 4])`.
- **Version.** Always Version 1 (LE `0x01, 0x00`). New field meaning → bump /
 redefine; there is no-vintage-compat layer.
- **Self-description.** A decoder never takes `bpp` / `framerate` /
 `audio_sample_rate` as CLI args. It's all in the header.
- **Exact rational framerate.** `Framerate.num > 0 && den > 0`. The
 uint32 pair is the source of truth; never convert through floating
 point for cadence math.

### 8.2 Integrity invariants

- **Per-chunk CRC-32C.** Every top-level block is wrapped in a
 fourcc-chunked `[name / length / CRC-32C / content]` envelope.
 Each chunk's CRC is verified independently at parse time as a hard
 error — see [`ChunkCrcMismatch`][../crates/zmbc-core/src/error.rs].
- **No unbounded decompress.** Per-GOP decompression is bounded by
 `gop_video_uncompressed` (declared by the keyframe block, hard
 error on mismatch). Per-keyframe body bytes are bounded by
 `keyframe_decompressed ≤ framebuffer_size + 769` — the 769 is
 the 1-byte inner flags prefix + the optional 768-byte pal8 palette
 picked up only when the inner keyframe's HAS_PALETTE bit is set
 (pal8 keyframes only). Per-delta opcode-stream bytes are bounded
 by **`framebuffer_size × 4`** — the worst-case ~3× bppb=1 per-pixel
 XOR plus 1× headroom for raw-block fallbacks (see
 [`docs/FORMAT.md`](FORMAT.md) §Parser Safety for the formal
 derivation). The `GopBlock::read` path
 reject sizes exceeding remaining file bytes.

### 8.3 Audio invariants

- **Lockstep by deterministic math.** Per-frame audio boundaries are
 derived from the header's exact rational framerate via
 `floor((n+1)·R) − floor(n·R)`. The GOP's audio is one continuous FLAC/Opus
 stream in the same GOPBlock. No separate audio track; A/V sync is
 impossible by construction.- **Standalone audio stream per GOP.** Each GOPBlock's `gop_audio_payload`
  is a complete FLAC stream (with one `STREAMINFO` metadata block per
  GOP) or an Opus stream spanning the GOP's full audio. A seek to a new
  GOP decodes its audio in isolation; intra-GOP seek decodes forward
  from the GOP's audio start.

  > **Opus vs FLAC size.** When size is critical, `--audio-codec opus`
  > trades lossless audio for a 50–70% reduction in the audio payload:
  > at 128 kbps (transparent quality for most capture content), Opus
  > compresses to between a third and half of FLAC's file size. See
  > the per-GOP breakdown in `encode --report` for real measurements per
  > capture.

### 8.4 Codec-stack invariants

- **State isolation.** The new codec is stateless across frames. The
 prior codec was stateful (continuous zlib stream) and has been removed
 along with the `avi`/`compare` subcommands from `zmbc-inspect`.- **Re-export aliasing is symmetric across the type families** (resolved in §9.4):
 - **Codec types.** `ZmbzDecoder` / `ZmbzEncoder` (live under `zmbz` prefix; no `Zmbc*` alias — intentional: the codec layer stays `zmbz`).
 - **Container types.** `ZmbcReader`, `ZmbcHeader`, `ZmbcIndex` are the canonical names (`.zmbc` container types). `ZmbzHeader` → `ZmbcHeader`; `ZmbzIndex` → `ZmbcIndex` (symmetric backward-compat aliases). `ZmbzError` stays canonical (shared codec+container); `ZmbcError` is the backward-compat alias.
 - **Seekable reader.** `SeekableZmbcReader` (already carries the `Zmbc` prefix directly — no alias needed).
 - `ZmbcWasmDecoder` (in `crates/zmbc-decoder-wasm/src/lib.rs`) holds a `ZmbzDecoder` as its `decoder` field — the wasm binding is the only consumer of the symmetric container-codec pair in production today.

---

## 9. Open architectural issues (must-fix before any release)

These are the **architectural** issues — not just bug fixes — that decide
whether the codebase is "an experimental project" vs "a shippable
preservation pipeline". Each blocks a non-cosmetic downstream capability.

### 9.1 Encode memory explosion (CRITICAL — `` top priority) — RESOLVED

The streaming-only encode path (commit series ending at the current
HEAD) processes one GOP at a time via an `ffmpeg` pipe so long captures
never OOM. The non-streaming `run_encode_from_video` path was removed;
`--streaming` is now the only `--from-video` path.

### 9.2 Web-player range-request seek (FH.4) — RESOLVED

Range-request seek is live in the web player: `Decoder.loadStreaming()` +
`ZmbcRemoteFile` is the default playback path (see §6.3), and seeks repoint
that pipeline at the target block via `decodeFrameAt` — a seek-miss fetches
a fresh GOP-aligned span (≥2 GOPs, 1 MiB floor, 8 MiB cap) through
`_fetchBlockBatch`, while the `_gopBuffer` LRU makes seeks back into
recently-played blocks cost no HTTP request. `bpp` is read from the file
header (`bppFromPixelFormat`), not hardcoded. The full-file-fetch fallback
survives only for `loadFromArrayBuffer()` (a file already in memory, e.g.
drag-and-drop).

### 9.3 `peek_frame_type` misclassification (`` O.1) — RESOLVED

Fixed in commit `2111bc5`: `peek_frame_type` now reads exactly 1 byte
directly from the decompressor (no cap needed). The old 64 KiB cap bug
is fixed.

### 9.4 Naming consistency (audit in this conversation) — RESOLVED

`zmbv` / `zmbz` / `zmbc` are used inconsistently across docs, type
names, and the on-disk magic. Until the rename-scope is decided and
applied, an in-the-loop reader has to track which prefix means what on
each line. See the audit (40+ findings) for the canonical mapping
suggestion and the per-class action list.

### 9.5 FORMAT.md sync (`` O.8) — RESOLVED

The untracked conflict file was dropped per O.8 (the rewrite was
factually mixed — fabricated identifiers, wrong §7.5 claim, stale
naming). The tracked `docs/FORMAT.md` is now the single source of
truth, synced with the GOP-atomic GopBlock layout, per-GOP seek index,
and Pixel Sample Layout (O.2a) + Spec Notes E2–E5 (O.7a).

### 9.6 S3-compatible object storage (media bucket)

The project uses an S3-compatible object store as the production media
backend. Any S3-compatible provider works (MinIO for local dev, AWS S3, etc.).
The web player (nginx + Vite-built SPA)
proxies media requests to the S3 bucket. The bucket creation and S3
access key setup are gated on having an account with an S3-compatible
provider.

---

## 10. Where to read next (engineer onboarding path)

If you just landed in the repo and want to understand it, read in this order:

1. **[README.md](../README.md)** — what this project is, why it exists,
 quick install + run.
2. **[FORMAT.md](FORMAT.md)** — the byte-level format specification.
3. **[ARCHITECTURE.md](ARCHITECTURE.md)** (this file) — the system
 structure + data flows.
4. **[docs/FORMAT.md](FORMAT.md)** — the byte-by-byte container
 spec.
5. **[crates/zmbc-core/src/lib.rs](../crates/zmbc-core/src/lib.rs)** — the public
 surface area of the crate that everything depends on.
6. **[ROADMAP.md](ROADMAP.md)** — what still needs doing.

After those six the codebase should be navigable end-to-end. From there,
read the relevant crate's `src/main.rs` for CLI surface, then dive
into the `crates/zmbc-core/src/{header,frame,footer,decode,encode,reader,
seekable,error}.rs` modules for the implementation.

---

## Format constants (reference)

The .zmbc container (Version 1) uses a 36-byte header with magic bytes ZMBC,
max dimension 8192, GOP default of 255 frames, and fixture guard threshold
of 50 MiB.
