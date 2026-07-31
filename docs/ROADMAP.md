# Roadmap — ZMBC Video Platform

Forward-looking work for the project, organised by **tier**. The single source
of truth for both open items and the historical audit trail (the
`## Recently Landed` section below).

**Tier legend** (top = blocks everything below):

| Tier | Meaning | Status markers |
|---|---|---|
| **§A** | Active in-repo work — pick up any time, no external blockers | `[ ]` open |
| **§B** | Blocked on external resources (hardware / accounts / upstream) | `[~]` blocked |
| **§C** | Cosmetic / nice-to-have — last-priority parking lot | `[ ]` open, `low` |

**Note on tombstoned § IDs (§3.X, §4.X older, §6.X).** Items that already
landed (currently in the `Recently Landed` audit trail below) keep their
**old § IDs verbatim** so commit-message archaeology remains grep-able.
Future contributors: do **not** renumber §A/§B/§C slots; new items append at
``, `§B.M+1`, `§C.K+1` within the appropriate tier.

**Tombstoning override (2026-07-20).** This convention was partially
overridden on 2026-07-20: closed `[x]` §A-tier entries may now be
stripped from the active tracker on explicit direction (rather than
tombstoned verbatim). The corresponding `[current]:` Recently Landed
audit-trail entries remain canonical archaeology; recover the stripped
text via `git log --all -- docs/ROADMAP.md` + `git show <commit>:docs/ROADMAP.md`.
§3.X / §4.X / §6.X tombstoning is unchanged. The / / 
strip event is recorded inline in the §A tier Status: header below.

---## Recently Landed (Audit Trail)

| Date | ID | Summary |
|---|---|---|
| 2026-07-31 | — | **Web player streaming & cache utilization audit — byte cache was never used during playback.** The player has two caches — the in-flight prefetch queue and the bounded raw-byte `_gopBuffer` — and in steady state the prefetch queue served everything while `_gopBuffer` stayed empty, so everything wired to `_gopBuffer` read zero exactly when playback was healthy. `bandwidthEstimate` read ~0 (`_recordFetch` lived only in `_getBlockBytes`, but playback consumes blocks via `_decodeNextBlockInBackground` → `_swapInNextQueue`, and the queue entry was then dropped by the prune filter); `gopCacheSize`/`gopCacheBytes`/`cachedBlockRanges` reported an empty cache, blanking the cached-scrubber bars and the perf plot's cache area. `_gopBuffer` also could not serve the seek-back its 20-entry size was chosen for — entries were deleted on read *and* the buffer was cleared on any backward seek. Now: bytes are recorded and retained where the request is created (accounting independent of the consuming path); `_gopBuffer` is a keep-on-read LRU bounded by **bytes** (24 MB, vs an entry count that meant ~1 MB/block at GOP 500 but ~140 KB at `--kfN` 64) and survives seeks, since compressed GOP bytes are position-independent. Two correctness fixes retention forced: `_decodeBlock` was *transferring* `blockBytes.buffer` to the worker (detaching it — retaining that array would have cached a zero-length buffer, which is why the cache was consume-on-read), so the worker now gets a copy; and because blocks now persist the prefetch fill loop's skip-resident branch left `_prefetchBlockIndex` stale, which `_decodeNextBlockInBackground` never validated — it would decode an already-played block and label its frames as the upcoming GOP, serving wrong pixels (pointer now advances for resident blocks, plus a fence refusing any block but `_currentBlockIndex + 1`; both regressions verified to fail against the unfixed code). Deploy side: media had `proxy_cache off` and no Cache-Control while static assets got `expires 1y`, so every re-fetched range hit the origin — `.zmbc` now `immutable`, `manifest.json` `no-cache`, rest 300s, via `map $uri` rather than `if { add_header }` (an `add_header` inside `if` starts a fresh header set and would silently drop the CORS headers range playback needs); mirrored in `public/_headers`. Also fixed both Containerfiles' `envsubst` allowlists, which omitted `${OBJECT_KEY_PREFIX}` (and staging listed `${S3_BUCKET}` while its template uses `${MEDIA_BUCKET}`) — either would have emitted a literal `${VAR}` into the generated config. Corrected the module doc claiming all chunks batch to ≥256 KB (only the cold-start/seek-miss path batches; benign at default GOP sizes, not for `--kfN`). 253 vitest passing; both nginx configs pass `nginx -t` and the map was checked against a live nginx. **Deferred: ** (two whole GOPs of RGBA held in memory), **** (empty prod `OBJECT_KEY_PREFIX`). |
| 2026-07-31 | | **Generic platform audit — shipped.** See `[current]:` entry in knowledge.md. |
| 2026-07-31 | | **Per-GOP PAL8 auto-detection — shipped.** Encoder counts unique colours per GOP; re-encodes ≤256-colour GOPs as PAL8 with a luma-sorted palette. Adds `FLAG_PER_GOP_PIXEL_FORMAT` (bit 5), `gop_pixel_format: Option<u8>` on `GopBlock`, header flags back-patch in `footer_tracker.rs`. Gated behind `--no-per-gop-pal8-detect` (default on). |
| 2026-07-31 | | **Write metadata into the .zmbc META chunk — shipped.** CLI `pack --meta KEY=VALUE` writes a META chunk after the header. WASM encoder: `metadata_json` param on `encode_avi` / `encode_avi_with_progress`. WASM decoder: `parse_metadata_json` exported for upload portal prefill. Farm: `_stamp_zmbc_meta_chunk()` stamps Pouët const fields via `tags set` after encode (non-blocking, `asyncio.to_thread`). |
| 2026-07-31 | /| **API consolidated onto one Cloudflare Worker (`workers-rs`); thumbnail sheets encode as WebP lossy q75, falling back to indexed PNG8 when smaller** — supersedes the two-API split recorded below, same day. The split assumed thumbnailing could not fit a Worker; benchmarked over 17 captures (13 sheets / 468 keyframe cells production-shaped, 70 sheets / 3,968 cells deep-sampled) and disproved. Chosen strategy is **0.42× / 0.39× the size of WebP-lossless-everywhere at 53-81 ms/sheet**; PNG8 wins 7/13 and 46/70 sheets, so it is the common case rather than an edge case. Quality was verified by eye on rendered samples across all three pixel formats: no visible difference between q75 and q90 at half the bytes. AVIF was rejected despite better truecolour compression (Xrgb8888 0.45×, Rgb565 0.31× vs lossless) because it costs ~1 s/sheet and lossy WebP q75 beats it on both axes (0.58× size, ~10× faster); AVIF quality is also free of charge on speed (q40 and q85 both ~0.97 s), so it cannot be tuned into range. Lossy on palettised content is counterproductive — VP8's YUV420 chroma subsampling floors the error regardless of quality (mean Δ 5.66 at q50 → 4.14 at q90 on `1337-m1`) and is bigger than lossless there — which the PNG8 branch covers. `gamut-webp` supplies both modes in one pure-Rust wasm32 crate at 0.04 MB gzip, vs `ravif` 0.26 MB. 64-cell sharding stays, justified by the 245 MB grid buffer at 500 MB uploads rather than the encoder. Pre-ship gate: `gamut-webp` is v0.3.0 — samples decoded clean under libwebp, but a full conformance + browser-decode run is required. |
| 2026-07-31 | /| **Data layer: Upstash Redis → Cloudflare D1 (planning change, nothing was implemented)** — the planned catalog + social store moves to serverless SQLite, consolidating the stack on Cloudflare alongside Pages and R2. Key consequence: **D1 has no browser-safe credential**, so the item 5 design that embedded a read-only Redis token in the SPA is gone — a Cloudflare Worker with a D1 binding becomes the sole database client and the only data API, while Cloud Run keeps presign and the decode-heavy validation. Catalog freshness switches from pub/sub + regeneration to **write-through**: the server-side check inserts the row transactionally on a valid verdict, so the catalog is never stale, is idempotent on `object_key`, and has no rewrite race. Redis' free TTL is replaced by explicit expiry columns on `watching`/`rate_limits` plus a housekeeping cron (correctness lives in the `WHERE` clause). Trending stops being a maintained sorted set and becomes a join. Static `manifest.json` remains fully supported for forks that run no Worker. |
| 2026-07-31 | | **Static-host deployment — configurable media base URL** — the SPA reached media only through same-origin paths that nginx `proxy_pass`ed, hard-wiring a reverse proxy into every deployment. New `frontend/zmbc-web-player/src/media-base.ts` resolves media against `ZMBC_MEDIA_BASE_URL` (runtime `window.*` first, build-time `define` fallback); empty = same-origin, so the proxy topology is byte-for-byte unchanged. `loadManifest()`, the upload portal and the studio go through it. Added `.github/workflows/deploy-web-player.yml` (opt-in on `PAGES_PROJECT`, fails when the media base is empty — otherwise the bundled `public/manifest.json` placeholder silently shadows the real catalog) and `public/_headers` mirroring the nginx security headers. Fixed two latent bugs: Vite's `define` was keyed on `window.ZMBC_*`, folding every read to the build-time literal and making the documented runtime-injection path (and the studio E2E's upload-URL stub) a no-op; and the documented CORS `ExposeHeaders` list omitted `Content-Length`/`Accept-Ranges`, which breaks cross-origin seeking with no console error. 21 unit tests added; docs updated across `DOWNSTREAM.md` §2.2/§4.2/§4.5/§5.3 and `ARCHITECTURE.md` §4. |
| 2026-07-31 | — | **Web encoder progress — probe-phase reporting + floor clamp** — WASM encoder's `encode_avi_with_progress` fired progress only per-GOP, but the pre-GOP content-zoom probe decodes ~5/6 of the stream, freezing the bar ~194 s on `the-wild-bunch.avi` (17,367 frames) with the dev build. `encoder.rs` now reports throttled probe-phase progress (initial tick at 1%, probe ticks mapped into [0.02, 0.42), park at 42%, GOP phase [0.42, 1.0)); `encode.ts` + `upload.ts` floor early ticks at `Math.max(5, …)`. Regression fences: `encode.test.ts` unit test (320-frame synthetic AVI — first tick 0.01, monotonic, >2×GOPs ticks, ends 1.0) + `upload-transcode-progress.spec.ts` E2E (real `#/upload` flow — first displayed tick in [5,10], monotonic, ends 100%, 320 frames). First tick 194 s → 0.3 s (dev) / 816 ms (release); release full encode 360.5 s, no externref bug in this Chrome environment. |
| 2026-07-30 | — | **Performance plot + cached scrubber + accurate bandwidth tracking** — Decoder-side sliding-window bandwidth estimator (`_recordFetch`, `BANDWIDTH_WINDOW_MS=2000`) replaces heuristic GOP-cache-delta estimation. Cache introspection getters (`gopCacheSize`, `gopCacheBytes`, `prefetchQueueLength`, `cachedBlockRanges`) on the Decoder. Performance plot canvas in details overlay showing cache/bandwidth/decode-time curves. Cached scrubber overlay shows accent-colored GOP cache bars on the timeline. GOP boundary hiccup fix: `refreshPrefetch()` called after each frame decode. 18 new unit tests for cache/bandwidth getters. Test fixes: `makeData()` defaults for new fields, stricter audio-FLAC assertion. |
| 2026-07-30 | §C.5 | Colour highlight selector — accent colour picker with 5 presets (gold, cyan, magenta, green, rainbow auto-cycle), `colour.ts` shared module exported from `zmbc-web-player-shared`, fixed-position swatch UI in page header, `prefers-reduced-motion`/`prefers-contrast` respect for rainbow animation. Shipped across frontend. |
| 2026-07-30 | — | S3 object key prefix rename: `zmbc-tv` → `lowres-stream` sweep across farm (`app.py`, `avi-to-zmbc.sh`, `specs.md`), deploy (`up.sh`, `nginx.conf`, `compose.yaml`), presign (`app.py`), docs (`DOWNSTREAM.md`, `ROADMAP.md` §C.4), and frontend (`vite.config.ts`, `upload.ts`). Consistent naming across all services. |
| 2026-07-30 | Presign | S3 presigned POST relay service — `backend/zmbc-s3-presign/` lightweight FastAPI endpoint using boto3 `put_object` with SigV4. Returns `{ url, fields, bucket, objectKey }` compatible with upload portal's presigned-POST contract, then relays the file to S3. Integrated into `up.sh` as a managed service on port 8001. Full E2E verified: health check, credential exchange, relay upload, file accessible at CDN URL. `cargo test --workspace` passes. |
| 2026-07-29 | — | Cargo.toml dependency path fix (`../../`→`../`) for `zmbc-encoder-wasm`; WASM encoder rebuilt (dev+release); E2E verification: `test_demo.avi` (320×240, 10 frames) and `minimal.avi` (4×1, pal8) encoded & play back in browser; vitest 131/131, cargo test ~380/380, clippy clean. |
| 2026-07-29 | §C.1 | Structured logging — `log` + `env_logger`/`wasm-logger` facade across 6 Rust crates (~120 `eprintln!` → `log::*!`); `RUST_LOG`-based filtering; WASM logger init; help/usage text and test diagnostics kept as `eprintln!`. |
| 2026-07-29 | Farm | Replaced local Pouët SQLite DB (PouetDB class) with direct HTTP API calls to api.pouet.net. Removed 120+ lines of SQLite code. |
| 2026-07-29 | §C.3 | Browse card thumbnail hover animation — 8-frame cycling at 150ms, mouseenter/mouseleave, full-file load() instead of loadStreaming() to avoid noisy range-request warning. |
| 2026-07-29 | — | IndexedDB storage removed — media lives in S3 only. Deleted storage.ts + 5 test files, removed save-to-collection from encode.ts, simplified upload.ts and browse.ts. |
| 2026-07-28 | §9.4 | Naming audit — ZmbzHeader/ZmbzIndex → ZmbcHeader/ZmbcIndex; ZMBV_KEEP_TMP → ZMBC_KEEP_TMP; zmbv_* prefixes → zmbc_*; doc sweep. |
| 2026-07-28 | §C.3 | AVIF for thumbnails/screenshots — browser canvas, desktop player, Rust reports, farm. All shipped. |
| 2026-07-28 | | Studio upload + AVI→ZMBC transcode-on-upload & browse AVI drop zone (formerly ). |
| 2026-07-27 | | Desktop player CRT shaders — ghosting/burn-in, 9 GLSL programs, keyboard shortcuts (C/X/Z/V/F1). |
| 2026-07-27 | Studio | `#/studio` route — metadata editing form, Pouët search, thumbnail selector, `.meta.json` save. |
| 2026-07-27 | Farm | Stripped metadata editing UI from farm (moved to studio). Farm now encode-pipeline only. |
| 2026-07-27 | Arch | Four-service model documented: farm, web-player, studio, media. |
| 2026-07-26 | | Concat frame-count drift fix — `-vsync 0` + unconditional input-boundary GOP flush. |
| 2026-07-25 | | Fourcc-chunked container — RIFF-inspired chunk wrapper, 36B header, ~4,370 ins/64 files. |
| 2026-07-23 | Farm | Pouët API metadata integration into farm pipeline (META-1 worker, confirmation gate). |
| 2026-07-22 | | Streaming GOP pipeline for web encoder — peak WASM heap 2.0GB→295MB (720×400, 30s). |
| 2026-07-22 | Repo | Reorg: renamed `zmbc-server`→`zmbc-decoder-wasm`, merged simple player, moved encoder. |
| 2026-07-22 | Farm | Test run verified — 18 AVIs detected, 2 MKV completed, 0 failures. |
| 2026-07-22 | CI | `cargo-audit` prek hook added (pre-push dependency vulnerability scan). |
| 2026-07-20 | F1 | Debug dashboard: GOP cache hit rate, decoder scratch, audio buffer fill, `bpp_bytes` helper. |
| 2026-07-19 | §6.32 | `--loose-concat`/`--multi-res` + per-GOP dimension plumbing (commit `4134ed2`). |
| 2026-07-19 | §6.32 | Multi-file `--concat` shipped + `zmbc-concat.sh` helper. |
| — | | Phase 1 + 2a: zlib deprecation warning + `--mode zlib|zstd` flag redesign. Phase 2b deferred. |
| 2026-07-19 | | Opus `verify` subcommand codec-aware fix (commit `f5307cba`). |
| 2026-07-19 | | Concat 2-frame drift audit closed (root cause: ffmpeg `-vsync` CFR). Fix deferred to . |
| 2026-07-19 | -11 | GLM.md audit promoted to ROADMAP entries (copy_motion_block, decoder allocs, server fetch, memory doc). |
| 2026-07-18 | | Streaming GOP video decoder — `GopStreamDecoder`, 18 regression fences. |
| 2026-07-18 | | Audit-followup closure — 6 commits (SKIP fence, multi-GOP parity, 22-fixture e2e sweep, error pins). |
| 2026-07-17 | §6.31 | Memory estimation — `estimate_peak_memory()` with 8-component breakdown, wired into `--report`. |
| 2026-07-17 | §6.33 | Streaming decode audit — `memory-budget-assert` feature flag. |
| 2026-07-17 | §6.34 | Per-GOP dimensions shipped — 28-byte lead-in with `gop_width`/`gop_height`/`gop_par`. |
| 2026-07-17 | §6.35 | Per-GOP framerate/audio — 15-byte `GopTimeAudio` block. |
| 2026-07-17 | §6.21 | CONTRIBUTING.md + CODE_OF_CONDUCT.md reviewed and gaps filled. |
| 2026-07-17 | §6.22 | CHANGELOG.md + VERSIONING.md confirmed done. |
| 2026-07-17 | §6.36 | QOI experiment removed (bad fit for the codec). |
| 2026-07-17 | Docs | `docs/DEPS.md` created (18 Rust deps, ffmpeg, NPM, CI tools). |
| 2026-07-17 | Tests | Concat e2e tests fixed (3 `--from-video` arg-order failures); clippy lint-clean (5 fixes). |
| 2026-07-16 | Format | Header reorder: `AudioBitsPerSample` moved to `0x0E`, grouping audio fields contiguously. |
| 2026-07-14 | §4.2 | Audio/video coverage landed (PCM bit-exact per frame, RGB888 24-bit, VFR fixtures, fixture guard). |
| — | §6.11 | Web-player dedup — `AudioPlayer`, `escapeHtml`, `gopAudioOffset` extracted to shared lib. |
| — | §6.15 | Inner-ZMBV SKIP bit — `INNER_FLAG_SKIP_FRAME = 0x08`, 1-byte skip-frame deltas. |
| — | §6.18 | `detect_zoom` audit closure — 7 named test cases pinning exact-match-first ordering. |
| — | §6.20-29 | License files, `.gitattributes`, SECURITY.md, cargo-audit/deny CI, crate splits, MSRV policy. |
| — | §6.37 | Benchmark archive + historical trend — `--archive` flag, per-run reports, trend.md. |
| — | O.9b | GOP-block consolidation: one `GopBlock` per GOP, continuous FLAC per GOP. |
| — | T.8/T.7 | Display Aspect Ratio (PAR 4:3) byte + auto-rescale for zoomed DOS captures. |
| — | — | Default GOP size changed to 256 frames (was `round(10 × fps)`). |
| — | — | `--zlib-level` plumbing, dead-encoder fix, batch-script parallelism, `--kf50` variants, Opus audio. |
| — | `7e7a41a` | Historic-comment cleanup: `pre-O.9b` → `per-frame`, clippy silence. |
| — | `a321b94` | Docs & Workspace consolidation: dropped `web/`, deleted `TASKS.md`, introduced `knowledge.md`. |

---

## §A — Active in-repo work

**Status:** 15 active open + 1 deferred post-1.0
. –`[x]` closed entries were stripped from
this tier body on 2026-07-25; their closure narratives remain in the
`[current]:` audit-trail entries above as canonical archaeology
record. Pick up any time; is gated on §B.2 (S3 bucket).

### Desktop player: ffmpeg-backed general player (NOT FOR NOW)

**Status:** [ ] open — Priority: Medium

**Two-phase plan:**

1. **Rename current `zmbc-player/` → `zmbc-player-minimal/`** — the
existing egui/eframe desktop player that decodes only `.zmbc` files via
`zmbc-core`. Serves as a reference implementation. Workspace `Cargo.toml`
and CI scripts need updating to reflect the rename.

2. **Create a new `crates/zmbc-player/` that also uses ffmpeg as a decoding
backend** to support playing any video format — MP4, MKV, AVI, MOV, etc.

**Two architectural approaches:**
- **Pipe-based** (`ffmpeg` subprocess): Mirrors how `zmbc-encoder` already
  works. Latency is higher per-frame but adequate for VOD playback. Seeking
  restarts the ffmpeg process at a new `-ss` position.
- **Library-based** (Rust bindings to `libav*`): Use `ffmpeg-next`. Frame-
  accurate seeking, direct buffer access. Increases build complexity.

Reuses the existing `PlayerApp` UI shell, cpal pipeline, and `ui.rs`
helpers from the current minimal player. New: `ffmpeg_decoder.rs` module +
format-agnostic clock/sync layer.

**Scope note:** ~50-100 person-hours for pipe-based first cut, more for
libav*.

**Gating:** §C.1 (structured logging) becomes more relevant here — ffmpeg
diagnostics should go through a logging facade.

### Deprecate zlib — zstd is better in every way

**Status:** Phase 1 done / Phase 2a done / Phase 2b deferred.

The `-m 0|1` / `--mode 0|1` numeric flag was replaced with `--mode zlib|zstd`
(opt-in zlib; default is `zstd` when no flag is given). Phase 1 (the warn-
only step) shipped originally with a stderr notice on `--mode 0` /
`--zlib-level`; after the `--mode` flag redesign, `warn_zlib_opts()`
now fires when `--mode zlib` or `--zlib-level` is passed explicitly. The
deprecation warning for `--mode zlib` remains active. `docs/DEPS.md` notes
that `flate2` is encoder-deprecated but decoder-side permanent for legacy
archives.

Zlib (`CompressionType::Zlib`, backed by `flate2`) is strictly inferior
to Zstd (`CompressionType::Zstd`):

| Metric | Zlib | Zstd |
|---|---|---|
| Compression ratio | Baseline | ~20-40% smaller at default level 19 |
| Wasm support | No (`flate2` native only) | Yes (`zstd` has `wasm` feature) |
| Rust ecosystem | Stable | Active, maintained by Facebook |
Zstd is the default compression. Use `--mode zlib` to opt into zlib for
compatibility with tools.

**Why keep zlib in the decoder:** Archives encoded with zlib already exist
in the wild (the `avi-zmbc/` test fixtures). The decoder MUST keep
`CompressionType::Zlib` for the foreseeable future. Deprecation is
encoder-only; decoder side stays forever.

**Phase 1 -- Warn (done):** Emit deprecation warning on stderr when
`--mode zlib` or `--zlib-level` is passed. Update `zmbc-encoder --help`,
benchmark scripts to zstd-only. Update `docs/DEPS.md`.

**Phase 2a -- Redesign `--mode` flag (done):** Replaced `-m 0|1` / `--mode
0|1` with `--mode zlib|zstd` (default `zstd`). Updated all shell scripts,
tests, and docs.

**Phase 2b -- Remove zlib encode path (future, post-1.0):** Remove
`CompressionType::Zlib` from `ZmbzEncoder::new()`. Remove `--mode zlib`,
`--zlib-level` CLI flags. Remove the encoder's zlib write path.
Decoder side stays for files.

### Studio upload portal + S3 CDN

**Status:** [ ] open — Priority: Medium — Upload portal frontend shipped (`#/upload` route, drag-and-drop, progress bar, presigned POST, WASM header parsing, auto-redirect to studio). **Dev backend shipped**: `backend/zmbc-s3-presign/` FastAPI relay service, integrated into `up.sh` on port 8001, writes to media bucket directly via boto3 `put_object`. Production presigned URL hardening gated on + §B.2.

Design and build the studio upload portal (`#/upload` route) and wire it
through to an S3-compatible object store. Uploaded files are then
available for metadata editing in the studio and streaming in the web player.

**Architecture:**

The farm bulk-encodes AVIs to `.zmbc` files (batch pipeline, no interactive
upload). Completed encodes are uploaded directly via the **studio** web
portal (`#/upload`) by the operator:

```
Batch encode: farm → local disk → operator picks files → studio upload (#/upload) → S3
Metadata:     studio (#/studio?url=...) → operator edits metadata → download .meta.json sidecar
```

**Design deliverables:**

1. **Upload portal** (`frontend/zmbc-web-player/src/upload.ts`, `#/upload`):
   - Drag-and-drop `.zmbc` file upload with progress bar
   - Presigned POST to S3 endpoint
   - Header parsing via WASM decoder for file metadata display
   - Auto-redirect to studio (`#/studio?url=...`) after upload for metadata
     editing

2. **Webplayer integration**:
   - `manifest.json` / `catalog.json` generator that scans the S3
     bucket and produces the capture manifest consumed by `zmbc-web-player/`
   - `Range` request support for streaming `.zmbc` files (S3 native)

3. **Farm integration**:
   - Farm writes completed encodes to a local output directory
   - A script scans the output directory and lists new `.zmbc` files
     available for upload; the operator uploads them via the studio
     portal

**Tech stack considerations:**
- Upload portal uses presigned POST to the S3 bucket
- The farm is local-only — it writes `.zmbc` + `.meta.json` + thumbnails to
  local disk. Uploading to S3 is handled by the web upload portal (operator
  picks files from the farm's output directory and uploads via the UI).

**Gating:** Requires §B.2 (S3 bucket setup) for the media store.
The upload portal can be designed/built independently with any S3-compatible
backend for local dev (e.g. RustFS, MinIO).

**Scope note:** ~20-30 person-hours for the web upload portal.

### SceneID authentication — pouët.net SSO for studio + upload

**Status:** [ ] open — Priority: Medium

Integrate [SceneID](https://id.scene.org/docs/) — the demoscene community's
central SSO (OAuth 2.0 Authorization Code flow) — into the web player.
Enables users to log in with their pouët.net credentials and perform
authorised actions (upload, edit metadata, comment).

**Two-phase plan:**

**Phase 0 — Mock JWT token (ship first, develop locally):**
Build the entire auth UI shell and auth-gate infrastructure using a mock
JWT before touching any SceneID OAuth endpoints. This lets us develop and
test all auth-dependent UI (login button, session UI, upload/studio gates)
without needing OAuth client registration or internet access.

- Add a lightweight JWT utility module (`frontend/zmbc-web-player/src/auth.ts`):
  - `generateMockToken(payload)` — creates a signed JWT using a local
    secret key (HMAC-SHA256, hardcoded dev key). Payload includes
    `sub`, `name`, `preferred_username`, `email`, `picture`, `iat`, `exp`
  - `verifyToken(token)` — validates the JWT signature and expiry,
    returns decoded payload or null
  - `getCurrentUser()` — reads token from sessionStorage, verifies,
    returns user object `{ id, name, username, email, avatar }`
  - `setSession(token)` / `clearSession()` — store/clear in sessionStorage
- Add a **mock login flow** that simulates the SceneID OAuth redirect:
  - "Sign in with SceneID (Mock)" button in the header
  - Clicking it opens a modal/overlay where the user can select a
    mock identity from a predefined list of test users (admin, editor,
    viewer) or enter custom display name / username
  - On confirm, `generateMockToken()` is called, the token is stored
    in sessionStorage, and the UI updates to show logged-in state
  - The mock login uses `window.location.hash` instead of a real
    redirect — no page reload, instant feedback
- Add **auth-gate wrappers** for routes that require login:
  - `upload.ts` — check `getCurrentUser()` before allowing upload;
    show "Sign in to upload" prompt if not authenticated
  - `studio.ts` — check `getCurrentUser()` before opening metadata
    editing; show "Sign in to edit metadata" prompt
  - Header — show user avatar + name dropdown when logged in, or
    "Sign in" button when logged out
- Add a **dev-only mock toggle** — gated on `window.location.hostname ===
  'localhost'` or a `VITE_MOCK_AUTH=true` env var, so the mock UI never
  appears in production
- **Tests** — unit tests for JWT utility (generate + verify round-trip,
  expiry rejection, tampered token rejection); integration tests for
  auth gate behavior (upload blocked without auth, allowed with auth)

**Phase 1 — Real SceneID OAuth (replace mock):**
Once the auth shell is tested with mock tokens, swap in the real SceneID
OAuth flow. The `auth.ts` module's interface stays the same — only the
`setSession`/`clearSession`/`getCurrentUser` internals change.

**Key endpoints** (standard OAuth 2.0):
- Authorize: `https://id.scene.org/oauth/authorize/`
- Token: `https://id.scene.org/oauth/token/`
- API: `https://id.scene.org/api/3.0/me/` (returns display name, user ID)

**Scope items (Phase 1):**
1. **OAuth client registration** — contact SceneID admins to register
   lowres.stream, obtain client ID + secret for the web player domain
2. **Login button** — swap mock modal for real OAuth redirect to
   `id.scene.org/oauth/authorize/`. Handles callback with auth code
   exchange (via a small backend proxy or PKCE flow)
3. **Session management** — store SceneID access token in sessionStorage;
   auto-refresh on page reload via SceneID's token lifecycle
4. **Scoped access** — `basic` scope (display name, user ID) for most
   actions; `user:email` scope for upload/studio where identity matters
5. **Authorized actions** — reuse auth-gate wrappers from Phase 0;
   same UX, real SceneID identity
6. **UI** — show logged-in user's display name + avatar from SceneID;
   logout button clears session
7. **Documentation** — add SceneID registration steps to CONTRIBUTING.md
   and deploy docs

**Why SceneID (not a general OAuth provider):** The site targets the
international demoscene community. SceneID is the de facto SSO for
pouët.net, demoparty websites, and demoscene tools. Using it means:
- Users already have accounts — no new registration friction
- Pouët metadata edits can be linked to the correct pouët.net user
- Upload attribution is backed by SceneID's established identity system

**Gating:** Phase 0 has no external dependencies — mock JWT works fully
locally with `up.sh`. Phase 1 gated on (upload portal) and SceneID
client registration.

**Scope note:** ~8-12 person-hours for Phase 0 (JWT module + auth UI +
gate wrappers + mock login flow + tests). ~16-24 person-hours for Phase 1
(real OAuth integration + login UI + session management); +8-12h for
gating upload/studio behind auth.

### Catalog update after upload — Cloudflare D1 write-through

**Status:** [ ] open — Priority: Medium

When a new `.zmbc` file is uploaded (via `#/upload`), it must appear in the
browse grid immediately, without a manual rebuild or a farm run. The data
layer for this — and for the social features in — is
**[Cloudflare D1](https://developers.cloudflare.com/d1/)**, serverless SQLite.

> **Supersedes the earlier Upstash Redis design (2026-07-31).** The catalog is
> relational data with a natural primary key (the object key), which is a
> better fit for SQL than for a key-value store, and D1 removes the separate
> catalog-regeneration job entirely. The trade-offs are recorded under
> "What D1 costs us" below.

**Why D1:**
- **Relational** — the catalog is a table. Filtering, sorting, pagination and
  the joins (greets per entry, watched state per user) are queries, not
  bespoke key-scan logic.
- **Co-located with the SPA and the media** — same platform as Pages
  and R2, so a Pages Function reaches it through a **binding**: no network
  credential, no per-query egress.
- **Free tier** — 5 GB storage, 5 M rows read/day, 100 K rows written/day.
  Orders of magnitude beyond this workload.
- **One store, not two** — catalog and social state share a database and can
  be updated in a single transaction.

**Access model — D1 is not reachable from a browser.** Unlike Upstash, D1 has
no browser-safe REST token. It is reachable only from the Cloudflare runtime
via a binding, or from the Cloudflare account REST API with a token that must
never ship to a client. The architecture therefore splits:

| Surface | Runtime | Responsibility |
|---|---|---|
| **API** | Cloudflare Worker (`workers-rs`), D1 + R2 bindings | Everything: catalog + social reads and writes, presign/upload auth, upload validation and per-GOP thumbnail sheets. |

> **Updated 2026-07-31 — this was a two-API split; it is now one.** The
> original plan kept Google Cloud Run for presign and the decode-heavy
> work, on the assumption that thumbnail generation could not fit
> a Worker. That assumption was benchmarked and disproved (see ):
> with WebP lossy q75 and a 64-GOP sheet shard, a sheet costs ~50-80 ms —
> an order of magnitude inside the default Worker limits, bounded
> regardless of input size.
>
> Collapsing to one runtime removes real complexity rather than moving
> it: the `/api/internal/catalog` endpoint and its service credential
> disappear, because the process that validates the upload is the same
> process that holds the D1 binding. R2 stops needing SigV4 signing and
> access keys — it is a binding too, with no cross-cloud hop and no
> egress. And since `zmbc-core` already builds to wasm32, the Worker
> runs the *same Rust* as `zmbc-inspect` instead of a second
> implementation.

The cost is that the Python relay (`backend/zmbc-s3-presign/`) is superseded in
production by Rust. It stays as the local-dev path.

**Write-through on upload — no pub/sub, no polling, no regeneration job.**

The catalog row is written *as part of* accepting the upload, so the catalog is
never stale and there is nothing to invalidate:

```
Browser → Worker  /api/presign-upload   
Browser → R2      presigned POST / direct
Browser → Worker  /api/upload-complete  
         Worker   validate → sheets → R2 (binding) → D1 (binding):
                    BEGIN;
                      INSERT INTO catalog (...) ON CONFLICT(object_key) DO UPDATE ...;
                      UPDATE catalog_meta SET version = version + 1;
                    COMMIT;
```

One runtime, so the transaction is local — there is no service-credentialed
hop between the process that decides an upload is valid and the process that
records it.

Properties this buys:
- **Never stale** — the row exists before the upload is reported as successful.
- **Idempotent** — keyed on `object_key` via `ON CONFLICT`, so a retried
  validation cannot duplicate an entry.
- **Validation-gated** — a file that fails the check is never inserted,
  so the catalog cannot advertise a broken capture.
- **No concurrent-rewrite race** — the failure mode of rewriting a whole
  `catalog.json` blob from several uploads at once simply does not arise.

**Scope items:**
1. **D1 database + schema** — create the database, apply the `catalog` and
   `catalog_meta` tables (schema in ), wire the binding. Migrations live
   in the repo as plain `.sql` files.
2. **Worker API** (`workers-rs`) — `GET /api/catalog` (paginated, filterable),
   `POST /api/presign-upload`, `POST /api/upload-complete`, and the social
   endpoints. D1 + R2 bindings; no S3 credentials anywhere.
3. **Write-through in the upload-complete handler** — validate, write
   the sheets to R2, insert the catalog row, all in one request. Retries are
   safe (idempotent on `object_key`).
4. **Frontend catalog source** — `manifest.ts` gains an optional API source
   alongside the existing static `manifest.json`, selected by a configured API
   base URL, mirroring how `ZMBC_MEDIA_BASE_URL` selects the media source
   (`src/media-base.ts`, ).
5. **Backfill** — one-off import of the existing farm-generated catalog into
   D1.

**Static `manifest.json` stays supported.** A fork that runs no Worker keeps
today's behaviour: the farm generates `manifest.json`, the SPA reads it from
the media base, and catalog updates require a farm run. D1 is an upgrade path,
not a new requirement — same principle as , where the proxy and
static-host topologies both remain first-class.

**What D1 costs us** (versus the Redis design it replaces):
- **No pub/sub** — resolved by write-through above; nothing needs notifying.
- **No native TTL** — ephemeral state (watcher counts, rate-limit windows)
  needs an explicit timestamp column and periodic cleanup. See .
- **No browser-direct reads** — every read goes through the Worker. This is
  also a security *improvement*: no database credential of any kind reaches a
  client. See item 5.
- **Write throughput** — D1 serialises writes per database. Fine at this scale
  (uploads are rare, greets are small), but a watchers-heartbeat design that
  wrote on every tick would not be; accounts for this.

**Gating:** (upload portal). The D1 database can be created independently
of §B.2, but write-through is a no-op until uploads land in R2. provides
the validation verdict that triggers the write.

**Scope note:** ~6-10 person-hours for the D1 schema + Worker data API +
write-through endpoint; +4-6h for the frontend catalog source and deployment
docs. Cheaper than the Redis design it replaces — the catalog worker, the
pub/sub channel and the browser TTL check all disappear.

### D1-powered social & analytics features

**Status:** [ ] open — Priority: Medium — Gated on (D1 database +
Worker data API).

Once D1 and the Worker data API are in place for the catalog, the same
database powers a set of lightweight social and analytics features that make
the site feel alive without standing up a separate backend.

**Every one of these goes through the Worker.** The browser holds no database
credential and issues no queries; it calls the Worker's HTTP API, and the
Worker owns the SQL. Reads that the SPA needs on every page (greet counts,
watched state) are served as one batched query per page, not one per card.

**Schema** — the whole data layer, including 's catalog:

```sql
-- catalog (source of truth; written through on upload)
CREATE TABLE catalog (
  object_key   TEXT PRIMARY KEY,        -- 'lowres-stream/andropolis.zmbc'
  title        TEXT NOT NULL,
  width        INTEGER, height INTEGER,
  frame_count  INTEGER, duration_ms INTEGER,
  thumbnail    TEXT,
  platform     TEXT, compo TEXT,        -- §C.4 key scheme
  pouet_id     INTEGER,
  moderated    INTEGER NOT NULL DEFAULT 0,   -- 
  created_at   INTEGER NOT NULL
);
CREATE TABLE catalog_meta (version INTEGER NOT NULL);

-- Greets. Composite PK gives dedup for free.
CREATE TABLE greets (
  object_key TEXT NOT NULL, user_id TEXT NOT NULL, created_at INTEGER NOT NULL,
  PRIMARY KEY (object_key, user_id)
);
CREATE INDEX greets_by_key ON greets(object_key);

-- Viewed state + progress. One row replaces Redis' Set + Hash.
CREATE TABLE viewed (
  user_id TEXT NOT NULL, object_key TEXT NOT NULL,
  pct INTEGER NOT NULL, updated_at INTEGER NOT NULL,
  PRIMARY KEY (user_id, object_key)
);

-- Ephemeral state. No TTL in D1 — expiry is a WHERE clause.
CREATE TABLE watching (
  object_key TEXT NOT NULL, session_id TEXT NOT NULL, expires_at INTEGER NOT NULL,
  PRIMARY KEY (object_key, session_id)
);
CREATE INDEX watching_expiry ON watching(expires_at);

CREATE TABLE rate_limits (
  user_id TEXT NOT NULL, action TEXT NOT NULL,
  window_start INTEGER NOT NULL, count INTEGER NOT NULL,
  PRIMARY KEY (user_id, action, window_start)
);
```

**Replacing Redis' TTL.** Redis expired `watching:` and `ratelimit:` keys for
free. D1 has no TTL, so both tables carry an explicit expiry column: reads
filter with `WHERE expires_at > ?`, and a Worker Cron Trigger deletes expired
rows periodically. Correctness comes from the `WHERE` clause — the cron is
only housekeeping, so a missed run degrades storage, never answers.

**Feature list:**

1. **Greets (like) button** — Demoscene terminology for "like." SceneID-
   authenticated users can "greet" a capture. The composite primary key
   `(object_key, user_id)` makes dedup a constraint rather than application
   logic. Displayed as a ❤️ / 👏 / 🖐️ button on the watch page.
   - Toggle on: `INSERT INTO greets VALUES (?, ?, ?) ON CONFLICT DO NOTHING`
   - Toggle off: `DELETE FROM greets WHERE object_key = ? AND user_id = ?`
   - Count + own state, one round trip:
     ```sql
     SELECT COUNT(*) AS n, MAX(user_id = ?) AS mine
     FROM greets WHERE object_key = ?;
     ```
   - Browse grid: one query for the whole page, not one per card —
     `SELECT object_key, COUNT(*) … WHERE object_key IN (…) GROUP BY 1`.
     This is the join that the Redis design had to emulate with a pipeline.
   - `POST /api/greet` on the Worker; JWT-gated and rate-limited

2. **Rate limits for upload** — Fixed-window limiter per SceneID user, enforced
   by the Worker before it issues a presigned URL.
   - `INSERT INTO rate_limits (…, count) VALUES (…, 1)
      ON CONFLICT(user_id, action, window_start) DO UPDATE SET count = count + 1
      RETURNING count` — atomic increment and read in one statement
   - Configurable, e.g. 10 uploads/hour, 50/day (two windows, two rows)
   - HTTP 429 when exceeded; remaining quota surfaced in the upload UI
     ("3 of 10 uploads remaining this hour")
   - Expired windows are filtered by `window_start`, swept by the cron

3. **Watchers now** — "N people watching this" on the watch page. A row per
   session with an expiry, rather than a counter that leaks when a tab dies:
   - Heartbeat every 30 s: `INSERT … ON CONFLICT(object_key, session_id)
     DO UPDATE SET expires_at = ?` (60 s ahead)
   - Read: `SELECT COUNT(*) FROM watching WHERE object_key = ?
     AND expires_at > ?`
   - No explicit DECR on unmount — a closed tab simply stops heartbeating and
     ages out. This is more robust than the Redis INCR/DECR pair, which
     drifted permanently whenever an unmount was missed.
   - **Write-volume caveat**: D1 serialises writes, and this is the only
     feature here that writes on a timer. Budget it — heartbeat interval ×
     concurrent viewers is the write rate. Ship it last, and raise the
     interval (or drop the feature) if the numbers do not work.

4. **Trending this week** — a query, not a maintained structure. The Redis
   design needed `ZINCRBY` on every event plus a weekly reset job; in SQL the
   score is derived from data already stored:
   ```sql
   SELECT c.object_key, COUNT(g.user_id) * 10 + COUNT(v.user_id) AS score
   FROM catalog c
   LEFT JOIN greets g ON g.object_key = c.object_key AND g.created_at > :week_ago
   LEFT JOIN viewed v ON v.object_key = c.object_key AND v.updated_at > :week_ago
   GROUP BY c.object_key ORDER BY score DESC LIMIT 20;
   ```
   - No reset job, no decay bookkeeping, and the window is a parameter — the
     same query answers "this week" and "this month"
   - Cache the result in the Worker (or a short `Cache-Control`) so the join
     runs on a timer, not per page load

5. **Save viewed state** — per-user watch history, powering a "watched" badge
   on browse cards and a "Continue watching" section. One row carries both
   membership and progress, which Redis needed a Set plus a Hash for.
   - `INSERT INTO viewed … ON CONFLICT(user_id, object_key)
      DO UPDATE SET pct = ?, updated_at = ?` at ≥50 % watched
   - Browse grid: one `WHERE user_id = ? AND object_key IN (…)` for the page
   - "Continue watching": `WHERE user_id = ? AND pct < 95 ORDER BY updated_at
     DESC LIMIT 12`

**UI considerations:**
- All Worker-backed features must degrade gracefully when the API is
  unreachable (show 0 counts, hide buttons, fall back to static state) — the
  site must stay usable as a pure static player.
- Batch per page, never per card: one greets query and one viewed query for
  the whole grid.
- Greets button uses optimistic UI (toggle instantly, roll back on error).
- Watchers uses a debounced heartbeat; see the write-volume caveat above.

**Gating:** (D1 database + Worker data API). Features can ship
incrementally — greets and viewed state share the simplest shape and can go
first; trending is then a pure read on top of them; watchers should go last
because it is the only write-on-a-timer feature.

**Scope note:** ~3-5 person-hours per feature = ~15-25h total, somewhat below
the Redis estimate: trending stops being a maintained sorted set and becomes a
query, and dedup/progress fall out of the schema instead of being coded.

### Upload security — presigned URL hardening + JWT gate

**Status:** [ ] open — Priority: High

Hardening the upload portal's S3 presigned URL flow against abuse. Three
layers of defence enforced at the backend that generates the presigned POST:

**1. Size constraints embedded in presigned policy**

When the backend generates the presigned POST URL, the policy document must
include `content-length-range` to reject oversized payloads before they
reach S3:
- `["content-length-range", 1, 536870912]` — minimum 1 byte, maximum
  **500 MB** (well above any reasonable `.zmbc` capture; demoscene/.zmbc
  are typically 1-50 MB)
- The 500 MB limit covers worst-case long-play captures with continuous
  FLAC audio. Reject anything larger at the S3 API layer — no backend
  processing needed.

**2. Strict MIME type restriction**

The presigned POST policy must include an exact-match condition on
`Content-Type`:
- `["eq", "$Content-Type", "application/octet-stream"]` for `.zmbc` files
- `["eq", "$Content-Type", "image/avif"]` for thumbnail uploads (future)
- `["eq", "$Content-Type", "application/json"]` for `.meta.json` sidecar
- The upload portal sends the matching `Content-Type` as a form field in
  the POST body; S3 enforces the match before accepting the upload
- This prevents attackers from uploading `.html` / `.js` / `.php` payloads
  with disguised extensions

**3. Short TTL — presigned URL expires in 5 minutes**

- The presigned POST URL is generated with an expiration of **300 seconds
  (5 minutes)** from issuance
- The upload portal must start the upload within this window or request a
  fresh URL
- If the user is still filling in metadata or picking a file, the portal
  shows a "URL expired — click to refresh" button rather than failing
  silently on submit
- 5 minutes is long enough for the file upload itself (even 500 MB over a
  decent connection) but short enough to prevent replay attacks from a
  leaked URL in browser devtools / HAR captures

**4. JWT-gated presigned URL issuance**

The **Worker API** handles all presigned URL generation. The frontend
never talks to R2/S3 directly for write operations:

```
User → Frontend (upload.ts) → Backend /api/presign-upload → S3 PUT (via presigned POST)
```

Flow:
1. User authenticates via SceneID — JWT stored in sessionStorage
2. User drags a file onto the upload portal
3. Frontend sends POST to `/api/presign-upload` with:
   - `Authorization: Bearer <SceneID JWT>`
   - `{ "fileName": "andropolis.zmbc", "contentType": "application/octet-stream", "fileSize": 12345678 }`
4. Backend verifies:
   - JWT signature is valid (using SceneID public key or shared secret)
   - JWT is not expired
   - User has permission to upload (SceneID scope check)
   - Rate limit not exceeded
5. Backend generates S3 presigned POST with:
   - Policy conditions: `content-length-range` (1-500 MB), `Content-Type` match
   - Expiration: 5 minutes from now
6. Backend returns `{ "uploadUrl": "...", "formFields": { ... }, "expiresIn": 300 }`
7. Frontend submits the presigned POST to S3 with the file

**Backend implementation options:**
- **Cloudflare Worker, `workers-rs`** (chosen — see ) — with an **R2
  binding** the presign step can often be skipped entirely: the Worker writes
  the object itself, no SigV4, no access keys. Presigned URLs remain available
  (via `aws4fetch`) for large direct-to-bucket uploads that should not stream
  through the Worker.
- **Cloud Run service** — small Rust or Node.js service using the S3 SDK.
  Stateless, scales to zero, cold-start ~1s. Superseded by the Worker, which
  removes the cross-cloud hop and the credential.
- **Farm endpoint** — add `/api/presign-upload` to the existing FastAPI farm.
  Simple since it's already Python with `boto3`-compatible S3 client
  (`aioboto3` or `s3fs`). Only works if the farm is publicly reachable.
- **Serverless function** — Vercel Edge Function or AWS Lambda for truly
  zero-infrastructure presigned URL generation

**Env vars for the backend:**

| Variable | Example | Purpose |
|---|---|---|
| `S3_REGION` | `us-east-1` | S3 region |
| `S3_ACCESS_KEY` | `AKIA...` | S3 access key (write-capable) |
| `S3_SECRET_KEY` | `...` | S3 secret key |
| `UPLOAD_BUCKET` | `upload.lowres.stream` | Bucket to receive uploads |
| `SCENEID_JWKS_URL` | `https://id.scene.org/.well-known/jwks.json` | SceneID public key for JWT verification |
| `MAX_UPLOAD_SIZE` | `536870912` | Maximum upload size (500 MB) |
| `PRESIGNED_URL_TTL` | `300` | Presigned URL lifetime in seconds |

**Gating:** (upload portal frontend) for the API endpoint that the
frontend calls. (SceneID auth) for the JWT verification and user
identity. §B.2 (S3 bucket) for the actual S3 endpoint. (upload
rate limits) is an optional dependency — rate limiting can ship in a
second iteration.

**5. No database credential in the browser**

> **Rewritten 2026-07-31.** This item used to specify a **read-only Upstash
> Redis REST token** embedded in the SPA build
> (`VITE_UPSTASH_REDIS_READ_TOKEN`), reasoning that a leaked read-only token
> can only read. With the move to Cloudflare D1 that design is not
> merely unnecessary — it is impossible, and the impossibility is an
> improvement. D1 exposes no browser-safe token, so **no database credential
> of any kind reaches a client.**

**Separation of concerns:**

| Surface | Reaches the database via | Trust |
|---|---|---|
| Static web player (browser) | Nothing. Calls the Worker's HTTP API. | Untrusted. Carries a SceneID JWT identifying the *user*, never a database credential. |
| Worker API | D1 + R2 **bindings** — platform capabilities, not secrets in a bundle | Trusted. The only D1 client; owns all SQL, validation and thumbnailing. |
| Farm / operator tooling | Direct S3 credentials for bulk media writes; no database access at all | Trusted, offline. Never a D1 client. |

The security property becomes structural rather than policy-based: a
compromised browser cannot issue *any* query, well-formed or not, because no
endpoint accepts one. Authorisation is per-operation in the Worker ("may this
JWT greet this key?") instead of per-command in a token scope.

**Scope items:**
1. **No secret in the bundle** — audit that the build injects no database
   credential. Only public configuration (media base URL, API base URL) is
   baked in; see `src/media-base.ts`.
2. **Worker owns all SQL** — no query text or schema knowledge in client-side
   code. The SPA calls named endpoints (`/api/greet`, `/api/catalog`), never a
   query interface.
3. **Per-operation authorisation** — every mutating Worker endpoint verifies
   the SceneID JWT, checks the user may perform *that* action on *that*
   object, then applies the rate limit.
4. **No internal service credential needed** — validation and the catalog
   write happen in the same Worker request, so there is no
   cross-service hop to authenticate and no internal endpoint to expose.
5. **Graceful degradation** — if the API is unreachable or unconfigured, all
   social features show zeroes or hide, and the site remains a working static
   player.

**Gating:** (D1 + Worker data API). (SceneID) for the JWT the
Worker verifies.

**Scope note:** ~2-4 person-hours — an audit plus the Worker's auth
middleware. The write-path API that used to be the expensive part of this item
is now simply where the data layer lives, not extra work created by
the security model.

**6. Rate-limited greets (likes) at the API level**

The backend API that handles greet toggles (`/api/greet`) must enforce
per-user rate limiting to prevent bot abuse and vote manipulation.
Unlike the upload rate limiter which has a high tolerance
(10 uploads/hour), the greets rate limiter must be much stricter since
liking is a low-cost, high-frequency action.

**Rate limit rules:**

| Rule | Limit | Rationale |
|---|---|---|
| Per-user, per-video | 1 greet toggle per 10 seconds | Prevents rapid toggle spam (un-greet/re-greet) |
| Per-user, global | 60 greet actions per hour | Prevents bulk scripted greeting of many videos |
| Per-video, global | 500 greets per hour | Prevents coordinated vote manipulation on a single capture |

**Implementation (D1, in the Worker data API):**

All three rules reuse the `rate_limits` table and fixed-window pattern from
— the same statement with a different `action` and window size, so
there is one limiter implementation rather than three:

```sql
-- action = 'greet:{user}:{key}'    window = 10 s   limit = 1
-- action = 'greet:user:{user}'     window = 1 h    limit = 60
-- action = 'greet:video:{key}'     window = 1 h    limit = 500
INSERT INTO rate_limits (user_id, action, window_start, count)
VALUES (?, ?, ?, 1)
ON CONFLICT(user_id, action, window_start)
  DO UPDATE SET count = count + 1
RETURNING count;          -- > limit  →  blocked
```

The three checks and the greet write happen in one Worker request, so a
blocked greet never reaches the `greets` table. Expired windows are swept by
the cron; correctness comes from `window_start`, not from the sweep.

**API response on rate limit:**

- HTTP 429 with JSON body:
  ```json
  {
    "error": "rate_limited",
    "retryAfter": 8,
    "rule": "per_user_per_video"
  }
  ```
- The frontend displays a brief non-blocking toast: "Slow down! Wait 8s
  before greeting again"
- The greet button optimistically toggles (as per design), but if
  the 429 comes back, it rolls back to the previous state

**Scope items:**
1. Add `POST /api/greet` to the **Worker** data API — it needs the D1
   binding, so it belongs there rather than on a separate service
2. Implement the three rate limit rules against the `rate_limits` table,
   reusing the limiter
3. Wire the frontend greet button to call `POST /api/greet` with the
   SceneID JWT (`Authorization: Bearer`). The browser has no database access
   at all, so this is the only path a greet can take
4. Implement rollback on 429: optimistic toggle → revert on rate limit
5. Add rate limit headers to the response (`X-RateLimit-Remaining`,
   `X-RateLimit-Reset`) for debugging and monitoring

**Gating:** (D1 + Worker data API) for the endpoint and the counters.
(SceneID) for authenticated user identity. provides the limiter
pattern (reduces implementation time).

**Scope note:** ~4-6 person-hours for the greet endpoint + rate limit rules +
frontend wiring. Reuses the limiter.

**7. Strict CORS policy — no wildcard on write endpoints**

All backend API endpoints (`/api/presign-upload`, `/api/greet`, etc.) and
S3 write endpoints must use an explicit origin allowlist, never
`Access-Control-Allow-Origin: *`.

- **Worker API:** set `Access-Control-Allow-Origin:
  https://lowres.stream` (plus `http://localhost:5173` for dev). Reject
  all other origins with a 403 or omit CORS headers so the browser blocks
  the cross-origin request.
- **OVH S3 / RustFS (upload bucket):** the CORS configuration on the
  `upload.lowres.stream` bucket must list the exact allowed origins, not `*`.
  Update the bucket CORS XML (already in deploy docs) from
  `<AllowedOrigin>*</AllowedOrigin>` to
  `<AllowedOrigin>https://lowres.stream</AllowedOrigin>`.
- **Preflight handling:** ensure `OPTIONS` requests return the restricted
  `Access-Control-Allow-Origin` header, not a dynamic echo of the
  `Origin` request header (which would allow any origin).
- **Read endpoints** (media bucket, CDN) can keep `*` since they serve
  public content and the browser's Same-Origin Policy isn't relevant for
  `<video>` / `<img>` tags. Write endpoints must be locked down.

**Scope items:**
1. Update the Worker's CORS middleware to check origin against
   allowlist, return 403 for disallowed origins
2. Update S3 bucket CORS XML (deploy docs + up.sh) to restrict
   `upload.lowres.stream` write operations to `https://lowres.stream`
3. Add `http://localhost:5173` to the allowlist for local dev
4. Document the CORS policy in deploy/README.md with a warning about
   the security implications of widening it

**Gating:** backend API must exist. §B.2 (S3 bucket) for the
bucket CORS config. Can be audited and locked down independently once
the S3 bucket exists.

**Scope note:** ~1-2 person-hours for CORS config changes across Cloud
Run + S3 + deploy docs. Quick win with high security impact.

**8. OAuth state parameter — prevent CSRF login hijacking**

When redirecting the user to SceneID for OAuth login, the
`state` parameter in the OAuth authorize request must be a cryptographically
random, single-use token. This prevents CSRF-based login hijacking where an
attacker initiates an OAuth flow and tricks the victim into completing it.

**Flow:**
1. Frontend generates a random 32-byte state value via
   `crypto.getRandomValues(new Uint8Array(32))`, hex-encodes it
2. State is stored in sessionStorage keyed as `oauth_state`
3. Frontend redirects to SceneID: `id.scene.org/oauth/authorize/?state=<state>&...`
4. SceneID redirects back to `lowres.stream/callback?state=<returned_state>&code=...`
5. Frontend compares `returned_state` against `sessionStorage.oauth_state`
6. If mismatch → abort login, show error, clear state from sessionStorage
7. If match → proceed with auth code exchange, clear state from sessionStorage

**Additional hardening:**
- State token expires after 10 minutes (set a timeout on the sessionStorage
  item). If the user takes longer than 10 minutes to complete the OAuth
  flow, they need to restart.
- The state token is single-use: cleared from sessionStorage immediately
  after verification, so it cannot be replayed.
- The state token is not derived from user input or any predictable value
  (timestamp, user ID, etc.) — it's pure cryptographic randomness.

**Scope items:**
1. Add `generateOAuthState()` to `auth.ts` — uses `crypto.getRandomValues`
2. Store state in sessionStorage before SceneID redirect
3. Add state verification in the OAuth callback handler
4. Add 10-minute expiry with a `setTimeout` cleanup
5. Unit test: state generates correctly, state verification rejects mismatch

**Gating:** Phase 1 (real SceneID OAuth). The state parameter is a
standard OAuth 2.0 requirement — it should be implemented as part of the
Phase 1 OAuth integration, not as a separate item. Listed here for
visibility.

**Scope note:** ~1-2 person-hours for the state generation + verification
logic. Essential for OAuth security; skipping it is a high-severity
vulnerability.

**9. Token storage — sessionStorage or HttpOnly cookie**

The SceneID JWT must be stored in a way that prevents XSS-based token
theft. Two options, listed in order of preference:

**Option A (recommended): HttpOnly, Secure, SameSite=Strict cookie**
- After the OAuth callback, the Worker sets the JWT in an
  HttpOnly cookie (`Set-Cookie: session=<jwt>; HttpOnly; Secure;
  SameSite=Strict; Path=/; Max-Age=86400`)
- The frontend never touches the JWT directly — it's automatically sent
  with same-origin requests via the `Cookie` header
- Pros: invisible to XSS, automatically scoped to `lowres.stream`, no
  JavaScript access needed
- Cons: requires the backend to set the cookie (adds complexity to the
  OAuth callback handler), doesn't work across subdomains without
  additional config

**Option B (fallback): sessionStorage**
- After the OAuth callback, the frontend stores the JWT in sessionStorage
  (not localStorage!)
- sessionStorage is cleared when the tab or window is closed — automatic
  logout on tab close
- Pros: simple, works entirely client-side, no backend changes needed
- Cons: vulnerable to XSS (any injected script can read sessionStorage),
  persists only per-tab (user must re-auth if they open a new tab)

**What to avoid:**
- **localStorage** — persists until explicitly cleared, survives tab
  close. A single XSS vulnerability leaks the token permanently until
  the user clears their browser data.
- **URL fragments / query parameters** — leaked via Referer header,
  browser history, server logs
- **IndexedDB** — same XSS exposure as sessionStorage, with more complex
  API and no automatic cleanup on tab close

**Scope items:**
1. Decide on storage strategy (recommended: Option A with Option B as
   fallback for the mock JWT Phase 0)
2. For Phase 0 (mock JWT): store in sessionStorage (simple, aligns with
   the client-side mock auth design)
3. For Phase 1 (real SceneID): use HttpOnly cookie set by the backend
   OAuth callback handler
4. Add a `clearSession()` helper that works for both strategies (clears
   cookie by setting `Max-Age=0`, or removes sessionStorage key)
5. Document the storage strategy and its security properties in
   deploy/README.md and CONTRIBUTING.md

**Gating:** (SceneID auth) — Phase 0 uses sessionStorage (included
in the existing scope), Phase 1 requires the backend OAuth handler.

**Scope note:** Included in the existing Phase 1 estimate (the OAuth
callback handler must store the token somehow). The cookie approach adds
~2-3h to the Phase 1 backend work.

**10. S3 Lifecycle rules — auto-abort incomplete multipart uploads**

When a client starts a presigned POST multipart upload but never completes
it (browser crash, tab closed mid-upload, network interruption), the
partial upload parts remain in the S3 bucket indefinitely, consuming
storage and leaving dangling state. S3 Lifecycle Rules configured on the
`upload.lowres.stream` bucket automatically detect and abort such orphans.

**Configuration:**

```xml
<LifecycleConfiguration>
  <Rule>
    <ID>Abort incomplete multipart uploads after 1 day</ID>
    <Filter><Prefix></Prefix></Filter>
    <Status>Enabled</Status>
    <AbortIncompleteMultipartUpload>
      <DaysAfterInitiation>1</DaysAfterInitiation>
    </AbortIncompleteMultipartUpload>
  </Rule>
</LifecycleConfiguration>
```

- 1-day expiry is generous enough that a legitimate upload that stalls
  can be retried within the same day, but aggressive enough that orphans
  don't linger for weeks.
- The lifecycle rule applies to the entire bucket (empty `<Prefix>`).
  All incomplete uploads are eligible, regardless of object key.
- No cleanup script or manual intervention needed — S3 runs the rule
  once per day.

**Apply via curl:**

```bash
curl -X PUT \
  --aws-sigv4 "aws:amz:${S3_REGION:-us-east-1}:s3" \
  --user "${S3_ACCESS_KEY}:${S3_SECRET_KEY}" \
  -H "Content-Type: application/xml" \
  -d '... lifecycle XML ...' \
  "https://s3.REGION.example.com/${UPLOAD_BUCKET:-upload.lowres.stream}?lifecycle"
```

**Deploy docs update:** Add the lifecycle rule setup step to the S3
configuration section in `deploy/README.md` and `scripts/local/up.sh`.

**Scope items:**
1. Add lifecycle rule XML to the S3 configuration section in
   `deploy/README.md`
2. Optionally wire the lifecycle rule into `scripts/local/up.sh` for
   RustFS local dev (if RustFS supports `?lifecycle` — check docs)
3. Document in CONTRIBUTING.md that this is an S3-native feature and
   downstream operators should configure it on their own buckets

**Gating:** §B.2 (S3 bucket) for the production `upload.lowres.stream`
bucket. For local dev with RustFS, lifecycle rules may not be supported
— document as a best-effort config.

**Scope note:** ~1 hour for the lifecycle XML + deploy docs + up.sh
update. Simple config change, no code.

### Per-GOP pixel format — auto-detect PAL8 when colors ≤ 256, or encode & pick smaller

**Status:** [x] closed — Priority: Medium — Format changes + encoder auto-detection shipped 2026-07-31 (commit `9405f10`). See Recently Landed.

When encoding a GOP, automatically choose the optimal pixel format per GOP
based on color complexity. Two approaches, implementable independently:

**Format change (done):** `FLAG_PER_GOP_PIXEL_FORMAT` (bit 5, 0x20) added
with `HeaderFlags::has_per_gop_pixel_format()` / `with_per_gop_pixel_format()`.
GOP lead-in carries optional 1-byte `gop_pixel_format` after `gop_par` gated
by the flag. `GopBlock::gop_pixel_format: Option<u8>`. `read_gop_block` /
`read_container_block` threaded with `expect_per_gop_pixel_format`. All
callers updated. `gop_stats()` handles the byte correctly.

**Approach A — threshold-based (simpler, not yet implemented):**
Count unique colors in each GOP's frame data. If ≤ 256, encode the GOP as
PAL8 (8-bit paletted, 1 Bpp + 768-byte palette). Otherwise use the original
RGB format (RGB555/RGB565/RGB888/XRGB8888).

**Approach B — encode-and-compare (more thorough):**
Encode the GOP in both the original pixel format AND PAL8, then pick
whichever produces a smaller compressed payload.

**Implementation sketch:**

1. **Format:** add `gop_pixel_format` byte (gated by `HeaderFlags` bit 5)
   to the GOP lead-in, after `gop_par` at offset `0x1C`. New lead-in size:
   28 bytes without, 29 bytes with.
2. **Encoder (`streaming.rs`):**
   - After assembling a GOP's decoded frames in RGBA, count unique colors
     via a `FxHashSet<u32>` or similar.
   - If ≤ 256: quantize to PAL8 (`quantize_rgba_to_pal8`), sort palette
     by luma, encode keyframe + deltas in PAL8 via `ZmbzEncoder`.
   - If > 256: encode in the original pixel format as today.
   - (Approach B) Try both, compare compressed sizes, pick winner.
3. **Decoder (`decode.rs` / `gop_block.rs`):**
   - Read `gop_pixel_format` from lead-in when HeaderFlags bit 5 is set.
   - Size the decoder and palette (if PAL8) per GOP's format.
4. **Header factory:** ensure header `pixel_format` is set to the greedy
   maximum (e.g., if any GOP uses XRGB8888, header says XRGB8888) or to
   a sentinel that means "per-GOP format is in effect."

**Caveats:**
- PAL8 quantization is lossy for sources with > 256 colors (must never be
  used for those). Approach A is safe (threshold gate). Approach B is also
  safe (compares, won't pick PAL8 if quantized output is garbage).
- Color counting at 60 fps is CPU work. For Approach A, short-circuit:
  count until we exceed 256 and bail out early.
- The ffmpeg `palettegen`/`paletteuse` pipeline is currently used for
  PAL8 source files. This feature would need to invoke it for RGB sources
  too — or use an in-process quantizer to avoid the ffmpeg round-trip.

**Related prior art:**
- §6.34: Per-GOP dimensions (`gop_width`/`gop_height`/`gop_par`) —
  precedent for per-GOP metadata in the lead-in.
- §6.35: Per-GOP framerate/audio — precedent for optional lead-in blocks
  gated by `HeaderFlags` bits.
- PAL8 palette luma-sort (already in `zmbc-core/src/encode.rs`).

**Gating:** None — purely in-repo encoder work.

**Scope note:** ~8-12 person-hours for Approach A (threshold), +4-8h for
Approach B (encode-and-compare). Plus format spec update, tests, and
documentation.

### Generic platform audit — decouple repo from lowres.stream

**Status:** [x] closed — Priority: Medium — Items 1-4 ✅, Item 5 ✅. Completed 2026-07-31.

This repo should be a **generic ZMBC video platform** — a reusable toolkit
that any project can fork or vendor to build their own `.zmbc` streaming
site. `lowres.stream` is one downstream deployment, not the identity of the
repo.

**Progress:**

1. **Doc audit — remove `lowres.stream`-specific framing from platform docs.** ✅ **Done**

   1a. Root `README.md` — rewritten as generic platform intro (`b298e7e`).
   1b. `docs/ARCHITECTURE.md` — ecosystem diagram reframed as example (`9c72c02`).
   1c. `docs/ROADMAP.md` — title changed to "Roadmap — ZMBC Video Platform" (`f11e77e`).
   1d. `docs/KANBAN.md` — same title treatment (`acb3c28`).
   1e. `knowledge.md` — intro rewritten as generic platform (`b298e7e`).

2. **Configurability audit — identify hardcoded `lowres.stream` references
   in source code.** ✅ **Done.**
   - Searched all `.ts`, `.rs`, `.py`, `.sh`, `.html`, `.yaml` files for
     hardcoded `lowres.stream` strings.
   - Cleaned up hardcoded source references.

3. **Env-var reference doc.** ✅ **Done (`docs/DOWNSTREAM.md` §2).**

4. **Downstream onboarding guide.** ✅ **Done (`docs/DOWNSTREAM.md`).**

5. **Code structure audit — isolate deployment-specific code.** ✅ **Done.**
   - Repo reorg committed.
   - `OBJECT_KEY_PREFIX` env var now gates the S3 key prefix in nginx
     (prod + staging), Vite dev proxy, and compose files — fully
     configurable per deployment with `lowres-stream/` as the default.

**Non-goals (what this item is NOT):**

- This is NOT a refactor of the Rust codec or container format — those
  are already generic.
- This is NOT about removing `lowres.stream` references entirely — the
  example deployment docs for `lowres.stream` should remain, but clearly
  labeled as an example.
- This is NOT about building a plugin system or package registry — just
  documentation and configuration hygiene.

**Gating:** None — fully in-repo work.

**Scope note:** ~12-16 person-hours total.

### Multi-AVI drop in upload portal — encode multiple .avi files into one .zmbc

**Status:** [ ] open — Priority: Medium

The upload portal (`#/upload`) currently accepts only a single AVI file at a
time. Dropping multiple `.avi` files should be allowed, and they should be
concatenated into a single `.zmbc` output (one file per dropped AVI → one
multi-GOP `.zmbc`).

**Motivation:** Demoscene captures often span multiple AVI files (e.g.,
separate captures for each part of a demo competition entry at a party). The
user should be able to drop them all at once, transcode them as a group, and
get one `.zmbc` file back.

**Design:**

1. **Drop zone — accept multiple files:**
   - `handleFile()` currently takes `files?.[0]` — change to iterate over
     all dropped files
   - Filter to only `.avi` (ZMBV) files; show a warning if any non-AVI files
     are in the batch
   - Display a file list widget showing each file's name, size, and probe
     summary (resolution, frame count, duration)
   - Allow reordering the file list (drag-to-reorder within the list widget)
     so the user controls the concat order

2. **Multi-AVI transcode flow:**
   - The encode worker (`encode-worker.ts`) currently accepts a single
     `aviBytes` — it needs a new code path for multi-AVI input
   - Option A (simpler): Transcode each AVI independently in sequence,
     concatenating the resulting `.zmbc` byte streams on the JS side.
     The WASM encoder's `encode_avi()` is called N times; the JS side
     concatenates the GOP blocks and rebuilds the header/ZIDX footer.
   - Option B (cleaner): Add a new WASM encoder entry point
     `encode_avis(aviBytesArray, ...)` that handles multi-input internally.
     Shares the same streaming GOP pipeline, flushing a GOP at each input
     boundary. Produces a properly-constructed single `.zmbc` output.
   - Option A is simpler to implement but fragile (header rebuild on JS
     side). Option B is more robust and mirrors how the CLI encoder's
     `pack --from-video a b …` already works.

3. **Progress tracking:**
   - Show per-file progress ("Transcoding file 2/4…") plus overall progress
   - Each file's GOPs contribute proportionally to the overall progress bar
   - Display aggregate stats (total frames, total duration, combined size)

4. **UI:**
   - Drop zone text updated: "Drop .zmbc or .avi files here" (plural)
   - Multi-file list widget below the drop zone, shown when >1 AVI is
     dropped
   - Per-file remove button (×) to exclude individual files from the batch
   - "Transcode all" button replaces the single-file "Transcode" button
   - Settings (compression mode, zstd level, GOP size) apply to all files

5. **Edge cases:**
   - Mixed resolutions: use the CLI encoder's `--loose-concat` logic —
     coerce all inputs to the first file's resolution via nearest-neighbour
     scaling. Or use `--multi-res` per-GOP dimensions if the user wants to
     preserve native resolutions.
   - Mixed framerates: coerce to the first file's framerate (like the CLI
     encoder's per-input `-r num/den` coercion).
   - Mixed audio: resample to the first file's sample rate. Files without
     audio get silent PCM padding for their frame slots.
   - Large batches: the WASM encoder's streaming pipeline already
     handles memory well (one GOP at a time). Multi-file does not increase
     peak memory — each file is decoded+encoded sequentially.

**Related prior art:**
- CLI encoder multi-input concat: `pack --from-video a b …` + `--loose-concat`
  / `--multi-res` (§6.32, commit `4134ed2`)
- WASM encoder streaming GOP pipeline — the per-GOP memory model
  naturally supports multi-input
- `zmbc-concat.sh` script — CLI-side multi-file concat helper

**Gating:** None — purely frontend + WASM encoder work. The CLI concat
infrastructure is already shipped.

**Scope note:** ~8-12 person-hours for Option A (JS-side concat), ~16-24h
for Option B (new WASM multi-input API). Plus UI work for the file list
widget (~4-6h) and tests (~4-6h).

### Write metadata into the .zmbc META chunk — file-level traceability, read-on-upload

**Status:** [x] closed — Priority: Medium — Shipped 2026-07-31 (commit `9405f10`). See Recently Landed.

Write constant (immutable) metadata into the `.zmbc` file's own `"META"`
chunk at transcode/import time so each video file carries its provenance
with it — and, on upload, read that metadata back out of the file first to
prefill the portal/studio forms.

**Motivation:** Today the `.meta.json` sidecar is the only home for
descriptive metadata (title, group, platform, release info, …). The
sidecar can be lost, renamed, or divorced from the file it describes, and
a `.zmbc` file shared directly (downloaded, emailed, re-hosted) carries no
traceability. The container already has a `"META"` fourcc chunk
(, null-separated `name=value` pairs, updateable without
invalidating payload CRCs) and a CLI `tags set` subcommand — but neither
the WASM encoder nor the web upload flow writes or reads it.

**Design:**

1. **Write META chunk at transcode/import time (all three paths):**
   - **CLI encoder (`pack`):** accept `--meta key=value` flags (repeatable)
     or a `--meta-json file.json`; emit the `"META"` chunk after the
     `ZMBC` header chunk, before the first `GOP\0` chunk (same position the
     `tags set` subcommand already uses).
   - **WASM encoder (`encode_avi` / `encode_avis`):** add an optional
     `metadata` argument to the JS API; when present, `encoder.rs` embeds
     the META chunk in the output buffer (mirror the CLI's
     `write_metadata` + `write_chunk` flow).
   - **Farm pipeline:** after Pouët metadata is confirmed (META-1 worker),
     stamp the produced `.zmbc` with the confirmed const fields before
     writing to the output directory — reuse the `tags set` code path.

2. **Const fields only** — embed exactly the immutable provenance fields
   the user has identified, nothing volatile:
   - `title`, `author` / `group`, `category`/`type`, `platform`,
     `release_date`, `release_party`, `compo`, `rank`/`popularity`,
     `pouet_id`, `tags`, `capture_date`
   - `rank`/`popularity` are **quasi-const**: immutable by hand, but
     refreshed on a slow scheduled cadence by the monthly job —
     the META chunk is re-writable without invalidating payload CRCs,
     so a monthly in-place update is safe and doesn't violate the
     const-fields rule.
   - Add new well-known `TAG_*` constants for these keys in
     `zmbc-core/src/metadata.rs` (currently only `title`, `author`,
     `capture_date`, `description`, `tags`, `thumbnail_frame` exist) so
     the CLI `tags` subcommand and the web forms share one vocabulary
     instead of ad-hoc strings.
   - **Never** embed runtime state: view counts, greets, watchers,
     progress, upload timestamps, storage keys. Those stay in the D1
     data layer or the manifest catalog, where they belong.

3. **Read on upload — metadata first:**
   - `upload.ts`: when a `.zmbc` file is dropped, parse its `"META"` chunk
     first (the WASM decoder already has `parse_metadata_json()` in
     `zmbc-decoder-wasm/src/decoder.rs` — expose it via the JS surface)
     and prefill the portal metadata form from the file's own tags before
     falling back to the filename-derived title (`prefillMetaTitle`).
   - After AVI→ZMBC transcode in the browser, write the (const) fields the
     user has already filled in the portal into the produced file's META
     chunk, so the downloaded result is self-describing.

4. **Studio / player display (optional follow-on):**
   - `studio.ts` could read the META chunk as a fallback source when no
     `.meta.json` sidecar exists.
   - `simple-player` / watch page could show the file's own title/group in
     the info overlay.

**Related prior art:**
- `"META"` chunk format: `docs/FORMAT.md` (fourcc-chunked
  container), `crates/zmbc-core/src/metadata.rs` (`Metadata`,
  `write_metadata`/`read_metadata`, well-known `TAG_*` constants)
- CLI `tags show` / `tags set` subcommand: `crates/zmbc-encoder/src/tags.rs`,
  `docs/CLI.md`
- WASM decoder metadata read: `parse_metadata_json()` in
  `zmbc-decoder-wasm/src/decoder.rs` (currently `pub(crate)`, needs JS
  export)
- Upload portal metadata editing + `.meta.json` sidecar: , 
- §C.2 (Metadata UX tags) also touches title/author/capture-date tag
  handling — extends that vocabulary into the file's META chunk

**Gating:** None — purely in-repo encoder + frontend work. The container
format, CLI tooling, and WASM decoder read path already exist.

**Scope note:** ~6-10 person-hours for encoder-side META write (CLI +
WASM), ~4-6h for farm stamping, ~4-6h for upload read-prefill + tests.

### Scheduled Pouët popularity refresh — monthly job to update stored ratings

**Status:** [ ] open — Priority: Medium

Add a scheduled job (monthly) that refreshes **popularity / vote-avg
ratings from the Pouët API** for every video in the catalog, keeping the
stored metadata (catalog entries, `.meta.json` sidecars, and — once 
lands — the file's META chunk) in sync with pouët.net as production
ratings drift over time.

**Motivation:** Pouët popularity is not static — a production's vote
average and vote count change as new users rate it. The platform stores
`popularity` in the farm's catalog entries (used to mark featured
productions, e.g. `popularity >= 0.8` at `app.py:2353`) and in the
studio/upload metadata forms. If nothing ever refreshes it, the stored
rating grows stale and "featured"/sort-by-popularity decisions drift
from reality. Pouët itself is the canonical source — a monthly pull is
cheap (one `GET /v1/prod/{id}` per production) and keeps the platform
self-healing without manual re-edits.

This job reconciles 's const-fields rule: `rank`/`popularity` are
**quasi-const** — immutable by hand, but refreshed on this slow,
scheduled monthly cadence. The META chunk is re-writable in place
without invalidating payload CRCs, so the monthly update is safe.

**Design:**

1. **Job scheduler:**
   - A monthly cron-like job (systemd timer / APScheduler inside the
     farm / GitHub Actions scheduled workflow) that iterates the
     catalog's productions that have a `pouet_id`.
   - Configurable interval (default: 1st of month, 02:00) + a manual
     trigger endpoint (`POST /api/pouet/refresh`) for on-demand runs.

2. **Refresh path (reuse existing farm API code):**
   - For each catalog entry with `pouet_id`, call the same
     `_fetch_pouet_by_id()` helper the farm already uses
     (`backend/zmbc-encode-farm/app.py:1391`) — no new HTTP plumbing.
   - Update `popularity` (+ optionally `rank`/`ranked`, vote count if
     the API exposes it) in:
     - the catalog entry dict (`_write_catalog_json`),
     - the video's `.meta.json` sidecar, and
     - the `.zmbc` META chunk via the `tags set` path ('s write
       machinery) — the META chunk is re-writable without invalidating
       payload CRCs, so this is safe.
   - Skip entries without `pouet_id` (can't refresh what isn't linked).

3. **Rate limiting / API etiquette:**
   - Insert the farm's existing 100 ms inter-request delay between
     fetches (already used by `_search_pouet_api`) and cap concurrent
     requests — a full catalog pull should stay a gentle trickle, not a
     burst.
   - Log a per-run summary (N refreshed, M skipped, E errors) and only
     rewrite files whose popularity actually changed (avoid churning
     git-tracked/uploaded artifacts for zero-diff runs).

4. **Failure handling:**
   - Errors are non-fatal: a production whose fetch fails keeps its
     previous stored popularity and is reported in the run summary.
   - Optional alerting (log line / exit code for CI) if the error rate
     exceeds a threshold.

**Related prior art:**
- Farm Pouët API integration: `_fetch_pouet_by_id` (`app.py:1391`),
  `_fetch_pouet_candidates` (`app.py:1356`), `_search_pouet_api`
  (`app.py:1220`), Pouët metadata worker (`META-1`), catalog
  `popularity` field + featured threshold (`app.py:2353`)
- (META chunk write machinery) — this job is the natural
  consumer/refresher of the `rank`/`popularity`/`pouet_id` fields 
  embeds
- (catalog update after upload) — a sibling catalog-refresh path

**Gating:** None for the farm-side refresh (Pouët API is already in use).
The META-chunk write portion is gated on 's write machinery; the
catalog/sidecar refresh can ship independently.

**Scope note:** ~4-6 person-hours for the scheduled job + refresh loop,
~2-3h for the manual trigger endpoint + tests, ~1h for deployment docs
(timer/service setup).

### GOP slider thumbnails — one AVIF grid per file for easy thumbnail picking

**Status:** [ ] open — Priority: Medium

After import/transcoding, generate **one slider thumbnail per GOP** and
compose them into a **single AVIF grid image** (contact sheet / sprite
sheet) stored alongside the `.zmbc`. The studio's thumbnail picker and
the watch page then slide over the grid instantly instead of decoding
frames on demand, making "pick the main thumbnail" fast and visual.

**Motivation:** The studio thumbnail selector (`studio.ts`) currently
shows a single live preview driven by a frame scrubber + `decodeFrameAt`
— every scrub position decodes a full frame in WASM. For a 3,800-frame
capture (e.g. `stuff-concat-opus160.zmbc`) that's slow and jumpy, and
nothing visual tells the user what each GOP region contains. A pre-
generated grid of GOP thumbnails gives a filmstrip overview — one cell
per GOP, i.e. one cell per fixed-size time slice (default 256 frames,
gop_size configurable), not per detected scene — that slides smoothly.

**Design:**

1. **Per-GOP thumbnail extraction:**
   - After transcode, grab one representative frame per GOP — the GOP's
     first frame / keyframe (cheap: the ZIDX per-GOP seek index
     gives exact GOP boundaries, so each thumbnail is one seek + one
     decode instead of a full scan).
   - Downscale to a small uniform cell size (e.g. 160×120 or 16:10
     variant matching the source PAR).

2. **AVIF grid composition:**
   - Compose all GOP thumbnails into a single AVIF **grid image**
     (fixed column count, e.g. 8 or 10 cols, rows filled in order;
     store the exact layout so the slider can map grid cells → GOP
     indices).
   - **CLI / farm:** reuse the existing AVIF encoder in
     `crates/zmbc-inspect/src/render.rs` (`render_snapshot_avif`,
     `encode_avif_base64` via `ravif`) — add a grid variant that returns
     one AVIF instead of base64.
   - **WASM / browser:** use `canvas.toBlob("image/avif")` with a PNG
     fallback (same pattern §C.3 already established) after the browser
     transcode completes.
   - Grid file name convention (e.g. `{name}-gopgrid.avif`) and layout
     descriptor (`{cols, rows, cellW, cellH, count}`) stored either as a
     small JSON sidecar or as META-chunk entries / `thumbnail_*
     ` metadata.

3. **Slider integration:**
   - `studio.ts`: replace the scrubber-only flow with a **grid slider**
     showing the AVIF grid scaled to a filmstrip; sliding maps position
     → cell → GOP index → live preview via the existing
     `showPreviewFrame()`/`decodeFrameAt()` path for the selected frame.
   - The existing `thumbnail_keyframe` / `selectedThumbnailFrame`
     metadata contract stays unchanged — the grid just makes the picking
     UX instant.
   - `watch.ts` / browse cards can reuse the same grid for hover filmstrip
     previews (the §C.3 browse-card hover already does a small cycling
     animation — a grid enables a smoother per-GOP strip).

4. **Generation points (mirror 's three write paths):**
   - CLI encoder `pack` post-step / `zmbc-inspect` snapshot command
   - Farm pipeline (already has `_find_thumbnail` / `extract_thumbnails`
     wiring — extend it to also emit the GOP grid)
   - Browser transcode (WASM encoder + canvas AVIF)

**Related prior art:**
- AVIF pipeline already shipped (§C.3): browser `toBlob("image/avif")`,
  desktop player, Rust reports, farm thumbnails; `ravif`-based
  `render_snapshot_avif` in `crates/zmbc-inspect/src/render.rs`
- Studio thumbnail selector + `thumbnail_keyframe`: `studio.ts`
  (`showPreviewFrame`, `setupLivePreview`, `updateSelectedThumbnailDisplay`)
- ZIDX per-GOP seek index — enables cheap one-seek-per-GOP
  extraction
- META chunk — a natural home for the grid layout descriptor
- Farm `_find_thumbnail` / `extract_thumbnails` config
  (`backend/zmbc-encode-farm/app.py:514`)

**Gating:** None — AVIF machinery and the per-GOP seek index already
ship. The WASM-side grid generation depends on browser AVIF support
(fallback PNG acceptable).

**Scope note:** ~8-12 person-hours for CLI/farm grid generation (extract +
compose + layout descriptor), ~6-10h for the WASM/browser generation
path, ~6-8h for the studio grid slider UX, ~4-6h for tests.

### Server-side thumbnail generation + fast .zmbc validation (upload moderation)

**Status:** [x] partially closed (2026-07-31) — validation endpoint +
keyframe-early-stop CLI shipped; server-side thumbgrid-at-upload shipped
in the presign relay; the Worker path (2b) remains open as the
production superseder — Priority: High

Generate **one thumbnail per GOP on the server** at upload time — not in
the browser — so uploaded content is verified and moderated server-side,
and reject malformed/malicious `.zmbc` files before they are served.

**Motivation (security remediation):** Thumbnails generated client-side
(the browser path, the studio picker) are not trustworthy for
moderation: an attacker's browser can claim anything. To remediate
against illegal/malicious uploads, the server must independently look
at the actual decoded video content and decide. Two concrete needs:
1. **Fast valid-`.zmbc` detection** — accept/reject an upload in
   milliseconds without decoding everything.
2. **Server-side per-GOP thumbnails** — one thumbnail per GOP, rendered
   from the real content, so a human (or automated classifier) can
   verify what was uploaded and pick the main thumbnail from real
   frames.

**Feasibility analysis (keyframe early-stop):**

- **Every GOP opens with a keyframe.** The GOP lead-in's `flags` byte
  has bit 0 = keyframe, set on **every** GOPBlock; the first frame of a
  GOP is always a keyframe (`docs/FORMAT.md` §3.3).
- **The keyframe is the PREFIX of one compressed stream.** The
  `gop_video_payload` is a single zlib/zstd stream over
  `keyframe ++ delta_1 ++ … ++ delta_{frame_count-1}`. The lead-in's
  `keyframe_decompressed` field gives the byte boundary: bytes
  `[0..keyframe_decompressed]` of the decompressed stream are the
  keyframe body (flags byte, optional pal8 palette, then compressed
  keyframe data).
- **So: yes — read the beginning of the GOP's video payload, decompress
  only up to `keyframe_decompressed`, and stop.** No delta decoding, no
  full-GOP decompression. zstd supports frame-level streaming; zlib
  inflate can stop early. Bounded work per GOP ≈ one keyframe's worth
  of decompression + the inner-ZMBV keyframe decode + downscale.
- **Where the compressed stream starts:** the video payload begins
  after the 28-byte lead-in **plus** the optional 15-byte §6.35
  `GopTimeAudio` block (gated by `HeaderFlags` bits 3/4,
  `has_per_gop_time_audio_block`) — read the header flags first, then
  skip lead-in + time-audio to land on `gop_video_payload`.
- **GOP boundaries come free from the ZIDX seek index**: each
  ZIDX entry is the GOP block size (4 bytes), so the validator can
  seek straight to each GOP's chunk start without scanning frames.
  Note the ZIDX sits at EOF and `gop_count` is not derivable from the
  header (gop_size isn't stored) — reuse `ZmbcIndex::parse_from_end`
  (already used by the decoder-wasm): seek to EOF, read the trailing
  `"ZMBC"` sentinel, and walk the index entries backward to the chunk
  header.

**Design:**

1. **Fast validation endpoint** (in the presign/upload backend or a
   lightweight validator service — `backend/zmbc-s3-presign` currently
   has zero validation): **[x] SHIPPED 2026-07-31** — the relay now
   shells out to `zmbc-inspect validate` (temp file + subprocess) before
   `put_object`, rejecting `.zmbc` uploads with 422 on the first failed
   check and 503 (fail-closed) when the validator binary is
   unavailable. Env: `ZMBC_INSPECT_BIN`, `VALIDATE_UPLOADS=0` disables,
   `VALIDATE_TIMEOUT_S`. Wired into `up.sh start_presign` (auto-builds
   via `cargo build -p zmbc-inspect` + `cargo metadata` target-dir
   resolution). E2E: valid 31 MB fixture → 200 + object present,
   corrupted GOP payload → 422 + absent (404). Non-`.zmbc` sidecars
   (.meta.json, thumbnails) bypass validation.
   - Read the `"ZMBC"` header chunk: magic, version, dimensions,
     pixel format / compression / audio enums (reject unknown enum
     bytes — `ZmbcHeader::read` already hard-rejects them), sane
     `frame_count` bound.
   - Walk the ZIDX chunk at EOF: entry count vs `frame_count`
     consistency, sentinel presence. A missing footer index is itself a
     reject case (`SeekableZmbcReader::index()` returns `None` for
     malformed/incomplete uploads).
   - Spot-check the first GOP chunk envelope + CRC-32C. Note the CRC is
     over the GOP's full content, so verifying it costs one full GOP
     read (usually ≈ one keyframe — small); if a strict sub-second
     reject path is required, either accept that single bounded read or
     state that the fast path skips CRC verification (header+ZIDX only)
     and defers CRC to a background full scan. Reject files that fail
     any check with a clear reason (reusable by a `zmbc-inspect
     validate` subcommand).
   - Target: accept/reject in well under a second even for large files
     (no full decode on the reject path).

2. **Server-side per-GOP thumbnail extraction** (one per GOP):
   - For each GOP, use the keyframe early-stop above; decode just the
     keyframe and downscale. Cells are composed into a sheet and encoded
     once per sheet — WebP lossy q75 (or PNG8 when smaller) on the Worker
     path (2b), `ravif` AVIF on the CLI/farm path where wall-clock is free
     (`crates/zmbc-inspect/src/render.rs`).
   - Compose the GOP thumbnails into the AVIF grid (same layout
     descriptor) so the studio slider and moderation UI share one
     artifact.
   - Run at upload: the grid is generated server-side and stored
     alongside the object (`{name}-thumbgrid.avif` + layout descriptor),
     keeping the client/browser out of the trust path entirely.
   - **[x] SHIPPED 2026-07-31** — `zmbc-inspect thumbgrid`
     (keyframe-only decode via `decompress_prefix` early-stop + AVIF
     contact sheet + `layout.json` with per-cell `gop_index`/`col`/`row`
     + `total_gops` + `source_width`/`source_height`/`aspect_ratio` +
     per-cell `gop_width`/`gop_height` for multi-res files), plus the
     presign-relay wiring: after `validate`
     passes, `backend/zmbc-s3-presign/app.py` runs `thumbgrid` on the
     same temp file and stores `<stem>-thumbgrid.avif` +
     `<stem>-thumbgrid.avif.layout.json` (image/avif + application/json,
     immutable cache) in the same bucket, best-effort/non-fatal.
     Grid-scale concern addressed with `--max-gops` (default 96 ≈ 12
     rows @ 8 cols; 0 = all) — the break happens BEFORE keyframe
     extraction so capped runs do no wasted decompress work; `total_gops`
     in layout.json lets consumers distinguish a capped preview from the
     full set. Env: `GENERATE_THUMBGRID`, `THUMBGRID_MAX_GOPS`,
     `THUMBGRID_COLS`, `THUMBGRID_CELL_W/H`, `THUMBGRID_TIMEOUT_S`
     (all exported by `up.sh start_presign`). The upload body is
     written to ONE temp `.zmbc` reused by validation AND thumbgrid
     (no double disk write); all S3 puts run via `asyncio.to_thread`.
     E2E on live RustFS: andropolis-m1.zmbc (76 GOPs) → validated →
     "thumbgrid rendered: 76 GOPs → 280816-byte AVIF + 7230-byte
     layout" → stored → 200 OK, all three objects verified present via
     authenticated HEAD. Note: the grid here is ONE capped sheet per
     file; the Worker path (2b) still supersedes this with
     fixed-64-cell sheet sharding + WebP q75 / PNG8 for production.

2b. **Runtime: a Rust Cloudflare Worker (`workers-rs`), encoding WebP** —
   decided 2026-07-31, measured across the local corpus, not assumed.

   `zmbc-core` already builds to wasm32, so a `workers-rs` Worker runs the
   same `decompress_prefix` keyframe early-stop as the CLI — one
   implementation, native and edge.

   **Codec: WebP lossy q75, falling back to PNG8 when it is smaller.**

   Per sheet, encode **WebP lossy q75** (`gamut-webp`, pure-Rust VP8 intra) and
   — only when the composed sheet has ≤256 distinct colours — also **indexed
   PNG8**, then keep whichever is smaller. Record the chosen format in the
   layout descriptor. PNG8 is not an edge case: it wins **7/13** sheets in
   corpus A and **46/70** in corpus B, because palettised captures compose
   sheets that fit a palette.

   Corpus: 17 `.zmbc` files, keyframes via the early-stop, downscaled
   nearest-neighbour to 160×120, composed into 8-col sheets of ≤64 cells. Two
   samplings — **A** one cell per GOP keyframe (production-shaped; 13 sheets /
   468 cells) and **B** 8 frames per GOP (70 sheets / 3,968 cells; larger but
   biased toward lossless, since near-duplicate cells reward long-range
   matching). Native release, rust 1.97.0.

   | strategy | A size | B size | ms/sheet |
   |---|---|---|---|
   | AVIF q85 speed 10 everywhere | 2.80 MB | 22.72 MB | 456–601 |
   | WebP lossless everywhere | 2.79 MB | 23.33 MB | 2.5–3.8 |
   | WebP lossy q75 everywhere | 1.61 MB (0.58×) | 13.12 MB (0.56×) | 43–67 |
   | **min(q75, PNG8) — chosen** | **1.16 MB (0.42×)** | **9.16 MB (0.39×)** | **53–81** |

   **Quality was checked by eye, not inferred from bytes.** Sample sheets were
   rendered for 7 captures across all three pixel formats at q50/q60/q75/q90
   plus lossless, PNG8 and AVIF, with 4× nearest-neighbour crops of the
   busiest cell in each sheet. Verdict: **no visible difference between q75
   and q90, at half the bytes** — so q75 is the operating point. Regenerate
   the samples with the `thumbdump` harness if the corpus changes.

   **Why not AVIF.** It compresses truecolour better per unit content
   (Xrgb8888 0.45×, Rgb565 0.31× vs lossless WebP) but costs ~1 s/sheet
   against WebP's tens of milliseconds, and lossy WebP q75 beats it outright
   on both axes — 0.58× the size at ~10× the speed. AVIF quality is also
   *free of charge on speed*: q40 and q85 both take ~0.97 s, so lowering
   quality does not buy time. AVIF remains the right choice for the CLI and
   farm, where wall-clock is free; `crates/zmbc-inspect/src/render.rs` is
   unchanged.

   **Why not lossy on palettised content.** VP8 lossy is YUV420, and chroma
   subsampling puts a floor under the error on flat palette art that quality
   cannot lift — on `1337-m1` the mean delta only moves from 5.66 at q50 to
   4.14 at q90. It is also *bigger* there than lossless (204 KB vs 177 KB).
   The PNG8 branch covers this in practice, since palettised sheets fit a
   palette; no Pal8 sheet in either corpus exceeded 256 colours.

   **Optional refinement:** adding WebP lossless as a third candidate
   (`min(q75, PNG8, lossless)`) gains a further ~3% on corpus B — it wins
   14/70 sheets — for +3.8 ms. It also removes the one uncovered case: a Pal8
   sheet that *does* exceed 256 colours would otherwise fall back to q75,
   which is worse than lossless for that content.

   **Codec dependency:** `gamut-webp` provides both lossy and lossless in one
   pure-Rust crate that builds for `wasm32-unknown-unknown`, at **0.04 MB
   gzip** — barely more than lossless-only `image-webp` (0.02 MB) and 6.5×
   smaller than `ravif` (0.26 MB).

   > **Pre-ship gate — `gamut-webp` is v0.3.0.** A young pure-Rust codec on
   > the upload path means a bug is a corrupt thumbnail or a Worker panic.
   > Every sample produced above was decoded independently under libwebp
   > (via PIL) at correct dimensions, and the PNG8 path verified bit-exact,
   > so the output is interoperable. That is not a substitute for a
   > conformance run across the full corpus plus a browser-decode check
   > before this ships.

   **Sheet sharding stays at 64 cells — but for the grid buffer, not the
   encoder.** The original justification was fitting rav1e inside 30 s
   CPU, which WebP makes moot. It survives because caps uploads at
   500 MB ≈ 3,200 GOPs: a single 1280×48,000 RGBA grid buffer is ~245 MB
   and alone exceeds the Worker's 128 MB limit. A 64-cell shard is O(1)
   per invocation regardless of input length, and shards are independent
   so long files fan out. The layout descriptor grows a `sheet_index`
   field.

   **WASM binary budget** (opt-level="z", LTO, panic=abort, strip;
   Cloudflare's limit is 3 MiB gzip on Free, 10 MiB on Paid):

   | payload | raw | gzip |
   |---|---|---|
   | `image-webp` alone | 0.04 MB | 0.02 MB |
   | `png` alone | 0.09 MB | 0.05 MB |
   | `ravif`/rav1e alone | 0.73 MB | 0.26 MB |
   | `zmbc-core` + png | 0.28 MB | 0.10 MB |
   | full Worker: `workers-rs` + R2 binding + core + png + ravif | 1.90 MB | 0.62 MB |

   Dropping ravif removes the largest codec dependency: the Worker lands
   near **0.36 MB gzip**, ~12% of the Free-tier budget. `wasm-opt` was not
   run, so these are upper bounds.

   **Unmeasured:** module instantiation cost for a ~1 MB Worker. Cloudflare
   caches compiled modules across invocations so it should be a one-time
   cost, but it needs a cold-start check on real infrastructure.

3. **Where it plugs in:**
   - **Worker** (`workers-rs`) — the upload-complete path validates and
     generates the sheets, writing them to R2 and the catalog row to D1
     through bindings. Same Rust code as the CLI.
   - CLI: `zmbc-inspect validate` + `zmbc-inspect thumbgrid` (shipped
     2026-07-31) so the same logic is testable locally and reusable by
     the farm.
   - `backend/zmbc-s3-presign/app.py` — the Python relay keeps the dev
     path working; the Worker supersedes it in production.
   - The farm already has `_find_thumbnail` / `extract_thumbnails`
     wiring — reuse its output conventions.

4. **Relation to ** generates the grid on the client/CLI for
   UX; generates the same artifact **server-side for trust**. The
   server grid can replace the client one for moderation, or both
   can coexist (server = canonical, client = instant preview). Prefer
   the server grid as the canonical artifact.

**Related prior art:**
- Format: `keyframe_decompressed` lead-in field + every-GOP-opens-with-
  keyframe (`docs/FORMAT.md` §3.3), ZIDX per-GOP seek index
- AVIF: `render_snapshot_avif` / `encode_avif_base64` (`ravif`) in
  `crates/zmbc-inspect/src/render.rs`; §C.3 AVIF shipped
- Seek: `SeekableZmbcReader::new()` parses the ZIDX internally and
  exposes `index()` / `seek_to_frame` (`zmbc-core/src/seekable.rs`) —
  a validator can reuse this higher-level wrapper instead of calling
  `parse_from_end` directly
- Header validation: `ZmbcHeader::read` hard-rejects unknown enums and
  reserved flag bits (`zmbc-core/src/header.rs`)
- (client/CLI AVIF grid), (upload security: MIME/size/ttl),
  (upload portal)

**Gating:** None for the CLI/validator pieces (pure in-repo, shipped).
The Worker path needs (D1 + the Worker itself) for the catalog
write-through, and an R2 binding for the sheet writes.

**Scope note:** ~4-6 person-hours for fast validation (header + ZIDX +
first-GOP CRC, `zmbc-inspect validate`) — **shipped 2026-07-31**;
~6-10h for the keyframe early-stop extractor + per-GOP AVIF thumbnails
+ grid — **shipped 2026-07-31** (`zmbc-inspect thumbgrid`); ~6-10h for
the `workers-rs` Worker (crate scaffold, R2 + D1 bindings, sheet
sharding, speed parameter on `encode_avif`) + tests; ~2h for deployment
docs. The Worker reuses the CLI's logic rather than reimplementing it,
so the incremental cost is the harness, not the algorithm.

---

### Moderation email notifications — notify moderators on every upload

**Status:** [ ] open — Priority: High

For security, every uploaded video must be brought to a human moderator's
attention: send an **email to the moderation queue** containing the video
info, the thumbnails, and a link to the video. The upload stays
invisible to the public browse grid until a moderator approves it.

**Trigger points:**
- **Web uploads:** after the presign backend's `/upload` relay completes
  `put_object` (`backend/zmbc-s3-presign/app.py`, ) — the natural
  post-upload hook, already validated by 
- **Farm encodes:** after transcode output is written (`_write_catalog_json`
  / `_write_video_metadata`) for the batch pipeline — same email, same
  queue

**Email content:**
- **Video info**: name, uploader, size, dimensions, frame count, duration,
  pixel format, compression, audio codec — sourced from the header already
  parsed by the browser's WASM header probe on upload (the portal submits
  it as form fields alongside the file at `/upload`; the Python backend
  must not call Rust `ZmbcHeader::read` directly — reuse the client-sent
  fields or a small Rust helper/wasm wrapper), plus the META-chunk
  const fields (title/group/platform/release) when present
- **Thumbnails**: the server-side per-GOP AVIF grid (or the
  keyframe-first still) embedded inline — **PNG fallback** for email
  clients with spotty AVIF support (the §C.3 canvas `toBlob` pattern
  already covers this); the stored grid stays AVIF
- **Link to the video**: the watch URL (`#/watch?url=...`) so the moderator
  can preview before approving

**Delivery (provider):** no email infra exists in the repo today. Use
**Resend** (transactional email API — generous free tier, simple REST/SDK,
HTML + inline images) or plain **SMTP** via env vars. ~<100 emails/month
at current volume — the free tier comfortably covers it. Config via env:
`MODERATION_EMAIL_TO`, `RESEND_API_KEY` (or `SMTP_HOST`/`SMTP_USER`/
`SMTP_PASS`).

**Design:**
- Non-blocking send — the upload response must not wait on the email
  (fire-and-forget with a small retry queue, e.g. 3 attempts)
- HTML email with the AVIF grid embedded as an `image/*` part (or linked
  from the media CDN) + a moderation action link (approve/reject stub;
  full approve/reject UI is out of scope here — see note)
- No hard dependency: if no email provider is configured, log the
  notification payload to the server log (dev mode) instead of failing
- A `MODERATION_EMAIL_TO` unset state = moderation disabled (current
  behavior) — the process becomes effective when the env is set

**Moderation state (minimal):**
- Upload lands at a **pending** object key prefix (e.g.
  `pending/{name}.zmbc` — reconcile with the §C.4
  `{platform}/{compo}/{name}` scheme, e.g. `pending/{platform}/{compo}/`)
  or a `moderated: false` flag in the manifest entry; the email carries
  the review link
- Approve → move/link into the public catalog (`lowres-stream/`); reject →
  delete or quarantine. A tiny `/api/moderate` endpoint (approve/reject)
  in the presign backend is the minimum; a dashboard is future work

**Related prior art:**
- (server-side validation + thumbnails — the email's assets), 
  (upload portal + relay), (upload security gates), (META
  chunk const fields for video info), (AVIF grid layout)

**Gating:** (thumbnails for the email) + relay (already
shipped for dev). Email provider only needed for prod — dev falls back to
log payload. No hard blockers.

**Scope note:** ~4-6 person-hours for the email sender module (Resend or
SMTP, HTML template, retry queue) + ~2-4h for the upload/farm hooks + ~2-3h
for the pending/moderation state + `/api/moderate` stub + ~1-2h for tests
and deploy docs.

---

### Server-side upload check also updates the catalog

**Status:** [ ] open — Priority: Medium

The server-side upload check from (fast validation of the uploaded
`.zmbc` before `put_object`) must also **update the catalog** so a newly
uploaded video appears in the browse grid without a manual rebuild.

**Problem this closes:** today the catalog (`manifest.json` /
`catalog.json`) is only generated by the farm (`_write_catalog_json`,
`/manifest.json` endpoint). Web-uploaded files go straight to S3 via the
presign relay but never reach the catalog — so the browse page can't see
them until a farm run or a manual rebuild. This item makes the **server-side
check the authority** that decides whether and when an upload enters the
catalog.

**Design:**
- The validation endpoint returns a verdict (valid / invalid); on
  **valid + (if moderation is enabled) approved**, the same request path
  writes the catalog row.
- **Mechanism — write-through into D1**. The Worker validates the
  upload and, on a valid verdict, inserts the row and bumps the catalog
  version in the same request:

  ```sql
  INSERT INTO catalog (object_key, title, …) VALUES (…)
    ON CONFLICT(object_key) DO UPDATE SET …;
  UPDATE catalog_meta SET version = version + 1;
  ```

  There is no notification step and no regeneration job: the catalog *is* the
  table, so the entry exists the moment the upload is accepted.

  > **Supersedes the earlier A/B choice (2026-07-31).** This item previously
  > offered *A. direct rewrite of `catalog.json` in S3* (last-writer-wins under
  > concurrent uploads) or *B. publish to Upstash and let a worker regenerate*.
  > With D1 both disappear — a row insert has neither the rewrite race of A nor
  > the extra moving parts of B. It also settles scope item 2: the
  > server-side check is the only writer, so a client can never publish a
  > catalog event.

- **Entry fields**: the `catalog` table columns — object key,
  title, dims, frame count, duration, thumbnail ref (the AVIF grid),
  `platform`/`compo` from the §C.4 key scheme, and `moderated`.
- **Idempotency**: `ON CONFLICT(object_key)` makes a retried validation a
  no-op update rather than a duplicate entry — important because the upload
  handler must be safely retryable.
- **Validation-before-catalog**: never insert a file that failed the 
  check; the verdict gates the write.
- **Static-manifest deployments**: a fork running no Worker keeps the farm's
  `manifest.json` flow — this item then applies only to the D1 path.

**Related prior art:**
- (server-side check — this item extends its verdict into catalog
  writes), (D1 data layer + write-through contract), 
  (moderation state — `moderated` column), (upload portal), farm
  `_write_catalog_json` (entry shape reference)

**Gating:** (the check itself) and (the D1 catalog table and the
Worker's internal write endpoint).

**Scope note:** ~2-4 person-hours — the verdict hook, the internal
call to the Worker, and the idempotent upsert — plus ~1-2h for tests. Less
than the mechanisms it replaces: there is no manifest rewrite to make
concurrency-safe and no notification channel to operate.

---

### CSAM screening via perceptual hashing (PDQ) + duplicate-upload detection

**Status:** [ ] open — Priority: High — **address next after **

The server generates thumbnails. This item adds **content
screening against known-child-safety-material hash databases** (CSAM /
CSEC) on those thumbnails, and reuses the same perceptual-hash machinery
to **detect duplicate uploads**.

**Why PDQ (not PhotoDNA):**
- **PDQ** (Perceptual DCT Quality, open-sourced by Meta/Facebook 2019) is a
  **256-bit** perceptual image hash — robust to re-encoding, resizing,
  compression, colour shifts. Open license: self-hostable, auditable, no
  vendor agreement needed. Python bindings exist (`pdqhash-python`) and a
  Rust port (`h3-pdq` / `darwinium-com/pdqhash`) fits the repo's Rust
  toolchain
- **PhotoDNA** (Microsoft) is the industry-standard CSAM-hash database,
  but it is **proprietary** — requires a licensing agreement + vetting and
  cannot be self-hosted. PDQ is the open-source path we can build on
  today; PhotoDNA can be layered in later behind the same abstraction if
  the platform qualifies
- **Matching semantics**: PDQ hashes match via **Hamming distance** —
  distance 0 = identical; a distance ≤ 30 is Meta's recommended
  perceptual-match threshold. This is the same property that makes PDQ
  ideal for near-duplicate upload detection

**CSAM screening design:**
1. **Hash a normalized keyframe decode, not the tiny grid cell** — PDQ
   match reliability drops sharply on very small inputs, and the 
   AVIF grid cells are small contact-sheet thumbnails. Hash a normalized
   (~256×256) downscale of each **decoded keyframe frame** instead (the
   keyframe early-stop already decodes it server-side); the grid cell is
   for display only. This directly protects the screen from
   false negatives (the core requirement)
2. **Check against a known-hash database** — compare against a vetted
   hash list (NCMEC CyberTipline reporting for US providers per
   18 U.S.C. §2258A; industry feeds via Thorn / Tech Coalition for
   eligible platforms; or an internally curated blocklist for
   self-hosting). PhotoDNA can be the backing DB where licensed;
   otherwise a self-hosted PDQ threshold-match store
3. **On match** — hard-reject: do not store the file, do not catalog it
  , and trigger the reporting path per jurisdiction (US: NCMEC
   CyberTipline; EU: reporting obligations under the ePrivacy derogation
   / future CSAR — legal review required at implementation time)
4. **Bias/privacy notes** — perceptual hashing is one-way (cannot
   reconstruct content), operates server-side on metadata only, and never
   stores raw frames; document retention + deletion of thumbnails

**Duplicate-upload detection (the same PDQ hash):**
- The same per-GOP keyframe PDQ hashes are stored alongside the 
  grid (or in the catalog entry)
- On upload, compare new hashes against the existing catalog: near-dupes
  (Hamming ≤ threshold) are flagged to the moderator as
  "already uploaded" — dedupe or soft-merge instead of a fresh public
  entry
- **Distinct from idempotency**: handles the same object key
  re-uploaded (exact-key dedupe); handles **different uploads of
  the same capture** (near-duplicate content, Hamming ≤ threshold) —
  both are needed and are separate mechanisms
- This also catches **re-uploads of the same capture** at different
  encodings (the common demoscene case: same demo captured twice with
  slightly different settings) — the moderator can link them rather than
  duplicate them
- Video-level: PDQ frame hashes per GOP can be compared as a sequence
  (TMK-style temporal matching) for clip-level dedupe — stretch goal

**Ordering note:** this item sits **immediately after ** in priority
— the thumbnails are the input, and the screening gate should exist
before uploads become public (/already assume a screening
verdict).

**Related prior art:**
- (server-side per-GOP thumbnails — the hash input), 
  (moderation emails — screening verdict feeds the approve/reject
  state), (catalog gating — screening is part of the check
  verdict), §C.3/(AVIF thumbnails)

**Gating:** (thumbnails must exist). No external vendor required
for the PDQ core (open source); NCMEC/Thorn reporting integration is
jurisdiction/eligibility-gated and can be added behind an interface.

**Scope note:** ~8-12 person-hours for the PDQ hash module (Rust or
Python binding, per-thumbnail hashing in the pass) + ~6-10h for
threshold-match store + screening integration into the upload verdict +
~6-8h for duplicate-upload detection UI/flow + ~4-6h for legal/
reporting integration notes + tests. **Total: ~24-36h.**

### Static-host deployment — configurable media base URL

**Status:** [x] shipped (frontend + CI + docs) — Priority: Medium — remaining
work is operator-side (§B.2)

The SPA used to reach media only through same-origin paths
(`/manifest.json`, `/lowres-stream/*`), which resolve solely because nginx
`proxy_pass`es them. That hard-wired a reverse proxy into every deployment and
ruled out static hosts. Media can now be addressed against a configurable
absolute base URL instead, so the same bundle runs behind a proxy *or* on a
static host reading straight from the object store.

**Shipped:**
1. `frontend/zmbc-web-player/src/media-base.ts` — single accessor for the four
   deployment globals. Runtime `window.ZMBC_*` wins; the build-time env var
   baked in by Vite's `define` is the fallback. Empty media base = same-origin,
   so the proxy topology is unchanged.
2. `loadManifest()` resolves its default URL against the media base; the upload
   portal and studio build links through the same helper.
3. `.github/workflows/deploy-web-player.yml` — opt-in static-host deploy
   (skipped unless the repo sets `PAGES_PROJECT`), fails the build when
   `ZMBC_MEDIA_BASE_URL` is empty.
4. `frontend/zmbc-web-player/public/_headers` — security headers for hosts that
   read that file, mirroring `backend/deploy/prod/nginx.conf`.
5. Docs: `DOWNSTREAM.md` §2.2, §4.2, §4.5, §5.3; `ARCHITECTURE.md` §4.

**Two bugs found and fixed on the way:**
- Vite's `define` was configured on `window.ZMBC_*` expressions. Because
  `define` is a text substitution, every read was folded to the build-time
  literal, so the runtime `<script>`-injection path documented in
  `DOWNSTREAM.md` §2.2 silently did nothing (and the studio E2E's
  `window.ZMBC_S3_UPLOAD_URL` stub was inert). Now defined as
  `__ZMBC_*__` and read through the accessors.
- The documented CORS `ExposeHeaders` list had only `Content-Range`.
  Cross-origin Range playback also needs `Content-Length` and `Accept-Ranges`,
  or seeking fails with no console error.

**Still operator-side:** bucket creation, CORS, public custom domain, and the
static-host project itself — all of §B.2.

**Cross-references:** §B.2 (media bucket), (upload portal), 
(presign backend — unchanged by this item).

---

### Streaming playback holds two whole GOPs of RGBA — undoes at the WASM→JS boundary

**Status:** [ ] open — Priority: Medium — deferred from the 2026-07-31
streaming/cache audit (see `Recently Landed`)

introduced `GopStreamDecoder` specifically to stop buffering a whole GOP
of decoded frames, dropping peak decode memory from `K × framebuffer`
(quoted there as `256 × ~1 MB = ~256 MB at 640×480`) to a small per-call
peak. On the **streaming web-player path that win is given straight back** —
not in the decoder's working set, but in the output buffer.

**Where it goes wrong:**
1. `crates/zmbc-decoder-wasm/src/decoder.rs::decode_frame_block` drives
   `GopStreamDecoder` correctly, then accumulates every frame into a single
   `pixels: Vec<u8>` and returns the whole GOP to JS. Output is always RGBA
   (4 B/px) regardless of source pixel format.
2. `zmbc-web-player-shared/src/decoder.ts::pushBlockFrames` copies that into
   per-frame `Uint8Array`s, and the player holds **two** such queues at once
   — `_frameQueue` plus the decode-ahead `_nextQueue`.

So the resident cost is `2 × GOP × width × height × 4`. At the default
500-frame GOP (`scripts/zmbc-encode.sh`): ~128 MB/queue at 320×200,
~614 MB/queue at 640×480. The second figure is not survivable in a browser
tab; the first is heavy for what it buys.

**Shape of the fix:**
- Deliver frames out of `decode_frame_block` incrementally instead of as one
  whole-GOP buffer, and hold a bounded frame *window* rather than a full GOP
  in `_frameQueue` / `_nextQueue`.
- This is a real API change across `decoder.rs`, `decoder.ts` and
  `zmbc-web-player/src/decode-worker.ts` (the worker transfers the pixel
  buffer across the postMessage boundary), so it wants its own design pass
  rather than an incremental patch — hence deferred rather than folded into
  the audit fixes.
- **Size the work against real content first.** The impact is ~5× smaller at
  320×200 than at 640×480, and lowres.stream content skews small; if nothing
  in the catalog approaches 640×480 this is a tuning exercise, not an
  architecture change.

**Note:** the raw-byte cache (`_gopBuffer`) is a separate, already-bounded
budget (24 MB of *compressed* bytes) and is not the concern here.

**Cross-references:** (`GopStreamDecoder`, the invariant this breaks),
(the analogous encoder-side streaming fix), §6.31
(`estimate_peak_memory()` — the accounting this should feed into).

---

### Prod deploy defaults `OBJECT_KEY_PREFIX` to empty, colliding with the SPA location

**Status:** [ ] open — Priority: Medium — small, but breaks `nginx -t` on a
default prod bring-up

`backend/deploy/prod/compose.yaml` defaults `OBJECT_KEY_PREFIX` to `""`,
while `backend/deploy/prod/nginx.conf` uses it as
`location /${OBJECT_KEY_PREFIX}`. With an empty prefix that renders as
`location /`, which duplicates the SPA catch-all in the same server block —
nginx refuses to start on a duplicate location. Staging is unaffected: it
defaults the prefix to `lowres-stream/`.

**Decide, then fix accordingly** — this is a deployment-topology question,
not just a typo:
- If prod is *meant* to serve media prefix-less from the bucket root, the
  nginx template needs restructuring so the media proxy and the SPA
  catch-all cannot collide (e.g. an exact-match or regex location for media
  file extensions).
- If prod is meant to carry a prefix like staging, the compose default is
  simply wrong and should match.

**Cross-references:** (generic-platform audit, which introduced the
configurable prefix), (static-host deployment).

---

### Strip redundant Ogg/Opus headers per GOP — reduce per-GOP audio overhead

**Status:** [ ] open — Priority: Medium

The Opus encoding path (`ffmpeg.rs:encode_pcm_to_opus()`) shells out to
`ffmpeg -c:a libopus -f ogg`, which wraps each GOP's audio in an Ogg
container. Every GOP gets a duplicate OpusHead (identification header,
~19 bytes), OpusTags (vendor/comment string, ~50–200 bytes), and Ogg
page framing overhead. For a 16-GOP file that's 16× the waste — the
OpusHead and OpusTags are identical across all GOPs because the codec
config (sample rate, channels, bitrate) is constant per encode.

Current Opus decode path (player + WASM) handles Ogg-wrapped Opus via
`audiopus_sys` / browser `AudioDecoder` which parse Ogg pages natively.
If we strip the headers, the decode path must also be updated to handle
raw Opus packets or to inject the headers once at decode time.

**Approach (preferred): strip Ogg headers, keep Opus packets**
- After ffmpeg produces the Ogg stream, parse and strip the OpusHead
  and OpusTags pages (first 2–3 Ogg pages), writing only the raw Opus
  packet pages. These still have Ogg page framing (packet boundaries)
  but without the redundant headers.
- At decode time, prepend a cached OpusHead + OpusTags once before the
  stream of packets.
- Net saving: ~80–250 bytes per GOP, i.e. ~1–4 KB on a 16-GOP file.
  Modest in absolute terms but the per-GOP duplication is unnecessary
  and the headers are metadata, not audio.

**Alternative: raw Opus packets (no Ogg at all)**
- Use `-f opus` instead of `-f ogg` in the ffmpeg invocation. This
  produces a raw Opus byte stream without Ogg framing.
- Decode requires the `opus` crate's `packet::decode()` which needs
  explicit packet boundaries. Without Ogg pages, the decoder must
  either know the frame size ahead of time (depends on sample rate
  and frame duration) or scan for sync codes.
- The prior attempt at this was discarded (see comment in `ffmpeg.rs`
  line 598–601) because Ogg framing provides unambiguous packet
  boundaries. Raw Opus would need a side channel for frame sizes or
  a TOC-parsing approach.

**Scope:** ~8–16h. Gated on nothing — pure encoder/decoder work. The
Ogg-header-strip approach (preferred) preserves the existing Ogg page
framing that the decoder relies on while removing only the redundant
identification metadata.

**Cross-references:** §3.3 (per-GOP audio), `ffmpeg.rs:encode_pcm_to_opus()`,
`audio.rs:GopAudioStream`.

---

##    §C — Cosmetic / nice-to-have

**Status:** 4 open (§C.2, §C.4, §C.6, §C.7). §C.5 shipped. Last-priority parking lot. Pick up when there's time;
safe to scope down or drop if too-low-value.

### §C.6 Settings popup — unify colour picker + theme toggle behind a gear icon

**Status:** [ ] open — Priority: Low

Replace the two always-visible fixed-position UI elements (theme toggle and
colour swatch picker) with a single **gear icon** button (⚙) that opens a
compact popup overlay containing both controls. The popup features a clean
card-style layout with labelled sections and a close button. Clicking outside
the popup or pressing Escape dismisses it. Reduces visual clutter in the
page header and establishes a pattern for future app-wide settings (e.g.
auth account info, playback prefs).

**Design:**
- **Gear button** — fixed top-right (same position as current theme toggle),
  subtle monochrome icon, transitions to accent colour on hover
- **Popup panel** — pinned below the gear button (top-right of viewport),
  ~260px wide card with elevated background, border, shadow. Split into
  two labelled sections:
  1. **Theme** — single row with icon + "Light" / "Dark" toggle buttons
  2. **Accent** — colour swatch row (5 presets, same as current) with
     "Accent" label above
- **Close** — ✕ button in popup header; Escape key; click-outside-to-dismiss
- **Animations** — popup fades + slides in from the gear button anchor

**Implementation sketch:**
1. `index.html` — replace `<button id="theme-toggle">` with
   `<button id="settings-btn">⚙</button>`
2. `main.ts` — add `renderSettingsPopup()` that:
   - Creates the gear button with click handler
   - On click, creates/removes a popup element from `document.body`
   - Popup contains theme section (reuses `toggleTheme()`/
     `getCurrentTheme()` imports) and accent section (reuses `setColour()`/
     `VALID_PRESETS`/`PRESET_SWATCH` imports)
   - Handles Escape and click-outside-to-dismiss
3. `style.css` — add `.settings-btn`, `.settings-popup`, `.settings-popup-content`,
   `.settings-popup-section` styles; remove `.theme-toggle-btn` and the fixed
   `.colour-picker` styles

**Gating:** None — purely in-repo frontend work.

**Scope note:** ~3-5 person-hours for the popup logic + CSS + cleanup of old styles.

### §C.2 Metadata UX — title/author/date tags + default-screenshot keyframe

**Status:** [ ] open — Priority: Low

**Status:** [ ] open — Priority: Low

Two small per-captain UX additions, grouped together since the store
format is shared (`DocumentMetadata` null-separated name=value block before the footer):

1. **Metadata tags:** Decide whether to add a small tags block (title,
   author, capture date). Storage as null-separated name=value before footer. Trade-off:
   extra bytes per file vs discoverability.
2. **Store keyframe number to use as screenshot:** So that downstream
   tools (`zmbc-web-player` thumbnails, `zmbc-inspect`'s default
   snapshot) agree on which frame represents the capture without
   scanning.

Re-evaluate once a sentence is taken on whether the UX gain is worth the
schema cost; if not, both items drop together.

### §C.4 S3 media key prefix — `{platform}/{compo}/{name}`

**Status:** [ ] open — Priority: Low

Reorganise the S3 bucket object key layout from flat `lowres-stream/{name}.zmbc`
to a hierarchical `{platform}/{compo}/{name}.zmbc` structure:

```
# Current (flat)
media.lowres.stream/
  lowres-stream/andropolis.zmbc
  lowres-stream/astral_blur.zmbc
  data/andropolis/.meta.json
  data/andropolis/thumb.avif

# Proposed (hierarchical)
media.lowres.stream/
  dos/
    andropolis/
      andropolis.zmbc
      .meta.json
      thumb.avif
  amiga/
    xtal/
      xtal_004.zmbc
      .meta.json
      thumb.avif
```

**Scope items:**
- Update farm output directories and catalog generator (`app.py`) to write
  into `{platform}/{compo}/` based on Pouët metadata
- Update `upload.ts` object key construction to use platform/compo from
  file metadata (or manual selection during upload)
- Update `manifest.ts`, `browse.ts`, and `watch.ts` URL resolution to
  handle the new prefix (backward compat with flat paths via fallback)
- Update nginx proxy paths if needed
- Add a `platform` + `compo` fields to the manifest entry schema and
  studio metadata form

**Design note:** The `lowres-stream/` prefix was a placeholder from early
farm directory layout. The new schema mirrors industry convention
(Pouët's own ID → platform → group → demo) and keeps related assets
(colocated `.zmbc` + `.meta.json` + thumbnail) under the same prefix.
The `/data/` bucket path becomes implicit — each video's metadata and
thumbnails live alongside the `.zmbc` file in its prefix.

**Gating:** (upload portal) needed for manual uploads; the farm
can write to the new layout independently once the output path logic
is updated.

### §C.3 Browse card thumbnail animation on hover [closed]

**Status:** [x] closed — Priority: Low (shipped 2026-07-29)

Implementation in `frontend/zmbc-web-player/src/browse.ts`:
- `ANIM_PREVIEW_FRAMES = 8` frames decoded per card
- `__animFrames` array stored on card element
- `mouseenter` starts `setInterval` cycling at `ANIM_FRAME_MS = 150ms`
- `mouseleave` stops timer and restores static thumbnail
- Decodes from WASM decoder during `loadThumbnail()` — no Web Worker
- Simple `setInterval` cycling, no crossfade, no IndexedDB cache

**Design note:** Switched from `loadStreaming()` to `load()` for thumbnail
loading to avoid wasted HEAD/Range probes and the associated warning.
Thumbnails decode multiple frames anyway, so the full file is always needed.

### §C.5 Colour highlight selector — user-customisable accent hue

**Status:** [x] shipped — Priority: Low (2026-07-30)

Add a settings control that lets the user pick a highlight/accent colour
for the web player UI. Currently the accent is a fixed gold/amber
(`#d4943a`) defined as `--accent` in the CSS root — a colour picker or
preset palette would let users personalise the look.

**Scope items:**
- Add a colour picker or preset swatch selector to the theme/settings UI
- Store preference in localStorage (same pattern as `zmbc-theme`)
- Apply the chosen hue as a CSS custom property override on `:root`,
  propagating to all `--accent`-dependent styles (logo glow, buttons,
  cards, progress bars, filter pills, etc.)
- Preset palette: gold (default), cyan, magenta, green, and a
  "rainbow" auto-cycling mode
- Respect `prefers-reduced-motion` for the rainbow auto-cycle

**Scope note:** ~4-6 person-hours. Pure frontend, no backend changes.

### §C.7 Parallelize the web encoder — feasibility

**Status:** [ ] open — Priority: Low

Can the in-browser AVI→ZMBC encoder (`encode_avi` in `zmbc-encoder-wasm`)
be parallelized to speed up large transcodes?

**Current state (single-threaded):**
- `encode-worker.ts` runs one Web Worker per encode; the WASM module is
  single-threaded (no `rayon`, no `wasm_threads`; flacenc's
  `multithread` is explicitly disabled because
  `available_parallelism()` panics on wasm32).
- The streaming GOP pipeline holds one GOP's worth of frames in
  memory — peak RSS is already bounded to `K × frame_bytes`.
- The zoom-probe phase decodes ~5/6 of the stream serially before the
  first GOP is emitted (progress now reported, but still serial work).

**Why it's feasible:** each GOP opens with a keyframe (flags bit 0 on
every GOPBlock, §3.3), and the ZIDX seek index gives exact GOP
boundaries. GOPs are therefore **independently decodable+encodable** —
the classic GOP-level parallelism the container was designed for.

**Option A — N Web Workers (recommended, simplest):**
- Split the AVI frame stream into GOP-aligned ranges (frame ranges of
  `gop_size` each), assign each range to its own Worker (each loads its
  own WASM instance), and have the main thread concatenate the produced
  GOP chunks in order, rebuilding header + ZIDX.
- Each worker seeds its ZMBV decoder at its range's keyframe — no
  cross-range decoder state needed (palettes ride in each keyframe).
- Memory multiplier: N × (GOP buffer + WASM instance overhead). For 2-4
  workers on typical captures this stays well within browser budgets.
- Progress: aggregate each worker's fractional progress, weighted by
  frames per range.

**Option B — WASM threads (SharedArrayBuffer + pthreads):**
- Compile with `wasm_threads`/`rayon`, requires COOP/COEP
  cross-origin-isolation headers on the serving host. Heavier build,
  more moving parts, and the wasm32 thread-pool + flacenc interactions
  are risky. Probably not worth it vs Option A.

**Option C — parallel across files (tie-in with ):**
- When the upload portal transcodes a batch of AVIs, encode
  each file in its own Worker concurrently. Simplest win — no intra-file
  splitting needed.

**Caveats to resolve during design:**
- The zoom probe is global (samples across the whole stream) — decide
  whether each worker re-probes its own slice or the main thread probes
  once and broadcasts the result.
- Audio: per-GOP FLAC slices are derived from pre-computed PCM offsets;
  each worker needs its range's slice (no shared mutable state).
- Output assembly must preserve GOP order (header `frame_count` and
  ZIDX are order-sensitive).

**Related prior art:**
- Streaming GOP pipeline — per-worker memory model already
  bounded; multi-GOP output is chunk-atomic
- Multi-AVI drop — natural Option C pairing
- Encode progress fix (probe-phase reporting) — progress plumbing to
  aggregate across workers
- `encode-worker.ts` single-worker protocol — extend, don't replace

**Gating:** None — purely frontend + WASM build work. Best paired with
(multi-AVI batch) for the Option C quick win.

**Scope note:** ~8-16 person-hours for Option C (batch parallelism),
~16-24h for Option A (intra-file GOP splitting + assembly), 20-40h for
Option B (wasm threads — least recommended).

---

## §B — Blocked (external resources)

**Status:** 2 blocked items. Cannot make progress without external input.

### §B.1 Zero screen tearing, no interleaving artifacts, no timing drift over 5+ minute playback

**Status:** [~] blocked on physical playback hardware + reference
captures on local disk.

R.1, R.8 (lockstep audio math via `cumulative_samples()`), and R.9 are
resolved — re-encode pipeline + clock math + audio fix remain installed.
Only the human-eye + capture-card visual check remains outstanding.

### §B.2 S3-compatible object storage — media bucket

**Status:** [~] blocked on S3 account + access keys + bucket creation.

The project uses an **S3-compatible object store** as the production media
backend. Any provider supporting the S3 API works (RustFS for local dev, AWS S3, etc.).

Four pieces, treated as one entry because they ship together:

- **§B.2.a** Create an S3 bucket (`zmbc`) in the desired region.
- **§B.2.b** Generate S3 access key + secret key via the provider's console.
- **§B.2.c** Configure bucket CORS policy and public-read ACL.
- **§B.2.d** Deploy and validate end-to-end — upload `.zmbc` to S3 →
  nginx proxy → Wasm decode → WebGL render.

**Endpoint format:** `https://s3.REGION.example.com/BUCKET/...` (path-style)

**Web player hosting** is separate from the S3 bucket (not gated on this item).
Two topologies are supported, and the SPA bundle is identical in both — the
only difference is whether `ZMBC_MEDIA_BASE_URL` is set:

- **Reverse proxy** — nginx (`backend/deploy/prod/`) serves the SPA and
  `proxy_pass`es media to the store. Media is same-origin; no CORS involved.
- **Static host** — the bundle is published to any static host (Cloudflare
  Pages, Vercel, Netlify, S3 website hosting) and the browser reads media
  directly from the store's public base URL. Requires bucket CORS exposing
  `Content-Range`, `Content-Length` and `Accept-Ranges`, or seeking breaks.

**Note on §B.2.c:** public-read is provider-specific. The bucket-policy JSON
below is an AWS mechanism; Cloudflare R2 has no per-object ACL and instead
requires a public custom domain (or the managed `r2.dev` subdomain) attached to
the bucket. See `docs/DOWNSTREAM.md` §4.5.

Cross-references: (upload portal writes to S3).

## Format Constants Reference

The `.zmbc` container (Version 1) uses: **36-byte** header with `ZMBC`
magic, max dimension 8192 pixels, **28-byte** GOP lead-in (43-byte when
per-GOP time/audio is active), **16-byte** trailer, max fixture size
**50 MiB**.

## Cross-references — How this file relates to the rest

| Doc | What it covers | Where to look for open / blocked items |
|---|---|---|
| **This file (`docs/ROADMAP.md`)** | Forward-looking work, tier-organised. | You are here. |
| [`README.md`](../README.md) | Newcomer-facing overview + install + run. | Status section links here for open / blocked items. |
| [`CHANGELOG.md`](../CHANGELOG.md) | Notable changes per release. | Released / tombstoned work, by date. |
| [`docs/ARCHITECTURE.md`](./ARCHITECTURE.md) | Engineer-onboarding design doc. | §8 "Open architectural issues." |
| [`docs/FORMAT.md`](./FORMAT.md) | Byte-by-byte container spec. | §6 (max-dim rule, `2111bc5`); §E2 (reserved-bit contract); §E8 (forward_readable SKIP). |
| [`docs/DEPS.md`](./DEPS.md) | External dependency reference. | Runtime + dev + CI tools. |
| [`knowledge.md`](../knowledge.md) | Agent-context mirror of this file | Same §A/§B/§C scheme + per-commit archaeology. |

## S3 Configuration Reference

| Variable | Description |
|---|---|
| `S3_REGION` | Object storage region (e.g. `us-east-1`) |
| `MEDIA_BUCKET` | Media bucket name (e.g. `media.lowres.stream`) |
| `UPLOAD_BUCKET` | Upload bucket name (e.g. `upload.lowres.stream`) |
| `S3_ACCESS_KEY` | S3 access key (generated by provider) |
| `S3_SECRET_KEY` | S3 secret key (generated by provider) |
| `MEDIA_BASE_URL` | S3 API endpoint used by nginx proxy_pass |
| `ZMBC_S3_UPLOAD_URL` | Upload portal presigned POST endpoint |
| `ZMBC_CDN_BASE_URL` | Public CDN base URL for watch/studio links |

**Bucket policy:** Public-read for serving files. Write operations use
access keys. CORS policy must allow the web player's origin.

**Setup steps (one-time):**

```bash
# 1. Create bucket
curl -X PUT \
  --aws-sigv4 "aws:amz:${S3_REGION:-us-east-1}:s3" \
  --user "${S3_ACCESS_KEY}:${S3_SECRET_KEY}" \
  "https://s3.REGION.example.com/${MEDIA_BUCKET:-media.lowres.stream}"

# 2. Set public-read bucket policy on media bucket
curl -X PUT \
  --aws-sigv4 "aws:amz:${S3_REGION:-us-east-1}:s3" \
  --user "${S3_ACCESS_KEY}:${S3_SECRET_KEY}" \
  -H "Content-Type: application/json" \
  -d '{"Version":"2012-10-17","Statement":[{"Effect":"Allow","Principal":"*","Action":"s3:GetObject","Resource":"arn:aws:s3:::'"${MEDIA_BUCKET:-media.lowres.stream}"'/*"}]}' \
  "https://s3.REGION.example.com/${MEDIA_BUCKET:-media.lowres.stream}?policy"

# 3. Set CORS policy on media bucket (required for browser access)
curl -X PUT \
  --aws-sigv4 "aws:amz:${S3_REGION:-us-east-1}:s3" \
  --user "${S3_ACCESS_KEY}:${S3_SECRET_KEY}" \
  -H "Content-Type: application/xml" \
  -d '<?xml version="1.0" encoding="UTF-8"?><CORSConfiguration xmlns="http://s3.amazonaws.com/doc/2006-03-01/"><CORSRule><AllowedOrigin>*</AllowedOrigin><AllowedMethod>GET</AllowedMethod><AllowedMethod>HEAD</AllowedMethod><AllowedMethod>PUT</AllowedMethod><AllowedMethod>POST</AllowedMethod><AllowedHeader>*</AllowedHeader></CORSRule></CORSConfiguration>' \
  "https://s3.REGION.example.com/${MEDIA_BUCKET:-media.lowres.stream}?cors"

# 4. Create upload bucket for the upload portal
curl -X PUT \
  --aws-sigv4 "aws:amz:${S3_REGION:-us-east-1}:s3" \
  --user "${S3_ACCESS_KEY}:${S3_SECRET_KEY}" \
  "https://s3.REGION.example.com/${UPLOAD_BUCKET:-upload.lowres.stream}"

# 5. Upload test file to media bucket
curl -X PUT \
  --aws-sigv4 "aws:amz:${S3_REGION:-us-east-1}:s3" \
  --user "${S3_ACCESS_KEY}:${S3_SECRET_KEY}" \
  -T demo.zmbc \
  "https://s3.REGION.example.com/${MEDIA_BUCKET:-media.lowres.stream}/lowres-stream/demo.zmbc"
```