# Changelog — ZMBC Video Platform

All notable changes to this project are documented here.

The format follows [Keep a Changelog](https://keepachangelog.com/), and
versioning follows [Semantic Versioning 2.0](https://semver.org/) per
[`VERSIONING.md`](./VERSIONING.md).

All workspace crates (`zmbc-core`, `zmbc-encoder`, `zmbc-player`,
`zmbc-inspect`, `zmbc-decoder-wasm`, `zmbc-encoder-wasm`, `zmbc-avi`,
`zmbv-decoder`, `zmbc-worker-sheet`) are released in lockstep at the same
version. (`zmbc-worker` — the retired Rust Cloudflare Worker — was removed
2026-10-01; the production API is the TypeScript worker in `worker-ts/`.)

---

## [Unreleased]

### Fixed

- **Security rescan fixes (R1, R2, R5–R8, 2026-10-09).** `GET /api/catalog`
  answers the first value of a repeated query parameter — the one its edge
  cache key holds — so `?id=A&id=B` can no longer cache B under A. Login and
  register read a size-capped body and refuse emails over 254 characters
  before writing any rate-limit row; register's D1 limiter runs after the
  captcha. An unauthenticated `/api/auth/me` no longer clears the session
  cookie (a cross-site link could log users out). CI pins third-party actions
  to commit SHAs, installs wasm-pack from a checksummed release, and runs
  `ci.yml` with `contents: read`. `.env` / `.dev.vars` are git-ignored, and
  upload filename stems are capped at 200 characters.

- **Session cookie instead of localStorage.**
  The Worker sets `__Host-zmbc_session` (HttpOnly, Secure, SameSite=Strict);
  no token is readable by page JS any more. A cookie only authenticates an
  unsafe method with an allowlisted `Origin`; CORS echoes the exact origin
  with credentials. The SPA gets identity from `GET /api/auth/me`, logout is
  server-side, the avatar is escaped. Users log in once again after the
  upgrade. The HMAC key is cached per isolate and admin stats run
  concurrently. The admin page read `is_admin` (the Worker sends `admin`),
  so the badge and the revoke toggle never worked; fixed.
- **Escaping and CSP (OPUS F-I, F-E, 2026-10-08).** `formatMeta` output is
  escaped, pouët API fields are type-coerced, admin URLs encode the user id.
  Cloudflare JS Detections (Bot Fight Mode) needs `'unsafe-inline'` or a
  per-request nonce, neither possible for the static SPA: documented as
  "turn Bot Fight Mode off"; the CSP stays strict.
- **Streaming recompress, faster encoder (OPUS D7, P8, P11, 2026-10-08).**
  `encode --from-zmbc` re-encodes GOP by GOP (peak RSS e.g. 2556 → 308 MB,
  output byte-identical in 11/11 runs). The encoder compresses each GOP once
  at the target level and runs the PNG-Sub trial at zstd 3: 25–40% faster,
  frames bit-exact, size within +0.09%. The player decodes each GOP with its
  own pixel format. The encoder wasm gets release LTO (−2.8% gzip).
- **Low-severity OPUS items + GOP ceiling (2026-10-08).** CSP `script-src`
  drops `'unsafe-inline'` (F-E; the inline theme script is hash-pinned);
  thumbnail backgrounds set via `setProperty` (F-F); `gop-stats` finds the
  first GOP from the ZIDX length instead of a byte search (D12);
  upload-complete cross-checks the header `frame_count` against the index
  (S19), `pouet_id` must be a positive integer, and `limit`/`offset` must be
  integers (S20). The D13 per-GOP ceiling is raised from 64 to 256 MiB in
  the Worker and the player: a real 255-frame high-entropy capture has a
  134 MiB GOP, which 64 MiB rejected.
- **Streaming decode in verify / pack / seek / player (OPUS D7, 2026-10-08).**
  These decode frame by frame instead of holding a whole GOP: verify peak RSS
  385 → 81 MB and pack (catalog-sync recompress) 5.44 → 2.47 GB on a 640×480
  32bpp file, with byte-identical output; the player buffers 8 frames ahead
  instead of two whole GOPs. Also: player Opus 30 s span ceiling, D6 residuals
  (bad-ZIDX panic, per-GOP channel limits, overflow-safe sample math),
  `metadata_to_json` emits valid JSON (D11), duplicate metadata keys resolve
  last-wins per FORMAT.md (D16), unknown per-GOP pixel formats are rejected
  everywhere (D15).
- **Worker hardening.** The stored
  operator report caps listed keys (S8) and the digest is mail-safe; "Run now"
  no longer advances the digest watermark (S9); usernames may not mix
  Latin/Cyrillic/Greek/Armenian/Cherokee look-alikes (S15); demoting the last
  admin is atomic and unknown users get 404 (S17); the cron prunes old
  rate-limit and grant rows, dead code removed (S20).
  `worker-ts/scripts/cf-media-hardening.sh` adds `nosniff`, forced download
  for non-media types and a 2-day expiry on staged uploads.
- **Browse cards load a small poster, not the whole thumbgrid (,
  2026-10-08).** New `<stem>.thumb.avif` card poster (320×240, 15–55 KB vs
  0.28–0.76 MB sheets): rendered by the upload page (encoder wasm
  `render_zmbc_poster`) and uploaded through the Worker presign flow
  (`kind: "poster"`, 256 KiB cap, published with the media Cache-Control),
  by `zmbc-inspect thumbgrid --poster/--poster-gop`, and backfilled by
  catalog-sync. Cards fetch the sheet only on pointerenter/focus or as a
  low-priority idle prefetch of visible cards (≤ 2 at a time, off on
  Save-Data / slow links); the per-card HEAD probe is gone. A 96-card page
  drops from ~35 MB down / ~410 MB decoded to ~2–3 MB / ~30 MB before
  prefetch. The admin Stats tab shows the report's uncapped orphan/missing
  totals.
- **Lighter password hashing.** PBKDF2 drops from 600k
  to 100k iterations (~66 ms → ~12 ms locally; the Free plan allows 10 ms
  CPU). Existing hashes keep verifying at their own cost and are re-hashed at
  100k on the next successful login.
- **D1 schema ships through migrations in CI.** The
  Worker deploy runs `wrangler d1 migrations apply --remote` before publishing
  (it ran `schema.sql`, whose `CREATE … IF NOT EXISTS` never adds a column, so
  0003/0004 never reached prod). New `0000_baseline.sql`; `migrations.test.ts`
  proves baseline + migrations == `docs/schema.sql`. One-time operator step:
  `worker-ts/scripts/d1-migrations-bootstrap.sh` records hand-applied
  migrations (read-only probe, confirms before writing).
- **Registration abuse.** Cloudflare Turnstile on
  register when `TURNSTILE_SECRET` is set (token verified before any DB
  lookup or hash; widget shown when `ZMBC_TURNSTILE_SITE_KEY` is set, CSP
  follows). A taken username and a taken email now get the same 409.
- **Decode fuzzing in CI (OPUS §C, 2026-10-08).** New `fuzz_decode_file`
  (whole-file decode incl. streaming, audio, seek), `fuzz_avi`, `fuzz_zmbv`;
  seeds generated by `fuzz/examples/gen_seeds.rs`; a CI `fuzz` job runs all
  six targets 60 s each under a 2 GiB RSS cap.
- **Catalog reads and media caching.**
  Browse fetches the whole public catalog in one `GET /api/catalog?all=1`
  (no COUNT; 20× fewer D1 rows read per uncached load), served from the
  Worker edge cache with a body-digest ETag (304 on `If-None-Match`) and a
  30 s TTL. `#/watch?id=` resolves through an indexed `?id=` lookup
  (migration 0005) instead of waiting for the whole catalog; upload-complete
  persists the stable `id`. Published `.zmbc` and thumbgrid objects carry
  `Cache-Control: public, max-age=86400`; `worker-ts/scripts/cf-media-cache-rule.sh`
  adds the media-host Cache Rule.

- **Upload: no duplicate uploads, "Upload another" (2026-10-07).** The upload
  button stays disabled after a successful upload (a second click used to
  publish a second copy), upload-complete answers 409 "already uploaded" for
  a file whose content etag matches one the same user already published, and
  the success card offers "Upload another" instead of auto-redirecting.
- **OPUS.md 2026-10-06 residuals (2026-10-07).** D8 regression: the keyframe
  bound is the physical `1 + 768 + w·h·4` again (a 1 MiB ceiling rejected
  640×480 32bpp keyframes); 4K 32bpp parses. Login/register timing oracle
  (S3) actually closed; admin moderation sticks (S11, migration `0004`);
  stale staging uploads deleted (S1); sidecars deleted with the video (S2);
  64 MiB per-GOP cap server- and client-side (D13); native audio caps (D2),
  30 s span / Opus ≤ 2 channels (D9), sample rate 1000–384000 Hz (D10),
  exact `gop_video_uncompressed` bound (D7), lazy streaming buffer (D3); lazy
  routes no longer race or blank-page on a failed chunk; mock-auth secret
  out of the prod bundle (F2); Worker `type` mapped; wasm-opt + release LTO.

### Changed

- **Daily operator report: bucket sweep + digest mail (2026-10-06).** A
  Worker Cron Trigger (`0 6 * * *`, `worker-ts/src/report.ts`) checks that
  every R2 object is registered: a catalogued `.zmbc`, its sidecars or
  `thumbnail`, the manifest, or an upload still in flight. Anything else is
  an orphan; catalogued videos whose object is gone are `missing`. It reports
  only and never deletes. It also digests new users, videos and moderation
  removals since the previous run. The latest report lives in D1
  `operator_reports` (migration `0002`) and on the admin Stats tab
  (`/api/admin/report`, POST = run now). Mail goes through a Cloudflare Email
  Routing `send_email` binding (`DIGEST_EMAIL`; the recipient is the
  `DIGEST_TO` secret, kept out of the repo): the digest whenever something
  changed, sweep findings weekly (Mondays).

- **Users are identified by a unique username; user ids are short
  (2026-10-06).** `name` is now the username: 2–32 characters, unique
  case-insensitively (`idx_users_name`, `COLLATE NOCASE`), and registration
  answers 409 `username already taken`. The opaque `user_id` used in keys and
  URLs is `u` + 8 hex (was `user_` + 32 hex), retried on collision.
  `worker-ts/migrations/0001_short_user_ids.sql` shortens existing ids in
  every table and adds the index; outstanding JWTs need a fresh login.
  Fixed alongside: in Worker mode the register form created a browser-local
  mock account the Worker never saw — it now calls `/api/auth/register`.
  Upload keys shrink the same way: `u/<user>/<6 hex>-<name>.zmbc` (was a
  36-char UUID). A drawn key that was ever granted or catalogued is redrawn,
  never reused — the grant upsert would reopen it and overwrite that video.

- **Upload portal uses the Worker API (2026-10-05, W18).** With
  `ZMBC_API_BASE_URL` set, `#/upload` presigns via `/api/presign-upload`,
  PUTs straight to R2 and finalises with `/api/upload-complete`; the
  presigned-POST relay remains the local-dev path. The Worker now signs for
  the `zmbc-media` bucket at the account R2 endpoint (it targeted a
  non-existent `zmbc-media`), and studio save reads the session JWT from
  `localStorage` (it read an always-empty `sessionStorage`).

- **Encoder + decoder performance (2026-09-28, OPUS.md P1/P2).** The video
  encoder now holds one `zstd::bulk::Compressor` per encode run and reuses
  it across every GOP chunk (WebSys allocates a new compression context on
  every `bulk` call — ~72 ms per 2 KB input vs ~4 µs reused, a ~50×
  slowdown that dominated encode time), and the SUB trial compresses at
  fast level with only the winner re-compressed at full level. The wasm
  decoder keeps a held-open stream after a batch and steps it frame-by-frame
  through `decode_frame` (subsequent-frame fast path) instead of replaying
  the whole container from GOP 0 — full-buffer playback is O(n) per frame
  instead of O(n²) per session; the stream is dropped on seek/block-decode
  paths and re-armed from the batch the seek landed in.

- **Worker: cheaper-to-attack password hashes and edge-based rate
  limiting (2026-09-28, OPUS.md W12/W15).** New passwords hash with
  PBKDF2-SHA256 at 600k iterations (was 100k); stored iterations are
  honoured per-hash so existing users verify unchanged, and verification
  rejects out-of-range counts so a malicious stored hash cannot weaponise
  our own Worker CPU. The public catalog GET, login bursts and upload
  bursts are rate-limited by the Workers Rate Limiting binding (edge
  counters) instead of a D1 write per request — a viral link can no longer
  exhaust the D1 write quota or 429 the catalog via a limiter error.
  Hourly/daily upload quotas and login-failure locks stay in D1
  (auth-gated, low-volume). `node_compat` is dropped from wrangler.toml.

### Security

- **Web platform: Content-Security-Policy on all three delivery paths
  (2026-09-28, OPUS.md F3).** A single origin-agnostic policy
  (`scripts/csp.mjs`) ships as a build-injected `<meta http-equiv>` in
  index.html (vite plugin), a literal in `public/_headers`, and an
  `add_header` in `backend/deploy/prod/nginx.conf`. It pins every inline
  script by SHA-256 hash (the build fails if index.html gains an unhashed
  inline script), allows `wasm-unsafe-eval` for the wasm decoder/encoder
  (never plain `unsafe-eval`), pins Google Fonts, keeps `blob:` for the
  encode canvas path, and folds deployment-specific media/API origins into
  img-src/media-src/connect-src only, via `ZMBC_CSP_EXTRA_SOURCES`. A
  vitest guard suite asserts the three literals stay in sync and that the
  extra sources never widen script/style; the deploy workflow passes the
  variable through. `default-src 'self'` blocks the token-theft exfil
  vector a stored XSS would otherwise rely on.

- **Decoder/parser hardening and mock-auth gating (2026-09-28, OPUS.md
  D1/D2/D4/D5/F2).** A declared `gop_video_uncompressed == 0` is rejected
  and the decompressors no longer treat a zero cap as "unlimited" (a 16 KB
  payload was reproduced inflating to 512 MiB). Audio decompression caps
  now derive from the GOP's §R.8 sample span instead of the file's
  untrusted u32. The §E.7 index write errors on GOPs above 255 frames
  instead of silently saturating (wrong seeks, misplaced audio), the wasm
  encoder clamps `gop_size` to 1..=255, and the upload UI matches. AVI
  `movi` chunk allocations are bounded by the bytes actually remaining.
  The mock-auth machinery — including the bundled JWT signing secret — is
  compiled only into dev builds with `VITE_MOCK_AUTH=true`.

- **Workers: upload-flow hardening per the 2026-09-28 review (W3, W4, W5,
  W6, W7, W9, W10, W13, W14, W19); frontend featured-carousel XSS (F1).**
  upload-complete requires a per-user `pending_uploads` grant and rejects
  keys owned by others; the container is validated with the real FORMAT.md
  offsets and CRC-32Cs (counts from the file, never the request); catalog +
  meta + grant consumption write atomically with `moderated = 0` and only
  descriptive client fields. presign issues a presigned PUT covering the
  exact per-user key and bound size. The admin role is re-read from the DB
  on every request; moderation deletes cascade, remove R2 objects and
  tombstone the key. JWTs require `exp` with pinned `iss`/`aud` and a
  ≥ 32-char secret; the unusable double-submit CSRF gave way to exact
  origin checks, dev-gated localhost, a CORS allowlist with preflight, and
  per-IP/failure-only login limits with anti-enumeration. update_metadata
  binds its parameters again (was always-500). The Rust worker's JWT
  verification was repaired (base64url decode + `verify` key usage) and
  `/api/process` is admin-gated. The featured carousel assigns thumbnails
  through the CSSOM instead of a breakable `style` attribute.

### Changed

- **Web platform: settings gear inline in every view header; navigation
  moved into the settings popup (2026-09-28).** The gear is re-parented into
  a per-view `#settings-slot` (same size/shape as the auth/back buttons;
  fixed top-right fallback for headerless views) instead of floating in the
  body corner, and the Player/Encode/Studio/Upload/About links live in a new
  Navigate section of the settings popup, which now anchors fixed beneath
  the gear. The `.watch-header` 58px right-padding reservation is gone.

### Added

- **Web platform: auth button on all routed views and a `#/admin` operator
  route (2026-09-28).** `renderAuthButton` is wired into the nav of every
  routed view (browse, watch, encode, upload, studio, about), the nav's
  "About lowres" link is renamed "About", and a new `#/admin` route renders
  an operator panel (users / videos / stats tabs backed by the Worker's
  `/api/admin/*`) with its own `__adminCleanup` registration. The demo
  capture assets for the landing/about demo are bundled.

- **Web player: one reused frame buffer (2026-09-24).** `decodeFrameAt`
  copies each frame into a decoder-owned buffer instead of allocating a new
  `Uint8Array` per frame (~85 MB/s of garbage at 640×480 × 70 fps). The
  returned `pixels` is valid until the next call.

- **Web player: pixel-aspect correction, per-axis sharp scaling and a
  two-tier CRT emulation (2026-09-23).** The header's `PAR_4_3` byte is now
  honoured — 320×200 plays at 4:3 instead of 16:10 — with a persisted
  **4:3 / 1:1** toggle. Sharp bilinear prescales each axis separately, a new
  **Smooth** scaling mode is available, and integer scaling keeps an exact
  width under a 4:3 aspect. The **CRT** tier is rewritten as one
  source-space shader: scanlines follow the picture's own rows (a
  luminance-dependent beam per source row, in linear light), masks are
  brightness-neutral and fade out at small scales, and the five presets
  (Scanlines, Shadow Mask, Aperture Grille, Slot Mask, Arcade) render in a
  single pass. The new **CRT Deluxe** tier ports the desktop player's nine
  platform presets and post effects (warp, chromatic aberration, bloom,
  composite artifacts, noise, flicker, ghosting) with Details / Wear /
  Curvature sliders, compiled only when selected. Scaling, aspect and CRT
  choices are remembered; `S`, `A` and `C` cycle them on `#/watch` and
  `#/player`.

- **Web-player render/presentation instrumentation and console profiling
  (2026-09-15).** `Renderer.timing` exposes per-frame `uploadMs`
  (`texImage2D`) and `drawMs`; both players measure presentation latency
  (texture upload → the compositor tick that puts the frame on screen). The
  F1 details overlay's Performance tab gained **Render**, **Present** (each
  `last · mean · p95`) and **Frame budget** (decode + render as a share of
  one frame interval; amber at 75 %, red at 100 %). New
  `zmbc-web-player-shared/perf-console` logs a one-time session profile (GPU
  via `WEBGL_debug_renderer_info`, cores/RAM, video geometry and codec,
  decoder path, output geometry and scale) plus a rolling one-line summary
  every 5 s while playing — on by default, `?perf=0` silences it. Motivated
  by a Raspberry Pi 4 report: the overlay competes for the budget it
  measures on slow hardware, and a console line can be pasted into a bug
  report. Analysis in `RPI.md`.

- **`zmbv-to-av1.sh` — lossy ZMBV+PCM `.avi` → AV1+Opus Matroska
  transcode script (2026-09-10).** For publishing/sharing captures where
  ~20× smaller matters more than bit-exactness (the `.zmbc` pipeline still
  wants the lossless `zmbv-repack.sh`): libaom-av1 yuv444p full-range
  bt709 CRF 20 with `tune-content=screen` (palette prediction + intra
  block copy for pixel art / text modes), cpu-used 6, keyframe interval
  derived from the real rational framerate, Opus 128k VBR at 48 kHz.
  Overrides: `AV1_ENCODER=libsvtav1` (faster, 4:2:0), `AV1_CRF`,
  `AV1_CPU_USED`, `AV1_PIX_FMT` (incl. `gbrp` RGB passthrough),
  `AV1_KEYINT_SECONDS`, `OPUS_BITRATE`, `AV1_HALF_RES=1` (nearest-neighbour
  halving, pixel-perfect for pixel art).

- **`#/encode` result card previews the per-GOP AVIF thumbgrid and
  downloads it (2026-09-07).** The encode worker already rendered the
  grid (Rust `render_zmbc_thumbgrid`) before posting the result; the
  encode page now keeps it, shows the same real-AVIF preview as the
  upload page (caption mirrors the server geometry from the AVI probe +
  GOP size), and adds a "Download thumbgrid .avif" button that saves
  `<stem>-thumbgrid.avif` — so a download-only encode can carry its
  thumbnails too. New `encode-thumbgrid-preview` e2e asserts the preview
  decodes as real AVIF and the downloaded file is AVIF.

- **Upload page generates the per-GOP AVIF thumbgrid during the encode —
  AVI transcodes AND direct .zmbc uploads (2026-09-07).** New Rust
  `render_zmbc_thumbgrid` in `zmbc-encoder-wasm` (ravif, mirroring
  `zmbc-inspect thumbgrid`): per-GOP keyframe early-stop decode,
  bilinear 160×120 cells, fixed 8-col × ≤64-cell geometry,
  stride-sampled keyframes ending on the final GOP's keyframe — decoding
  only the sampled keyframes, never one per GOP. Transcodes render the
  grid INSIDE the encode worker before posting the result; direct `.zmbc`
  uploads render it in a one-off worker in parallel with the `.zmbc`
  POST (files ≤ 1 GiB — larger keep the relay's grid, and the upload
  page still never materialises multi-GB files). Real AVIF in every
  browser, so the earlier canvas-based TS generator
  (`generateServerGeometryThumbgrid`, a PNG no-op on Chromium/Firefox)
  was removed with its tests. The grid is uploaded as
  `<stem>-thumbgrid.avif` right after the `.zmbc` (new
  `uploadSidecarPresigned` helper, shared with the `.meta.json`
  sidecar), overwriting the relay's grid — the studio thumbnail picker,
  watch scrubber and browse cards have thumbnails the moment the
  post-upload redirect lands, with no server-side wait. The transcode
  result card shows an on-page preview of the exact grid uploaded.

### Changed

- **Web-player render path optimized for low-end GPUs (2026-09-15).** None of
  these change what is drawn. An **integer-scale fast path** binds the
  one-tap `NEAREST` program instead of the four-tap sharp-bilinear shader
  whenever the canvas is an exact equal integer multiple of the texture
  (where the shader provably degenerates to nearest-neighbour). The WebGL
  context now requests `alpha: false, depth: false, stencil: false`, so the
  compositor takes an opaque blit and no depth buffer is written and
  resolved per frame. `uploadFrame` calls `texSubImage2D` when the frame
  dimensions are unchanged instead of respecifying the texture's GPU storage
  every frame. The per-frame `getComputedStyle` + `clientWidth` layout flush
  in `draw()` is memoized behind a `ResizeObserver` (falling back to
  measuring every frame where none exists). `showFrame`'s per-frame
  `getElementById` lookups are cached and the visible timecode is compared
  before writing.

- **Upload page's 50–90% progress band now reflects the real work in
  flight (2026-09-10).** During direct `.zmbc` uploads the client already
  renders the per-GOP AVIF thumbgrid in parallel with the POST, but the
  band always faked a "Generating thumbnails (AVIF)…" server-side ramp.
  It now branches on the client-grid promise at body-sent: pending →
  "Rendering thumbnails…" ramp; grid ready → rest at 90% "Finishing
  upload…" (nothing grid-related is left to wait for — the client grid
  overwrites the relay's right after the POST); no grid → the legacy
  server-side ramp. The XHR is never delayed by the render.

- **AVIF thumbnail quality raised (2026-09-07).** ravif quality moves
  85 → 95 in both Rust encoders (`zmbc-inspect` `render.rs`,
  `zmbc-encoder` `report/png.rs`) and the new wasm encoder
  (`zmbc-encoder-wasm` thumbgrid); the legacy in-browser canvas
  generator's `AVIF_QUALITY` (`image-format.ts`) and `GRID_QUALITY`
  (`thumbnail-grid.ts`) move 0.85 → 0.95 — thumbnails stay
  artefact-free at 2× DPI while remaining a fraction of the PNG size.

### Deprecated

### Security

- **Presign relay object policy (2026-09-24).** The relay writes only
  `<name>.zmbc`, `<name>-thumbgrid.avif` and `<name>.meta.json`, with
  server-chosen Content-Type / Cache-Control; `manifest.json`, HTML and any
  other name are refused. Existing videos are never overwritten, a
  thumbgrid needs the grant returned by its own video's upload, oversized
  bodies are refused from `Content-Length` before being read, sidecars are
  size-capped and type-checked, manifest updates are serialised. Before,
  anyone holding the (public) upload token could replace the catalog, other
  users' videos, or plant `text/html` on the site origin.
- **Decoder hardening against crafted `.zmbc` / AVI input (2026-09-24).**
  Chunk lengths are no longer allocated before reading; the web player
  verifies header and GOP chunk CRC-32C; wasm decompression and RGBA
  buffers are bounded (physical size and 1 GiB); AVI header sub-chunks and
  frame dimensions and ZMBV inflate output are capped. Each previously let
  a few-byte file abort the decode worker or the encoder.
- **Studio save target (2026-09-24).** The studio only edits a `.zmbc`
  hosted on the site or its configured media origins; a crafted
  `#/studio?url=` could previously make Save overwrite another video's
  metadata. The relay token is no longer sent to non-relay origins.

### Removed

- **Web player: the four output-space CRT fragment shaders** (`CRT_SCANLINE`,
  `CRT_SHADOW_MASK`, `CRT_APERTURE_GRILLE`, `CRT_PHOSPHOR_RGB`) and the
  `phosphor-rgb` preset id, replaced by the source-space CRT tier (the
  closest successor is `slot-mask`). The CRT choice was never persisted, so
  no stored value needs migrating.

### Fixed

- **Uploads over 64 MiB refused ("file size out of range") (2026-10-06).**
  The cap existed because upload-complete loaded the whole object into the
  Worker (128 MB isolate) to parse ~330 KiB. It now range-reads only the
  header + ZIDX (checked against the real object size), so the cap rises to
  1 GiB and the error states it. The pending grant now stays completable for
  6 h after the URL's 300 s start deadline; a long PUT used to finish after
  the grant expired (410 at upload-complete).

- **Worker-catalog videos failed with "No seek index found" (2026-10-05).**
  `fetchWorkerCatalog` used the bare object key as the entry URL, so the
  player fetched `lowres.stream/lowres-stream/…zmbc` same-origin and got the
  Pages SPA fallback (`200 text/html`) instead of the video. Entry `url` and
  `thumbnail` are now resolved against the media base, as the static
  manifest path already did.

- **Auth buttons rendered as white UA buttons; links used UA blue
  (2026-10-05).** The Auth UI block of `style.css` had been pasted inside
  an open `@media (max-width: 400px)`, so the sign-in, avatar, dropdown
  and auth-gate styles only applied on ≤400px screens. The media opener
  is back on its own rules, and bare links now take `var(--accent)`.

- **Studio catalog lookup hit D1's 50-byte LIKE cap (2026-10-05).**
  `#/studio` searched `/api/catalog?q=<full object key>`, a ~120-byte LIKE
  pattern D1 rejects ("pattern too complex"), and rebuilt the key from the
  basename, dropping `u/<user>/`. `/api/catalog` now takes an exact `key=`
  filter and 400s an over-long `q`; studio derives the key from the URL
  path (`objectKeyFromUrl`) for both load and save.

- **upload-complete 500 "catalog write failed" (2026-10-05).** The Worker
  inserts `catalog.created_at` (and the admin list sorts on it), but the
  column was missing from `docs/schema.sql`; it is now declared. Apply to
  prod D1 with `ALTER TABLE catalog ADD COLUMN created_at INTEGER`. The
  catch now logs the underlying D1 error (`wrangler tail`) instead of
  swallowing it.

- **Worker API base defaulted to the prod workers.dev URL — broke vitest and
  would ping prod from dev (2026-09-28).** The restored frontend batch added
  `__ZMBC_API_BASE_URL__` to `vite.config.ts` with a hardcoded
  `https://lowres-stream.example.workers.dev` fallback. `loadManifest()`
  tries the Worker catalog API first whenever a base is configured, so every
  vitest run consumed the stubbed fetch against an unexpected prod call (9
  `manifest.test.ts` failures) and dev builds would contact production before
  falling back. It now defaults to `""` like the sibling `__ZMBC_*__` vars;
  prod opts in via the new `ZMBC_API_BASE_URL` repo variable in the deploy
  workflow (the read-only public site stays static-manifest-only).

- **`encode --from-zmbc --audio-codec opus` silently skipped the resampler;
  any non-48 kHz source played ~8.8% fast (2026-09-16, ).** The header's
  `audio_sample_rate` field and the encode path's *source* rate were one
  value. `effective_audio_sample_rate` returns a hardcoded 48000 for Opus,
  which is correct for the header field it is documented to serve — on the
  `--from-video` path ffmpeg's libopus really has resampled. The
  `--from-zmbc` path has no ffmpeg: it slices the decoded source PCM at the
  source rate, but applied `effective_audio_sample_rate` at the
  `write_zmbc_reencode` call site and passed that header-intended 48000 down
  as the source rate, so `encode_gop_opus_raw`'s `source_rate ==
  OPUS_SAMPLE_RATE` gate concluded nothing needed resampling. 44.1 kHz PCM
  therefore reached a 48 kHz Opus encoder relabelled rather than converted,
  and because each GOP's timeline slot is still sized from the video
  framerate the short stream was silence-padded to fit — roughly 8.1% of
  every GOP was a periodic gap, on top of the speed-up. `write_zmbc_reencode`
  now takes `source_audio_sample_rate` (the rate the PCM slices are actually
  at, feeding both the encode call and the `source_frames_before` resampler
  phase seed) and applies `effective_audio_sample_rate` itself for the header
  field alone; `--from-zmbc` passes the source rate through untouched. Pure
  plumbing — the phase-correct `Resampler` already existed. The `--input`
  path (FLAC/None only, where the transform is the identity), the ffmpeg path
  and the wasm encoder already kept the two rates apart and were never wrong.
  New `e2e_from_zmbc_opus_resamples_non_48k_source` decodes the output
  through an independent §6.35 oracle and asserts each GOP's last 5 ms
  carries signal; the sample count alone cannot catch this, because the
  silence pad keeps the slot full, which is why `verify` stayed green.
  `docs/FORMAT.md`'s `Audio Sample Rate` header row now states that it is the
  rate of the **stored** stream — always 48000 for Opus — which is the
  ambiguity the bug lived in.

- **Details overlay: dead tab switcher, per-frame rebuild while closed, and
  four smaller defects (2026-09-15).** `setActiveTab`'s `forEach` callback
  parameter shadowed the method's `tab` argument, making every comparison
  `Element === string`, so no tab or panel ever became active. The overlay
  rebuilt its full markup on every rendered frame even when hidden, because
  the `_visible` and `_editorInputFocused` guards were lost when `_render()`
  was inlined into `render()`. `buildDetailsOverlayHTML` had been stubbed to
  return a literal string; the template is extracted back into it and
  `DetailsOverlayRenderer` calls it for the initial build. Three ids the
  incremental update path writes to (`dov-gop-boundary`,
  `dov-audio-timeline`, `dov-audio-decode`) did not exist in the template,
  freezing the GOP-boundary stats, audio timeline and audio-decode rows at
  their first-render values. The decode-rate estimate divided by a zero mean
  and rendered `Infinity fps`. The fetch-policy editor stopped showing
  clamped values after Apply — `DetailsOverlayRenderer.invalidate()` now
  forces the full rebuild that INPUT `value=` attributes need.

- **Anchor-as-button cleanup in the studio and watch views (2026-09-14).**
  The studio "Watch now" control was an `<a href="javascript:void(0)">`
  placeholder link; it is now a real `<button type="button">` whose click
  navigates to `#/watch?url=…` through the router's `navigate()` helper,
  with `updateWatchButton()` reduced to a visibility toggle. The watch
  view's Pouët comment link dropped its `href="#"` placeholder. A full
  audit of all 36 anchor sites across both frontend packages found no
  other anchor-as-button cases.

- **Details overlay tab switching was dead in the browser (2026-09-14).**
  The F1 overlay's tab bar (Video/Stream/GOP/Performance/Cache/Plot) relied
  on an inline `<script>` inside the overlay HTML, but the overlay is
  injected via `innerHTML`, and scripts inserted that way never execute —
  clicking a tab did nothing at all. Tab state is now owned by
  `DetailsOverlayController` (a `_activeTab` field that survives the
  per-frame innerHTML rebuild), passed into `buildDetailsOverlayHTML` via
  the new `activeTab` field, and tab clicks are handled by the delegated
  container listener that already survives rebuilds. A stale `gop` tab
  falls back to `video` when the file's block count drops to 1. The
  `far-backward-seek` e2e now selects the Cache tab before reading the
  decode-block counter.

- **`zmbc-decoder-wasm` test fixture generators wrote to a stale path
  (2026-09-14).** The `generate_*_fixture` tests still wrote
  `gop_3frames.zmbc` / `multi_res_2gops.zmbc` to `../zmbc-web-platform/`
  (the frontend's pre-move location), so running the ignored generator
  tests silently recreated the old directory layout. They now write to
  `frontend/zmbc-web-platform/tests/fixtures/`, and both fixtures were
  regenerated with the current builder code (their bytes had drifted).

- **Details overlay tests updated for the tabbed layout (2026-09-14).**
  The tab-bar rework in `7fa32da1` left 6 `details-overlay` tests and the
  `far-backward-seek` e2e asserting the old always-visible section layout;
  they now assert the tab bar, the GOP-panel gating on `totalGopBlocks > 1`,
  and the Cache tab location of the decode-block counter.

- **Upload page's 50–90% progress band mislabelled a still-running client
  thumbgrid render (2026-09-10).** The band's client-thumbgrid arbitration
  attached its `.then` inside `xhr.upload.onload`, so a pending client render
  was never shown as the work in flight — the 500 ms safety timer started the
  server-side "Generating thumbnails (AVIF)" ramp over the genuinely-running
  client render. The band now ramps as "Rendering thumbnails…" immediately at
  body-sent and arbitrates on settle (grid in hand → rest at 90% "Finishing
  upload…"; no grid → the legacy server-side ramp); an already-resolved
  promise clears the ramp in a microtask before its first 200 ms tick, so the
  wrong label never flashes, and the immediate ramp doubles as the
  never-freezes guarantee that made the safety timer redundant.

### Security

## [0.2.0] — 2026-08-18

### Added

- **Browse grid pages the catalog — only a window of cards is rendered, and
  the full view state lives in the URL (2026-08-13).** The grid previously
  materialised every manifest entry as a DOM card, so DOM nodes
  (~16/card) and decoded-thumbgrid memory grew linearly with the catalog
  (16.2k nodes / ~1.1 GB renderer RSS at 1,000 entries; JS heap stayed flat
  at ~6–9 MB — see docs/MEMORY.md "Catalog Scale Stress Test"). It now
  renders one `BROWSE_PAGE_SIZE` (96) card page at a time with a
  prev/next + page-number bar (hidden on a single page); filters still
  apply across the whole catalog and jump back to page 1. The URL carries
  the state — `#/browse?page=N&q=…&platform=…&type=…&group=…`
  — with `history.pushState` for page changes (each page is a back/forward
  entry) and `replaceState` for filter changes (no history spam per
  keystroke), so shared links and back/forward restore both the filters
  and the page. Re-measured with the new stress tooling: DOM nodes
  (~2.45k) and renderer RSS (~720 MB) are FLAT from 250 → 1,000 entries.
  Also fixed en route: a URL/saved search now populates the search input
  (it filtered silently with an empty box before). Dev tooling:
  `scripts/dev/stress-catalog.py` + `measure-browse-memory.mjs` reproduce
  the catalog-scale sweep.

- **`zmbc-encoder encode --force-keyframe <FRAME>` (repeatable, 2026-08-11).**
  Forces a keyframe at an absolute 0-based frame index, starting a new GOP
  there even before the keyframe interval elapses — the hybrid-GOP building
  block (large GOPs on static content, short GOPs at scene-change / loop
  boundaries). Supported on the `--from-zmbc` and `--input` re-encode
  paths (`--from-video` rejects it with a clear error). Because the §E.7
  keyframe interval restarts after every GOP, forced keyframes sparser
  than the interval re-align the existing keyframe grid without adding
  GOPs (measured free on the 4×-loop fixture: same 12 keyframes, −1.8 %
  file size, 10× faster scene-boundary backward scrubs); denser
  placements add GOPs and pay their keyframe cost.

- **CPU mirror + pixel-level tests for the scaling shaders (2026-08-09).**
  `zmbc-web-player-shared/src/scaling.ts` is a line-for-line TypeScript port of
  the scaling GLSL (`integerScale`, `sharpSample`, `scalingSamplePixel`), and
  `scaling.test.ts` exercises the properties the shader is supposed to have:
  flat integer blocks, a ~1-output-pixel seam at the block boundary, exact
  edge columns/rows swept across fill scales in [1,2), 1:1 identity, and
  `s ≥ 1` when the canvas is smaller than the source. Same mirroring pattern as
  `resample.ts` ↔ `zmbc-core/src/resample.rs`. Mutation-verified: restoring the
  clamp-`base`-then-`fract` order fails exactly the edge tests. (The mirror also
  carried the subpixel-fringe tests that proved the shift had to become
  display-relative; they retired with the mode.)

- **`zmbc-encoder verify`: §6.35 Opus span audit (2026-08-09).** Per GOP,
  `gop_audio_samples` is checked against the R.8 floor span at that GOP's
  absolute start frame and reported as
  `[WARN] Opus span audit: N of M GOP(s) …`, with `--verbose` naming each GOP,
  its frame range, both counts, the signed delta and the verdict. Strictly
  additive and **non-fatal** — it never contributes to the audit failure set, so
  exit status and the `bit-rot-free` summary are unchanged: these files play
  correctly, so re-encoding merely clears the warning. This closes the gap where
  the invariant was enforced *only* inside the wasm decoder, with no way to find
  affected files from the CLI.

- **Permanent cross-language Rust/TS byte-parity fixtures for the
  thumbgrid resampler (2026-08-09, ).** `zmbc-core/tests/resample_parity.rs`
  + `zmbc-web-player-shared/src/resample-parity.test.ts` build identical
  deterministic LCG inputs and compare against committed Rust-derived
  goldens (`zmbc-core/tests/golden/resample-parity/`), so a future
  `powf`/`Math.pow` (libm/V8) divergence can't silently break the
  bit-identical browser/server grid claim. The Rust side runs in
  `cargo test --workspace` (CI); the TS side runs with the shared vitest
  suite. Regenerate goldens with `RESAMPLE_PARITY_WRITE=1 cargo test -p
  zmbc-core --test resample_parity` after an intentional two-sided
  change. Mutation-verified: breaking either side's transfer exponent
  fails that side's suite.

- **Thumbgrid resampling switched from nearest-neighbour to bilinear
  (2026-08-09, ).** A shared `zmbc-core/src/resample.rs::resample_bilinear`
  (separable two-pass bilinear, per-pixel normalized weights — solid colours
  stay byte-exact, clamped edge taps don't darken borders) replaces the four
  duplicated `downscale_nn` / `stretch_to_cell` copies in `zmbc-inspect`,
  `zmbc-encoder` (thumbgrid + report) and `zmbc-worker-sheet`. The browser
  generator (`thumbnail-grid.ts`) now bilinear-resamples each frame into its
  160×120 cell via `putImageData`, mirroring the filter in
  `zmbc-web-player-shared/src/resample.ts` — in-browser grids still
  pixel-match the server AVIF grids. NN dropped 3 of every 4 source pixels
  on a 4× shrink (moire, dropped scanline rows on fine detail); bilinear
  blends the two nearest pixels instead. Lanczos3 was the initial pick but
  its negative sinc lobes ring on hard demoscene pixel edges (halos on
  sprites/text at 160×120) at ~3× the compute — switched to the monotone
  2-tap tent pre-release, same day. The blend is gamma-correct
  (linear-light, IEC 61966-2-1): sRGB→linear decode before the passes and
  re-encode after (alpha stays linear), so high-contrast fine detail
  (dithering, text at Nyquist) averages to the true light value instead of
  under-shooting — a 50% checkerboard averages 188 vs 128, and on a real
  capture the switch shifts ~5 LSB mean / 73 LSB worst-case. Solid colours
  stay byte-exact (the sRGB round-trip is exact for all 256 inputs); the
  2px-stripe test now pins the ~188 linear average. Rust/TS u8 outputs
  verified byte-identical on a real capture plus worst-case synthetic
  patterns (the `powf`/`Math.pow` transfer functions agree to 1 ULP but
  never diverge after rounding). full-bleed 4:3 geometry and the
  64-cell cap are unchanged. Tests: 6 `zmbc-core` resample unit tests + TS
  `resample.test.ts` mirrors, updated `cell_stretch_*` / `card_poster_*`
  boundary assertions, all suites green.
- **`--report` Per-GOP table: Zoom column (2026-08-07, ).** The
  HTML report's Per-GOP detail table (and the terminal per-GOP summary)
  now surfaces the ENCODE-TIME integer-zoom decisions: "2× (640×400 →
  320×200)" per GOP when it was downscaled to the DOS base, "—" when it
  kept its source resolution. The notes are recorded at the GOP-seal
  sites in `streaming.rs` (the on-disk per-GOP dims alone can't
distinguish a zoomed GOP from a natively-smaller one, e.g. a 320×200
  input in a multi-res concat) and injected into the report context;
  reports built purely from a file (no encode-time vote) show "—".
  New e2e asserts `encode --report` carries the note for every downscaled
  GOP.
- **WASM encoder: per-GOP integer-zoom detection from ALL frames —
  probe pass removed (2026-08-07, parity):** the web encoder
  (`zmbc-encoder-wasm`) previously sampled ~5/6 of the stream at encode
  time (`detect_zoom_from_avi`) to pick one global zoom for the whole
  file — a frozen progress bar on large files, and a solid intro could
  starve the sample. It now mirrors the desktop encoder: ambiguous DOS
  resolutions (640×400, 640×480) are left at source resolution and each
  GOP is voted on from ALL of its frames at seal time
  (`seal_gop_zoom`), downscaling nearest-neighbour per GOP only when the
  content confirms the DOS base. The detector was consolidated into
  `crates/zmbc-avi/src/zoom.rs` as the single source of truth for both
  encoders (zmbc-core promoted to a regular dependency), with
  `FLAG_HAS_PER_GOP_VARIANTS` back-patched into the header when any GOP
  is downscaled. Progress is now a single per-GOP phase (no probe
  windows). 3 new wasm tests with deterministic 640×400 pal8 fixtures
  (scaled → downscaled + flag, native → unchanged + no flag, solid
  intro + scaled → downscaled).
- **Thumbgrid capped at 64 cells (2026-08-06):** both generators
  (`zmbc-encoder encode --thumbgrid`, `zmbc-inspect thumbgrid`) keep at
  most **64 cells** in the AVIF contact sheet — every GOP up to 64, else
  every Nth keyframe (stride = ceil(gop_count/64): 65–128 GOPs keep
  exactly “one of every two pictures”), always ending on the final GOP's
  keyframe. The web player derives the same stride from the manifest
  `gopCount` (`loadServerThumbgrid` exposes `gopStride` and aggregates
  per-cell frame counts; browse cards and the studio GOP picker map
  GOP↔cell through it), so the geometry stays implied — still no sidecar.
- **Thumbgrid `layout.json` dropped — fixed 8-column geometry, every GOP
  (2026-08-06):** both generators (`zmbc-encoder encode --thumbgrid`,
  `zmbc-inspect thumbgrid`) now emit only the AVIF contact sheet — always
  8 columns × N rows of 160×120 cells, **no cap** (`--thumbgrid-max-gops` /
  `--max-gops` / `--cols` / `--cell-w` / `--cell-h` removed), no
  `layout.json` sidecar. Consumers derive the grid shape from the `.zmbc`
  header `gop_count` (probed by catalog-sync into the catalog DB, carried
  in the manifest as `gopCount`/`frameCount`); `loadServerThumbgrid`
  (zmbc-web-player-shared) takes `{gopCount, frameCount}` and HEAD-probes
  the sheet — no sidecar fetch. presign relay, encode-farm report,
  catalog-sync (upload/delete/manifest), dev up.sh env knobs and the
  manifest schema updated; `serde` dropped from zmbc-encoder (report embeds
  the grid JSON via `serde_json` only).

- **First-deployment read-only site + Cloudflare Pages CI:** the deploy
  workflow (`.github/workflows/deploy-web-platform.yml`) is re-enabled and
  now builds the public site with `ZMBC_DISABLE_UPLOAD=1` and
  `ZMBC_DISABLE_STUDIO=1` — the catalog is viewing-only, and the mock
  SceneID auth stays dormant (it only activates on localhost or
  `VITE_MOCK_AUTH=true`). Catalog editing happens only through the local
  catalog-admin webapp (lowres-platform repo), which owns the S3
  credentials.

- **`--force-rgb888` encode flag:** force 24-bit RGB888 for the whole
  encode regardless of the source's native format — every frame is
  converted on the ffmpeg pipe (native ZMBV sources fall back to ffmpeg
  for the conversion), the header declares RGB888, and per-GOP PAL8
  auto-detection is disabled so no GOP is re-palettised behind the flag's
  back. Useful for comparing compressed sizes across pixel formats —
  measured on real captures: rgb565→rgb888 costs ~4–7 %, pal8→rgb888
  costs ~4–55 % depending on content (see `FORCE_RGB888.md`).
- **FLAC intermediate skipped for Opus targets (commit `26771fd`,
  2026-08-06):** extraction slices the source PCM once per video frame and
  keeps **raw interleaved s16le PCM slices** when the target codec is Opus
  (per-frame FLAC streams for FLAC targets, unchanged) — the old path
  encoded per-frame FLAC only to decode it back during the GOP splice, a
  pure encode+decode round trip that bought nothing. `audio.rs` gains
  `extract_per_frame_audio` / `slices_from_pcm` / `pcm_slices_from_pcm`
  (codec-aware dispatch); `native_avi.rs` `native_audio_slices` and the
  `--from-zmbc` path pass the target codec through. Invariant "Opus target ⇒
  PCM slices" is derived from `audio_codec` by every consumer
  (`splice_gop_atomic_audio`).
- **Batch progress bar for multi-output runs (commit `5c5617d`,
  2026-08-06):** when a run produces several independent outputs
  (`--no-concat` with N inputs, or auto mode with N detected units), a
  `[1/N] name` bar is drawn above each file spinner (hidden when not a
  tty). `pack.rs` `run_encode_no_concat`/`run_encode_auto_groups` wrap each
  unit in result handling that clears the bar (`b.finish()`) when a unit
  aborts, and `BatchProgress` drops its now-unused `#[allow(dead_code)]`.
  `scripts/zmbc-encode.sh` mirrors it (precomputed `TOTAL_JOBS`,
  `wait_a_job()`, `render_progress()`; `--no-progress` disables).
- **Shared Opus packet-table handling in `zmbc-core` (commits `52e95a5` +
  `109de8f`, 2026-08-06):** the two shipping decoders duplicated the §6.35
  packet-table validation and `pre_skip` trim arithmetic — exactly where
  format bugs have lived (per-packet `pre_skip` drop; the two sides
  disagreeing about which framerate sizes a GOP). New
  `zmbc-core/src/opus.rs` owns `split_opus_packets` (count/overrun/
  under-read/zero-length checks), `opus_trim`, `gop_sample_span` (R.8 span
  at a GOP's **absolute** start frame) and `check_gop_sample_count`; both
  decoders keep only their codec loop and output layout (planar f32
  browser vs interleaved i16 desktop). `seekable.rs` drops the now-unused
  `gop_pcm_offsets`. The `zmbc-encoder` e2e oracle deliberately keeps its
  own independent copy — shared code cannot disagree with itself
  (OPUS-REVIEW R3). 10 new `zmbc-core` unit tests.
- **Planar PCM off the main thread + audio prefetch above the pixel
  ceiling (commit `8b0046c`, 2026-08-06, ):** the wasm decoder
  now emits **planar f32** (channel 0 in full, then channel 1) instead of
  interleaved, so each channel is one contiguous run that
  `AudioBuffer.copyToChannel` takes as a memcpy — `scheduleGop` no longer
  de-interleaves ~1.9M samples in a JS double loop on the main thread at
  the moment audio must start (a direct `lateBy` contributor); GOPs that
  will be dropped skip it entirely. Audio decode-ahead is now bounded
  independently of the decoded-RGBA pixel ceiling, so a long GOP's audio
  is still prefetched even when its RGBA exceeds
  `DECODED_LOOKAHEAD_MAX_BYTES`. Retires the dead `pcm` option on
  `AudioPlayer.play()` and the unreachable `dec.audioPcm` ternary
  (OPUS-REVIEW C2).
- **One `GopAudio` value replaces three parallel field families (commit
  `3904b6c`, 2026-08-06, OPUS-REVIEW R2a):** the audio tuple (bytes,
  isPcm, sampleRate, channels, startFrame) previously lived as loose
  fields in three parallel families plus the worker's mirror, hand-copied
  at 14 sites (~70 assignments) — a partial copy (sampleRate set, channels
  forgotten) was silent and not expressible as a type error, and both
  OPUS.md audio-gap bugs (F1, F3) were state-desync bugs of exactly that
  shape. `GopAudio` is now one exported immutable value: 15 tuple fields →
  3, 14 clustered-assignment sites → 2 (the two object literals where the
  tuple is built).
- **Shared `AudioTimeline` extracted from both player views (commit
  `8a6fdec`, 2026-08-06, OPUS-REVIEW R1):** watch.ts and simple-player.ts
  duplicated the whole audio-playback layer — 8 methods byte-identical,
  18 of 20 shared method names >55% similar, 335 lines — so every audio
  fix landed twice. `zmbc-web-player-shared/src/audio-timeline.ts` now
  owns the Web Audio timeline, the pending-PCM queue, the startup audio
  gate and the hidden-tab keep-alive.
- **Native ZMBV+PCM AVI input — no ffmpeg for DOSBox captures:**
  `encode --from-video` now demuxes ZMBV-encoded AVIs (`zmbc-avi`
  `AviReader`) and decodes frames (`zmbv-decoder`) entirely in-process:
  probe (real stream pixel format from the first keyframe, not the often
  wrong BITMAPINFO), content-based zoom detection (native RGBA sample),
  per-frame FLAC audio slicing straight from the `01wb` PCM chunks, and
  the streaming frame reader all run in Rust with **zero ffmpeg
  spawns** — verified byte-identical output to the ffmpeg path on
  Xrgb8888 (with/without PCM audio) and pal8 captures. Pal8 sources use
  the stream's own 768-byte palette (no palettegen/luma-sort remap);
  DOSBox "screen unchanged" empty chunks are skipped like ffmpeg's
  demuxer. Non-ZMBV containers keep the ffmpeg pipe unchanged; inputs
  needing palette conversion (force-pal8, heterogeneous variants concat)
  fall back to ffmpeg per input. New `native_avi.rs` module + unit tests
  (synthetic ZMBV AVI builder); `zmbc-avi` gains `next_chunk_skip()` for
  header-only probe passes. Touched: `zmbc-encoder` (streaming,
  audio, native_avi), `zmbc-avi`.
- **ZIDX index moved to the start of the file (§E.7) + per-GOP frame
  counts as one byte:** the `"ZIDX"` chunk now always sits immediately
  after the `"ZMBC"` header chunk (no header flag selects the
  placement — the at-start layout is the only format), so a reader can
  fetch header + index in one read. Content is `u32 entry_count` +
  `M × 5` bytes (`u32 size | u8 frame_count`, no sentinel); GOPs are
  capped at 255 frames and the encoder's default keyframe interval is
  now 255. The header also gains a u24 `gop_count` (cross-checked
  against the index's entry count to detect stale indexes). Encoders
  reserve the fixed-size chunk at encode time and rewrite it in place at
  finalize (a CRC mismatch means the index is bogus — readers fall back
  to sequential scanning). The rewrite is **exact-size — no zero
  padding in or after the ZIDX chunk**: when the reservation exceeds
  the actual index, the encoder compacts the GOP stream forward and
  truncates the file, so the first GOP chunk always starts immediately
  at the ZIDX chunk's end. Readers compute the GOP stream end from the Σ
  of entry sizes, so the `"META"` chunk is now **appended after the
  GOPs**. Touched: `zmbc-core` (footer/seekable/reader), desktop + wasm
  encoders, wasm decoder, TS streaming decoder, `verify`, `validate`,
  `tags`, `gop-stats`, FORMAT.md.
- **GOP audio payloads stored raw — no zlib/zstd wrapper
  (`FLAG_AUDIO_PAYLOAD_RAW`):** `gop_audio_payload` no longer wraps the
  FLAC/Opus stream in a second zlib/zstd container (it bought ≤1% on
  already-entropy-coded audio at the cost of a decompress pass per GOP).
  Modern encoders (wasm + desktop + `--from-zmbc` re-encode) write the
  raw FLAC stream / raw §6.35 Opus packets and set header flag bit6
  (`0x40`); readers sniff the payload magic (`28 B5 2F FD` zstd / `78 xx`
  zlib) and only decompress legacy files (bit6 clear), so old files play
  unchanged. `zmbc_core::decompress_audio` centralizes the flag-aware
  decode across the wasm decoder, desktop player, `pack.rs` and
  `verify.rs`. FORMAT.md updated (flag table, GOP field docs, Opus
  section, E2 bit map). ~1% size cost only for the rare `Pcm` codec case;
  decode CPU reduced.

- **Stable video id in the URL (commit `3c55768`, 2026-08-05):**
  catalog manifest entries gain a persisted `id` (title-slug + 4-hex
  FNV-1a hash, e.g. `astral-blur-d6fe`) so links survive file renames
  and re-encodes — routing is no longer URL-as-identity. The watch and
  studio routes accept `#/watch?id=...` / `#/studio?id=...`, resolving
  through the (memoized) manifest with `?url=` kept as a fallback;
  browse cards, featured slides and the studio edit button navigate by
  id. The slug+hash algorithm is byte-identical in the TS frontend and
  the three Python manifest writers (`zmbc-s3-presign`, `zmbc-encode-farm`,
  `catalog-sync`), so legacy manifests without ids resolve to the same
  ids the backends assign — old links keep working. `manifest.schema.json`
  documents the field. +9 platform tests incl. id preservation.

- **WebGL renderer fixes (commit `288b857`, 2026-08-05):** two fixes
  that made the scaling modes crash or overflow. **(1) Shader varying
  mismatch:** the `direct` scaling variant paired `NEAREST_VERTEX`
  (varying `v_tex`) with the scaling fragment shaders (reading `v_uv`),
  so every scaling program failed GLSL interface matching and
  `new Renderer()` threw `"FRAGMENT varying v_uv does not match any
  VERTEX varying"` — crashing the watch and simple players on load in
  every browser. The varying is renamed `v_uv` (unifying all vertex
  shaders); a new `shaders.test.ts` statically checks every VS/FS
  pairing the renderer compiles declares matching varyings. **(2)
  Viewport overflow feedback loop:** the fill scaling modes
  (`two-pass`/`subpixel`) sized the canvas to `parent.clientHeight`,
  but the flex parent's height was content-driven by the canvas
  itself — a loop that grew the canvas past the window, pushed the
  transport controls off-screen, and made the two fill modes disagree.
  `_fitSize` now caps `maxW`/`maxH` at the window size, and the player
  pages get a definite `100vh` column (`style.css` `.watch`,
  `simple-player.css` `#app.simple-player`) with `min-height: 0`
  viewports so the fit converges and controls stay visible. +1 window-cap
  renderer test.

- **Sample-accurate Opus decode — `pre_skip` + per-frame carve
  (commit `1c4e80b`, 2026-08-05, branch `feat/wasm-direct-opus`):**
  the raw §6.35 Opus-packet decoders (wasm + desktop + e2e mirror) now
  accumulate the decoded packet stream, drop the encoder lookahead
  (`pre_skip`) **once** from the stream head, then carve each frame's
  exact R.8 sample count advancing by each packet's decoded length. The
  previous per-packet trim was misaligned by Opus's stream delay and
  left periodic silent holes at frame boundaries. `opus-decoder` 0.1.1
  is vendored under `vendor/opus-decoder` (`[patch.crates-io]`) with a
  CELT collapse-mask block clamp to 8 (libopus `IMIN(b, 8)`) fixing an
  overflow panic in debug builds on transient-heavy packets. Legacy
  per-GOP Ogg Opus files still decode via the retained
  `decode_ogg_opus_pcm` fallback. Tests: bit-exact round-trip,
  no-padding-hole  alignment, trailing short-packet carve, no-panic
  regression; e2e Opus pipeline RMS ratio 0.9992 vs source.

- **`zmbc-encoder encode --from-zmbc` re-encode fixes (2026-08-05):** the
  `.zmbc → .zmbc` re-encode path now branches audio decode on the source
  codec: **Opus** files decode via the accumulated `pre_skip` + per-frame
  carve model for raw §6.35 packets, with a legacy per-GOP Ogg Opus
  fallback (previously every file was decoded as FLAC, so Opus-audio files
  failed). It also honors **per-GOP pixel formats** and
  per-GOP dimensions instead of decoding every GOP with the header's
  format, so mixed-format and PAL8 files re-encode correctly. Unblocks
  `.zmbc → .zmbc` re-compression for the lowres-platform catalog-sync
  service. Verified: FLAC→Opus and Opus→Opus re-encodes pass
  `zmbc-inspect validate`; encoder test suite green.

- **Catalog manifest memoized per page load (2026-08-05):** `loadManifest`
  caches the in-flight fetch keyed by the resolved manifest URL, so the
  watch page's back-to-back calls (`_loadSidecar` + `_loadServerThumbgrid`)
  and browse→watch navigation share ONE catalog fetch per page. Failures
  are deliberately not cached, so a transient network error retries (the
  browse offline page's Retry button still re-runs `loadManifest`).
  **Operational note:** the manifest is cached for the page lifetime —
  catalog edits (new uploads, visibility/thumbnail changes, removals) only
  appear after a full page reload, not on route changes within the same
  page session. +3 tests (sequential memoization, concurrent dedup,
  failure retry).

- **Web-player viewport scaling modes (commit `1c4e80b`, 2026-08-05):**
  the player (watch page + simple player) offers three
  fill-the-viewport scaling modes, persisted in user preferences:
  **Padding (crisp)** (integer-scaled, letterboxed — previous
  behaviour), **Integer + Smooth** (integer nearest pass then bilinear
  blend to fill the viewport), and **Subpixel Grid AA (Sharp
  Bilinear)** (integer grid with R/B channels sampling ⅓ texel either
  side of green, ClearType-style). Both selectors share
  `SCALING_MODES` / `scalingModeLabel`.

- **Deferred backward-seek optimization — per-GOP frame counts in the
  footer index** (2026-08-02): the `"ZIDX"` footer index entries grow
  from 4 to 8 bytes (`u32 keyframe_block_size | u16 frame_count | u16
  reserved`), gated by new header flag bit 1 `FLAG_INDEX_FRAME_COUNTS`.
  Each entry now carries its GOP's frame count, so readers can map any
  target frame to its containing GOP via cumulative prefix sums instead
  of decoding GOPs linearly from block 0 (a far seek into a long file no
  longer replays every GOP since the start).
  - **Wire format**: `zmbc-core` `IndexEntry` gains `frame_count`;
    `ZmbcIndex::parse_from_end` reads 8-byte or legacy 4-byte entries
    per the header flag; new accessors `frame_count_at`,
    `gop_start_frame`, and an exact cumulative-count
    `nearest_prior_keyframe`. Legacy 4-byte files still parse
    (uniform GOP-size fallback).
  - **Encoders**: `zmbc-encoder` (`pack` / streaming) and
    `zmbc-encoder-wasm` set the flag and write 8-byte entries with each
    GOP's real frame count.
  - **Decoders**: `zmbc-decoder-wasm` parses with the flag and exposes
    `frame_count` in `footer_index` / `parse_index_entries`;
    `zmbc-inspect` and `zmbc-worker-sheet` validate both entry strides.
  - **Web player**: `ZmbcRemoteFile` parses 8-byte ZIDX/flat entries via
    the flags byte (also fixing a chunked-format flags-byte offset bug
    that read the reserved region and relied on the tail-scan fallback),
    and `Decoder.decodeFrameStreaming` jumps straight to the target's
    GOP on backward / far-forward seeks — no full linear decode from
    block 0.
  - **Tests**: dual-stride core footer tests + legacy compat; 9 new TS
    unit tests for frame-count mapping and the seek jump; full cargo,
    TS unit, and Playwright suites green.

- **§6.32 `--loose-concat` / `--multi-res` + per-GOP dimension
  plumbing** (commit `4134ed2`, 2026-07-19, on
  `feature/streaming-gop-decoder` → merged to `main`): Multi-input
  `pack --from-video a b …` concat gains two opt-in flags plus the
  per-GOP dimension wiring needed to make mid-stream resolution
  switches decode correctly end-to-end. Closes ROADMAP §6.32 and
  (the "flag if zmbc file contains multiple videos with
  different settings" item).
  - **`--loose-concat`** — relaxes `validate_concat_inputs`' strict
    equality check. With the flag, mismatched inputs are accepted and
    every subsequent input is re-encoded to the first input's spec
    (pix_fmt forced, resolution nearest-neighbour-scaled, framerate
    coerced via ffmpeg `-r`, audio resampled). One stderr warning
    names the coerced fields (LOSSY: frame drops/dups, audio
    resampling, scale artefacts). Without the flag, strict mode is
    unchanged (hard-reject on any mismatch).
  - **`--multi-res`** — keeps each input's native resolution in its
    own GOP. The 40-byte header stores `max(widths)/max(heights)`
    across all inputs; each GOP block carries its own
    `gop_width`/`gop_height` (§6.34). The player sizes its decoder
    and texture upload from the per-GOP dimensions, so resolution
    switches mid-stream decode correctly. Can combine with
    `--loose-concat` (keep native resolutions while normalizing pix_fmt
    / framerate / audio).
  - **Encoder (`streaming.rs`)** — `per_input_dims` +
    `per_input_scale` vectors drive per-input `detect_zoom` +
    `clip_to_block_aligned`. Worker channel now carries
    `(seq, gop_width, gop_height, frames, audio)` so each GOP block is
    stamped with its own dimensions. Multi-res flushes the pending GOP
    at each input boundary so input N+1 starts a fresh keyframe.
    `spawn_ffmpeg_video_pipe` accepts a `target_framerate` for
    per-input `-r num/den` coercion.
  - **`verify` subcommand decoder split** — `frame_decoder` is reused
    across all GOPs (stateful per-GOP); each GOP
    block gets a fresh `ZmbzDecoder` sized to its own
    `gop_width/gop_height`. Fixes a false-FAIL on multi-res files
    where the old code compared GOP decode output against
    `header.width*height*4`. `run_info_basic` drops the misleading
    `frame_count` vs footer-index warning (index is per-GOP, not
    per-frame).
  - **Player (`zmbc-player`)** — `PlayerApp::new` sizes the decoder +
    initial texture from the FIRST container block's dimensions, not
    the header (multi-res: header is the max; first GOP may be
    smaller). `loop_wrap` extracted from `update()` into a testable
    method that uses per-GOP dimensions and dispatches GOP vs Frame
    correctly.
  - **Scripts + tests** — `scripts/zmbc-concat.sh` +
    `scripts/_zmbc-concat-lib.sh` (FFprobe-based sub-batcher);
    `tests/zmbc-concat_{grouping,print_help}.bats` (pin the
    pure helpers with an ffprobe stub);
    `zmbc-core/tests/multi_resolution_gop_round_trip.rs` (synthetic
    8×8 + 16×16 GOP round-trip);
    `zmbc-encoder/tests/e2e_concat_multi_input.rs` (happy-path
    frame-sum, framerate + pix_fmt rejects, `--loose-concat` rescale,
    `--multi-res` per-input dims, `--multi-res + --loose-concat`
    combo, streaming-decoder byte-parity across the concat GOP
    boundary);
    `zmbc-player/src/tests.rs` (per-GOP-dimension coverage for
    upload, loop_wrap, advance, retreat/seek, gop_cache kick-decode).
  Validation: `cargo build --workspace --all-targets` ✓, `cargo
  clippy --workspace --all-targets -- -D warnings` ✓, `cargo fmt
  --all -- --check` ✓, `cargo test --workspace` ✓. bats/shellcheck
  run in CI.

- **Opus `verify` subcommand fix** — `zmbc-encoder
  src/main.rs::run_verify_with_writer`'s `audio_ok` branch now
  branches on `header.audio_codec`. Pre-the check
  `b"fLaC" && len >= 42` was hardcoded, so every GOP of every
  Opus-encoded `.zmbc` (including `avi-zmbc/stuff-concat-opus160.zmbc`)
  surfaced as "audio decode (FLAC magic / size) failed" in `verify
  -i`, even though the on-disk bytes were bit-rot-free. Codec-aware
  match arm:
  - `AudioCodec::Flac` — keep the existing `b"fLaC" && len >= 42`
    (fast stream-magic check).
  - `AudioCodec::Opus | AudioCodec::Pcm` — non-empty decompressed
    payload (Opus packets have no continuous stream-magic like FLAC;
    PCM is raw samples). The GOP-level CRC + compression-decompress
    step already cover encoded-byte integrity above this sanity check;
    full FLAC sample decode stays locked to the
    `flac_audio_pipeline_round_trip` integration test so we don't
    repeat that work here.
  - `AudioCodec::None` — fail loudly on a non-empty payload
    (header/payload contract violation).
  Per-block failure-reason string is codec-aware too, so the [FAIL]
  line names the actual codec rather than mislabelling Opus/Pcm as
  FLAC. New e2e regression fence
  `zmbc-encoder/tests/e2e_verify_opus_codec.rs` encodes via
  `pack --audio-codec opus --opus-bitrate 96`, then asserts
  `verify -i` exits 0, no `[FAIL]` block, the "bit-rot-free" summary
  line, and that the stale "FLAC magic" string never leaks into an
  Opus-context output. End-to-end verified againstthe canonical artifact via `bash scripts/zmbc-concat.sh --opus-bitrate
  160`: `avi-zmbc/stuff-concat-opus160.zmbc` (48 MB, 15 GOPs, 3838
  frames) passes `verify -i` with `OK: 15/15 blocks clean; 3838
  frames walked; .zmbc file is bit-rot-free`. Full sweep on the 18
  opus `.zmbc` fixtures in `avi-zmbc (Copy)/` confirms 18/18 pass.
  Commit `f5307cba` on `feature/streaming-gop-decoder`.

- **2-frame `frame_count` delta on opus concat — root cause
  confirmed, fix deferred to ** — end-to-end pack of
  `avi-repack/stuff_001.mkv` (1469 frames per ffprobe
  `nb_read_packets`) + `avi-repack/stuff_003.mkv` (2367 frames)
  yielded `avi-zmbc/stuff-concat-opus160.zmbc` with
  `header.frame_count=3838`. Sum of inputs' `nb_read_packets` =
  3836. Two frames unaccounted for. Root cause: the streaming
  encoder does two independent frame counts (audio via
  `extract_per_frame_flac`, video via the rawvideo pipe). ffmpeg's
  rawvideo pipe is invoked WITHOUT `-vsync 0` /
  `-fps_mode passthrough`, so ffmpeg's default CFR duplicates the
  last video frame whenever the MKV container's duration field
  slightly exceeds the video track's last-decoded-PTS (a common
  chunked-muxed-audio artifact). Per-input = 1 extra frame × 2
  inputs = +2. The audio-extraction pipe doesn't see this because
  it demuxes audio packets, not video frames; `audio_slices.len()
  = 3836` matches the per-input `nb_read_packets` sum exactly.
  The last 2 frames get written with empty audio via the
  `gop_audio.push(audio_slices.get(abs_frame).cloned().unwrap_or_default())`
  silent fallback at `streaming.rs:533`, and the codec-aware
  `audio_ok` branch in `run_verify_with_writer` (closed in )
  accepts them as valid empty Opus. ~24-48ms audio gap at the
  concat boundary on playback; metadata `frame_count` ≠
  `sum(nb_read_packets)` is a downstream-tool hazard for
  seek-table sizing / duration reporting. Recommended fix
  deferred to (out of scope for the investigation
  closure): pass `-vsync 0` / `-fps_mode passthrough` to
  `spawn_ffmpeg_video_pipe` in `zmbc-encoder/src/streaming.rs:760`
  AND flush trailing `gop_frames` as a sealed GOP at input
  boundaries so input N+1's first frame is a fresh keyframe
  instead of a delta (a separate input-boundary bug surfaced
  during the same audit; co-tracked).

- **`scripts/zmbc-concat.sh` + `scripts/_zmbc-concat-lib.sh` helper
  shipped** — bash wrapper around the streaming multi-input concatenation
  path (`--from-video a b …`). Pure helpers (`spec_key`, `probe_spec`,
  `output_name`) live in `_zmbc-concat-lib.sh` and are shared with
  `tests/zmbc-concat_grouping.bats` so the bats tests pin the
  real orchestrator, not a copy-paste duplicate. CLI surface:
  `--families <list>`, `--mode zlib`, `--opus-bitrate N`,
  `--no-verify`, `--dry-run` (probe + plan only, no encoding).
  Outputs land in `avi-zmbc/<family>-concat[-<spec>][-opusN].zmbc`
  and are picked up automatically by `scripts/zmbc-encode.sh verify`.
  Across today's four target families, `stuff_001 + stuff_003` is
  the only ≥2 sub-batch that joins (bgr0/640x400/23549/336/opus/48k/2ch);
  the other three families have only singletons under the strict
  `validate_concat_inputs` equality spec, and are skipped with
  per-family diagnostics. Verify failures are surfaced (FAIL tail
  + nonzero exit). OS-portable help printer via `sed '$d'`.

- **Streaming GOP video decoder** — `GopStreamDecoder` in
  `zmbc-core::decode` exposes `::new(...) + try_next()` yielding frames
  one at a time without buffering the entire GOP. Peak decode memory
  drops from `K × framebuffer` (~256 MB at 640×480) to a per-call peak
  that varies by pixel format: `5×` source-framebuffer for pal8
  (worst case), `3×` for packed RGB555/565, `~2.3×`/`~3×` for RGB888
  planar (delta/keyframe transient), `2×`/`~2.75×` for XRGB8888 planar
  (delta/keyframe transient). At 640×480 this is ~1.5–3.4 MB across
  formats. `decode_gop_atomic` refactored to route through
  `GopStreamDecoder` internally; the legacy `decode_frame` /
  `decode_range` wasm exports get the streaming path transitively.
  All 9 direct call sites updated (`zmbc-decoder-wasm` ×3, `zmbc-player` ×3,
  `zmbc-inspect` ×2, `zmbc-core/benches` ×1). Player seek/retreat
  hardened with an explicit out-of-range error in
  `zmbc-player/src/app.rs` (`PlayerApp::retreat` + `PlayerApp::seek_to`)
  when a GOP slot lookup misses (previously silently no-op'd).
  Byte-equality parity with `decode_gop_atomic` regression-fenced by a
  **6-fixture parity matrix** in `zmbc-core/src/decode.rs::tests`:
  - `gop_stream_decoder_byte_parity_against_decode_gop_atomic`
    (RGB565 packed baseline)
  - `gop_stream_decoder_byte_parity_pal8_palette_update_in_mid_delta`
    (pal8 HAS_PALETTE branch)
  - `gop_stream_decoder_byte_parity_xrgb8888_planar_sub_filter`
    (XRGB8888 planar + Sub-filter reversal)
  - `gop_stream_decoder_byte_parity_rgb555_packed_format`
    (RGB555 packed 15-bpp)
  - `gop_stream_decoder_byte_parity_skip_frame_mid_gop`
    (§6.15 `INNER_FLAG_SKIP_FRAME` no-op short-circuit)
  - `gop_stream_decoder_byte_parity_rgb888_planar_no_sub_filter`
    (RGB888 planar on a clean body buffer — no sub-filter reversal)
  Plus the peak-per-format formula regression fence
  `gop_stream_decoder_peak_per_format_is_documented` that pins
  `(bppb + 4) / bppb` for the delta steady state and the per-format
  keyframe transient multipliers documented in the
  `## Peak-memory accounting` section on
  `zmbc-core::decode::GopStreamDecoder`.  The combined matrix landed
  across commits `5fe5987` + `7181c6b` + `6308d5b` + `33cfa98` (6
  byte-parity fixtures) + `518774d` (peak-per-format formula).
  **Audit-followup closure (2026-07-18, branch `feature/streaming-gop-decoder`):**
  Extended the regression matrix by a 6-commit follow-up chain
  (`5a333a1` + `b95f983` + `9952489` + `f962145` + `2f11ced` +
  `e339b53`). Adds `gop_stream_decoder_byte_parity_motion_vector_and_raw_block_fallbacks`
  + `gop_stream_decoder_byte_parity_multi_gop_sequential_decoder_state`
  + 3 error-path pins (`_gop_inner_byte_range_invalid` +
  `_trailing_bytes_corruption` + `_reserved_opcode_0x04`) +
  `gop_stream_decoder_byte_parity_xrgb8888_planar_no_sub_filter`
  + 2 e2e tests gated by `ffmpeg_available()` /
  `ffprobe_available()` (`e2e_streaming_decoder_byte_parity_for_matrix`
  — 22-fixture byte-equality sweep against `decode_gop_atomic`,
  runtime 58.44 s; `e2e_concat_streaming_decoder_byte_parity_across_gop_boundary`
  — byte-equality across the input-N→input-N+1 GOP transition
  zone in the concat flow, runtime 0.80 s). **Final state: 16
  `gop_stream_decoder_*` unit tests + 2 e2e streaming-decoder
  byte-parity tests = 18 GopStreamDecoder regression fences
  landed in .** Branch pushed to
  `origin/feature/streaming-gop-decoder` (`e339b53`).
- **ARCHITECTURE.md §4.1 docs sweep** (`09ff5b1`) — wrapped the
  pre-`W×H×4×K` GOP-cache bulk-decode formula under a new
  "Bulk-decode (legacy) path formula" label (preserved as worst-case
  pre-flight budget) and split the `K=250 halves peak memory`
  insight into two blockquotes (legacy + modern streaming). Added a
  new "Streaming decoder (modern path — default since )"
  subsection with the post-per-format peak-memory table (pal8
  5×/5×, RGB555/565 3×/3×, RGB888 ~2.3×/~3×, XRGB8888 2×/~2.75× for
  delta / keyframe transient). Three broken `` / `§6.35`
  Markdown anchor links (both sections are now `[current]:` list
  items in the Recently Landed audit trail, not `###` headings)
  replaced with plain-text `ROADMAP.md §X (Recently Landed entry)`
  references.
- **knowledge.md mirror** (`41c402f`) — the agent-context file's
  "Recently-landed / open-work summary" section now carries the full
  entry (peak-memory table + 9-call-site breakdown + 7 regression
  tests + bug-catch note + docs-sweep reference) so agent context
  stays consistent with ROADMAP/CHANGELOG.
- **Opus audio codec** (`5aa74d5`) — `--audio-codec opus --opus-bitrate N`
  on `pack` (default remains FLAC); `AudioCodec::Opus` in the header;
  decode support in the desktop and web players.
- **Per-GOP dimensions** (`9a772b2`) — GOPBlock lead-in grew 27 → 32 bytes:
  `gop_width` / `gop_height` (`u16 LE`) + `gop_par` (`u8`, `0xFF` = inherit
  from header). A single `.zmbc` can now carry mid-stream resolution /
  PAR switches (§6.34); groundwork for encode-time concatenation of
  multi-file captures (§6.32).
- **Compression-level flags** (`a9b3731`) — `--zlib-level` / `--zstd-level`
  plumbed through every encode path (previously ignored); fixed dead
  encoder in `encode_one_gop`.
- **Batch-encode script upgrades** — `scripts/zmbc-encode.sh` runs jobs in
  parallel (`$(nproc)`), `--kfN` GOP-size variants (64/128/256), `--opus`
  variants, per-GOP audio size breakdown in reports.
- **`VERSIONING.md`** — formal versioning policy document defining SemVer 2.0
  usage, crate vs. wire-format version independence, workspace lockstep
  releasing, and pre-1.0 milestone track.
- **`CHANGELOG.md`** — this file.
- **`SECURITY.md`** — vulnerability disclosure policy.
- **`CONTRIBUTING.md` / `CODE_OF_CONDUCT.md`** — contributor guidelines.
- **`LICENSE-MIT` / `LICENSE-APACHE`** — dual-licensing (MIT / Apache 2.0).
- **`docs/ARCHITECTURE.md`** — Mermaid-diagram-based architecture document
  (crate graph, container layout, encode/decode/inspect pipelines, build flow).
- **§6.20** — Project license files.
- **§6.21** — `CONTRIBUTING.md` + `CODE_OF_CONDUCT.md`.
- **§6.22** — `CHANGELOG.md` + `VERSIONING.md`.
- **§6.23** — `.gitattributes` + `SECURITY.md`.
- **§6.24** — `cargo-audit` + `cargo-deny` steps in CI workflow.
- **§6.28** — README polish (license, contributing, security sections, MSRV +
  OpenSSF badges, early-dev warning banner).
- **§6.29** — `rust-version = "1.97.0"` added to all 5 workspace crates.
- **Native DOSBox AVI (ZMBV + PCM) decode — no ffmpeg for these inputs
  (commits `87e5917` + `26771fd`, 2026-08-06, ):** `encode
  --from-video` on a ZMBV AVI demuxes with the new shared `zmbc-avi`
  RIFF/AVI reader and decodes with `zmbv-decoder` entirely in-process — no
  ffmpeg/ffprobe subprocess, no lossy rawvideo round trip. Probe, frame
  reader, per-frame audio slices and zoom sampling live in `native_avi.rs`;
  non-ZMBV inputs (h264/mkv/mp4…, non-16-bit PCM, non-AVI) keep the ffmpeg
  path unchanged. Real-world pal8 ZMBV-in-AVI fixture
  (`pal8_zmbv_native_fixture.avi`) in the lossless round-trip e2e + 12
  unit tests.
- **DoD gap 2 — native AVI unit fixtures for 15/16-bpp streams
  (2026-08-07):** the `native_avi.rs` test builder now emits ZMBV
  keyframes at any fmt byte (shared `zlib_compress` helper, raw-pixels
  payload for non-pal8) and the AVI strf `biBitCount` is a builder
  parameter. New unit tests cover rgb555/rgb565 through `probe_native`
  (including the DOSBox-realistic wrong 32-bpp BITMAPINFO override, where
  the real format is learned from the first keyframe), `read_frames_native`
  (2-byte-per-pixel raw frames, LE word spot-checks),
  `native_rgba_sample` (5-5-5 / 5-6-5 channel-expansion spot-checks) and
  `nearest_neighbor_resize_raw` at 2 bytes/pixel.
- **Web-player streaming reads batched into ≥1 MiB aligned chunks with an LRU
  chunk cache (commit `513f875`, 2026-08-07):** `ZmbcRemoteFile.open()` now
  issues ONE initial Range request that covers the header, the §E.7 at-start
  index and the first GOP blocks (previously four small reads); the same
  response doubles as the Range-support probe and reports the total file size
  via Content-Range. Every block read goes through whole aligned chunks of at
  least 1 MiB served by a byte-bounded LRU chunk cache, so reads inside an
  already-fetched chunk cost no request and concurrent readers share one
  in-flight fetch. New `decoder-remote.test.ts` (8 tests) covers request
  counts, exact slices, chunk-boundary assembly and the whole-file-200
  refusal.
### Changed

- **The local-stack launcher moved to `scripts/dev/up.sh`, next to
  `setup.sh` (2026-08-16).** `up.sh` and `.env.example` moved off the repo
  root into `scripts/dev/`, pairing the "run the stack" script with the
  "build everything" one. The env template is now
  `scripts/dev/.env.example` → copied to `scripts/dev/.env` (gitignored);
  `ENV_FILE` still overrides the location. **Fixed en route:** the script
  computed `PROJECT_ROOT` as `$(dirname "$0")/../../..` — a leftover from
  when it lived at `backend/deploy/dev/up.sh` — so from the repo root it
  resolved three levels *above* the checkout and every `cd
  "$PROJECT_ROOT/…"` plus the `.env` lookup targeted the wrong tree. It now
  derives `SCRIPT_DIR` from its own location, hops `../..` to the root, and
  **asserts `Cargo.toml` is there**, failing with an explicit "this script
  moved" message instead of silently operating outside the repository.

- **Legacy FLAC audio restored in the streaming web player (2026-08-11).**
  Since the `e9c72d2f` audio-prefetch rewrite, `_openStream` published a
  block's audio only through `_notifyAudioReady` — which forwards direct
  PCM (Opus) exclusively — so `decoder.lastAudio` stayed null for FLAC
  files and the players' compressed-audio branch (`audio.play()` →
  browser `decodeAudioData`) never fired: FLAC audio was completely
  silent and the AudioContext was never created. `_openStream` now also
  publishes `_lastAudio` from the `openGopStream` response (Opus
  unchanged), and `AudioTimeline.currentGopAudioAvailable()` treats
  non-empty compressed audio as available so the startup gate opens for
  FLAC instead of timing out after 4 s. `upload-transcode-progress.spec.ts`
  aligned with the no-probe encoder contract (`63a2be8` removed the
  ~5/6-stream probe pass): immediate 1% pre-work tick + per-GOP ticks;
  the spec now drives a 2048-frame AVI (8 GOPs) and asserts ≥ 9 ticks.

- **PERF.md §7 scrub-latency TODO closed — backward-scrub-within-a-GOP
  latency measured in a real browser (2026-08-11).** The design doc's
  "~quarter second" estimate is essentially right. New live e2e
  `tests/backward-scrub-latency.spec.ts` (800×600 fixture) times paused
  scrubber moves in-page (`performance.now()` from the `input` dispatch to
  the `#info` update — the harness's `Date.now()`+`getByText` polling
  added ~0.4 s of infrastructure overhead, so in-page timing is the
  canonical user-perceived figure), cross-checked against the
  `[zm-gop] open blk#…` reopen line: within-GOP (11 frames re-decoded)
  **47-60 ms end-to-end** across runs; full-GOP (all 255 frames re-decoded
  from the keyframe) **~360-400 ms end-to-end** across runs (open ~7-16
  ms, decoder-internal
  352-357 ms to target, the rest ~50 ms of batch round trips). The e2e
  asserts < 1 s / < 2 s and requires a fresh `open blk#` line per scrub
  so a cache-hit fast path can't be mistaken for the reopen. Spec + docs
  only.

- **PERF.md §7 residency TODO closed — decoded-residency measured in a real
  browser: 29.3 MiB peak at 800×600, not 467 MB (2026-08-11).** New live e2e
  `tests/decoded-residency.spec.ts` plays a fresh encode of the 800×600
  capture (`astral_blur_004.mkv` 4×-looped to ~41 s, encoded to the
  gitignored media dir) and samples the F1 overlay's "Decoded buf." row
  (the §7-named surface) during playback: **peak 29.3 MiB** over 45 s / 23
  samples — exactly `WINDOW_FRAMES × frame size` (16 × 1.83 MiB), ~15.9×
  below the 466.9 MiB whole-GOP figure, asserting < 60 MiB plus a
  boundaries-crossed guard (window actually refilled). Caveat recorded in
  §7: the overlay row measures only the main-thread window; the ~75 MiB
  structural estimate also counts worker/scratch/recycled transients.
  Notable discovery en route: the pre-existing `astral_blur.zmbc` in the
  media dir decodes at 320×200 despite its 800×600 header (per-GOP block
  dims), which would have understated the measurement — the spec uses a
  fresh encode. Spec + docs only, no production code touched.

- **A/V gaps at GOP boundaries fixed — two root causes in the boundary's
  audio path, both proven by a live browser run (2026-08-11).** Cause 1:
  `decode_gop_audio_only` (the F6 audio-only prefetch) parsed the block
  bytes WITHOUT stripping the fourcc `GOP\0` chunk envelope that
  `open_gop_stream` / `decode_frame_block` strip via
  `block_payload_from_bytes` — so on every modern chunked file the
  prefetch failed ("frame block size … exceeds max allowed payload"),
  retried ~1,100 times over 30 s, and every GOP boundary fell back to
  decoding the GOP's Opus inline. Cause 2 (latent): even on a prefetch
  hit, the worker's `openGopStream` awaited `readAudio` BEFORE replying
  `gopStreamOpened`, blocking the video stream open behind a duplicate
  whole-GOP audio decode (27–120 ms). Fix: chunk-envelope strip in
  `decode_gop_audio_only`; new `skip_audio` param on wasm
  `open_gop_stream` (skips `resolve_block_audio`); `skipAudio` on the
  worker's `openGopStream` message (skips `readAudio`); `decoder.ts`
  `_openStream` passes it when the prefetch delivered this block's PCM
  (`_audioOnlyCompletedBlock === blockIndex`). When the prefetch hit, the
  boundary now opens with NO audio decode; on a miss, inline decode is
  unchanged (safe). Tests: Rust — the skip path (the same
  unparseable-audio block that errors with `skip_audio=false` opens fine
  with `true`) and the chunked-envelope regression (`decode_gop_audio_only`
  on a `write_chunk`-wrapped block parses instead of failing the size
  check); TS — `decoder-streaming.test.ts` pins `skipAudio` true on
  prefetch-delivered and false on missed; new live e2e
  `audio-boundary-glitch.spec.ts` plays a real Opus capture for 30 s and
  asserts ≥1 boundary crossed with **0 prefetch misses and 0 stalls**
  (pre-fix: ~1,100 misses). Closes the first PERF.md §7 browser-measurement
  TODO (GOP-boundary stall). 550 shared tests green; platform tsc clean;
  cargo test 28/28 on zmbc-decoder-wasm; clippy no new warnings.

- **Fetch-policy editor in the F1 details overlay (2026-08-11).** The
  tunable GOP depth / request floor / request cap can now be edited in-UI:
  number inputs (depth, floor in KB, cap in MB) prefilled with the active
  policy, plus Apply/Reset. Apply persists (`saveFetchPolicy`) and applies
  live via the new `Decoder.setFetchPolicy()` (normalizes, replaces the
  instance knobs, refires `refreshPrefetch()` so the very next batch is
  planned under the new policy); Reset restores the defaults. The overlay
  rebuilds its HTML every rendered frame, so per-frame rebuilds are skipped
  while an editor input is focused (no mid-keystroke clobbering) and the
  buttons are wired via one delegated container listener. Empty fields
  fall back to that field's default instead of clamping to the minimum.
  Tests: overlay builder + controller (prefill, apply, reset, empty-field
  default, focus-guard) and a streaming test pinning that `setFetchPolicy`
  re-sizes the next batch mid-session. 547 shared tests green.

- **Streaming fetch policy is user-tunable (2026-08-11).** The 1 MiB
  request floor, the ≥2-GOP cache depth and the 8 MiB request cap are now
  settable via URL params (`?fetchFloor=…&fetchGops=…&fetchCap=…`) or a
  persisted preference, so power users can trade bandwidth for latency.
  New shared `fetch-policy.ts` owns `DecoderFetchPolicy` (defaults
  identical to the old constants; `normalizeFetchPolicy` clamps every
  field and raises the cap to the floor when the cap is below it, rather
  than silently dropping the floor). `Decoder` and `ZmbcRemoteFile.open`
  take the policy; watch + simple-player resolve URL params first, then
  the saved preference; the details overlay shows the active policy. URL
  wins over the stored pref so shareable links work without touching
  saved settings. Tests: `fetch-policy.test.ts` (12), custom-policy
  fetch-span cases in `decoder-streaming.test.ts`, a custom-floor
  initial-read test in `decoder-remote.test.ts`, and preference
  persistence/clamp tests. 538 shared tests green.

- **Streaming web playback decodes a bounded sliding window instead of a
  whole GOP (2026-08-11, ROADMAP ).** The streaming path used to
  accumulate an entire GOP block into one RGBA buffer in
  `decode_frame_block` and hold up to two such buffers at once (the active
  frame queue plus a whole-GOP decode-ahead copy of the next block) —
  undoing the point of `GopStreamDecoder`, whose whole purpose is to
  keep the decoder's own working set off a whole-GOP buffer. A trace
  captured before this change, at 800×600, measured a **1228 ms**
  GOP-boundary stall (686 ms wasm decode + 269 ms copy-out + 290 ms of
  actual per-frame decode) and **466.9 MiB** of accumulated decoded RGBA for
  one GOP — itself over the 192 MB decode-ahead ceiling a 2026-08-02 stopgap
  had added.

  `GopStreamDecoder` (`zmbc-core`) gained a resumable `resume()`; the wasm
  bindings expose it as `open_gop_stream` / `stream_next_batch` /
  `close_gop_stream`; the decode worker and `Decoder` (`decoder.ts`) speak a
  matching `openGopStream` / `nextFrameBatch` / `closeGopStream` protocol
  that delivers frames a batch at a time into a bounded 16-frame window
  (refilled 8 frames at a time), recycling evicted buffers back into the
  worker. The whole-GOP decode-ahead queue and its 192 MB pixel ceiling are
  **deleted**, not raised — residency is now structurally bounded by the
  window size and the current GOP's frame dimensions, independent of GOP
  length, rather than by a ceiling that fell back to a synchronous
  whole-GOP decode whenever a GOP exceeded it. See `docs/PERF.md` §5/§7 for
  the full before-figures and the after design's structural bound; the
  after-figures from an equivalent browser trace are recorded there as an
  explicit TODO rather than invented.

  **Trade-off:** a backward scrub to a frame behind the sliding window can
  no longer resume mid-GOP — there is no whole-GOP buffer left to seek
  within. It re-opens the containing GOP and re-decodes forward from that
  GOP's keyframe to the target frame instead (expected to cost roughly a
  quarter of a second at the default GOP size, per the design estimate).
  Forward playback and forward seeks within the currently open GOP are
  unaffected. `decode_frame_block` / `decode_frame` / `decode_gop_audio_only`
  / `seek_and_replay` are untouched — the full-file and thumbnail paths stay
  on the whole-GOP API by design, since neither holds two GOPs resident at
  once.

  The F1 details overlay's `nextQueueLength` / `backgroundDecodesLaunched`
  / `backgroundDecodesSkipped` getters — which had compiled but returned a
  constant 0 since the decode-ahead queue they measured was deleted — are
  removed, along with the perf-plot series and overlay rows that read them;
  `decodedQueueBytes` now reports the sliding window directly, and a new
  `batchesPulled` counter (worker round trips that landed a frame batch)
  replaces the retired launched/skipped pair as the window's real-activity
  diagnostic. The decode worker's unreachable `"decodeFrameBlock"` message
  case is deleted (nothing has sent it since `decodeFrameStreaming` moved
  onto the stream protocol); the underlying wasm `decode_frame_block`
  binding is untouched — the full-file and thumbnail paths still call it
  directly. `gop-trace.ts`'s `predecode` trace kind, which had no live
  caller left once the decode-ahead pipeline was deleted, is removed; the
  `stream-error` counter (mid-GOP `nextFrameBatch` failures) is now wired
  into `GopTraceStats.streamErrors` and shown as a details-overlay row and
  a summary-line clause, both only when non-zero.

- **Web-player streaming fetches are GOP-batched — 1 MiB is a floor, not a
  target, and at least 2 undecoded GOPs are always cached ahead
  (2026-08-11).** The prefetch pipeline previously issued one
  `fetchFrameBlock` per GOP, each rounded up to a whole 1 MiB-aligned chunk
  through the LRU chunk cache — small GOPs were over-fetched ~10× and a new
  request fired the moment coverage thinned. Now every request is sized from
  the §E.7 index by `_planBlockBatch`: at least `MIN_UNDECODED_GOPS` (2)
  GOPs per batch, extended with more GOPs when two total under the 1 MiB
  `MIN_BATCH_FETCH_SIZE` floor, hard-capped at `MAX_BATCH_FETCH_SIZE`
  (8 MiB). `ZmbcRemoteFile.fetchFrameRange` fetches the exact GOP-aligned
  span in ONE request (no grid alignment), serving any cached prefix from
  the 1 MiB seeded at `open()` so the first GOP batch never re-downloads the
  initial chunk. `_ensurePrefetchPipeline` refills with a single batch
  request only when fewer than 2 undecoded GOPs are cached or in flight,
  pruning entries on resolution so LRU eviction can't leave a stale-coverage
  entry suppressing the next refill; `_getBlockBytes` joins an in-flight
  batch that contains the requested block instead of duplicating it.
  `fetchFrameBlock` and `_readBatched` are deleted — nothing on the
  streaming path called them — and the LRU chunk cache is retired in favour
  of a single retained initial-read slot that serves the first GOP batch's
  overlap (same no-re-download-at-open behaviour, a fraction of the
  machinery). Tests updated: `decoder-remote.test.ts` pins the
  exact-span request and the cached-prefix/suffix split; `decoder-streaming
  .test.ts` pins the single-batch fill, refire-only-when-coverage-drops, and
  no-overlap-while-in-flight.

- **F1 details overlay reworked (2026-08-09).** Removed two rows that
  duplicated data already on screen (`GOP Width`/`GOP Height` repeated
  *Resolution* verbatim). Corrected two misleading ones: `FPS (rolling)` is
  `1000/avg(decodeTimes)` — decode throughput, not playback framerate — and is
  now `Decode rate`, shown against the rate the file actually needs; `Audio
  FLAC` was a hardcoded label that claimed FLAC on Opus files, and now names
  the real codec. Added what was missing: **duration and playback position**
  (neither was shown at all), file size and bitrate, the **audio decode
  backend** (WebCodecs vs the below-real-time wasm fallback — see PERF.md §6),
  and a **GOP boundaries** section reading `gopTraceStats()` for mean/p95/max
  boundary cost, stalls, pre-decoded vs synchronous service, silent GOPs, and
  decode-ahead outcomes broken out **by reason**. That last one matters: the
  Cache section's single "skipped" count conflates four causes, two benign and
  two meaning the boundary just went synchronous.

- **Opus audio now decodes through the browser's WebCodecs `AudioDecoder`
  (2026-08-09).** The wasm build's pure-Rust Opus decoder
  (`vendor/opus-decoder`) was measured at **~26 ms per 20 ms packet**: a
  255-packet GOP spent **~6690 ms of a 6877 ms `decode_frame_block` call** —
  97% — decoding 5.1 s of audio. That is **0.76× real-time**, so no scheduling
  change could hide it; decode-ahead, a larger lookahead and incremental frame
  delivery each still need 6.7 s of CPU per 5.1 s of playback, and only move
  where the deficit lands. The same crate manages just 2.9× real-time natively
  against libopus's ~200×, so wasm is an aggravator, not the cause.

  `ZmbcWasmDecoder::set_opus_passthrough` now hands GOPs over as **raw Opus
  packets** — §6.35 already stores exactly that — plus `packet_lens[]`,
  `pre_skip` and the R.8-fitted span, and the decode worker feeds them to
  `AudioDecoder`. The wasm decoder remains the fallback wherever
  `AudioDecoder.isConfigSupported` says no, and both paths share
  `fit_opus_gop`, so a file is accepted or rejected identically regardless of
  which backend runs.

  This is **not** a revival of the Ogg/`decodeAudioData` path deleted in
  `01572ba`: `AudioDecoder` consumes raw packets, so none of
  `ensureOggOpusTags`, the page assembly or the CRC helpers come back. The only
  header involved is a synthesised 19-byte `OpusHead`, which declares
  `pre_skip = 0` deliberately — the lookahead drop, truncation and silence
  padding stay in one place (`fitPlanar`, mirroring `decode_opus_gop_pcm`) so
  the trim is bit-identical to the wasm fallback and the desktop decoder.

  For the video side, the same instrumentation showed ZMBV decoding 255 frames
  in 53 ms (0.2 ms/frame) — it was never the bottleneck.

- **`--mode zlib|zstd` CLI redesign** — Replaced the legacy `-m 0|1` /
  `--mode 0|1` numeric flag with `--mode zlib|zstd` (default `zstd`).
  `pack --mode zlib` opts into zlib compression; omitting the flag uses
  zstd. The old `-m` short flag has no direct replacement — use the
  long form. `warn_legacy_zlib_opts()` fires a stderr deprecation notice
  when `--mode zlib` or `--zlib-level` is passed explicitly (default
  invocations stay silent). Updated all scripts (`zmbc-concat.sh`,
  `zmbc-encode.sh`, `avi-to-zmbc.sh`), all tests (`.arg("--mode").arg("zlib")`),
  and all docs (README, ROADMAP, knowledge.md, DEPS, TESTS, REFACTOR).
  The local benchmark scripts (`scripts/local/zmbv-benchmark.sh` +
  `zmbv-historical-benchmark.sh`) were updated with ~250-line M0/M1 →
  zlib/zstd rename, plus a critical bug fix where `[[ "$mode" == "0" ]]`
  was never activating `--zlib` after the rename. Smoke-tested: both
  `--mode zstd` (default, 24K) and `--mode zlib` (50K) encode a 3-second
  testsrc clip with verify OK. The deprecation warning for zlib remains
  active; full removal of the zlib encode path (Phase 2b) is deferred
  to post-1.0.
- **Encode-farm pipeline toggles** — Added `mkv_enabled: true` and
  `zmbc_enabled: true` to `zmbc-encode-farm/config.yaml`. Disabling
  either skips worker spawn for that pipeline while the scanner
  continues queuing jobs.

- **Audio GOP assembly** (`9a772b2`) — `to_vec()` clones replaced with
  `Vec::split_off()` reverse-extraction in `new_flac` / `new_opus`; peak
  encode memory for audio drops from ~2× to ~1× GOP PCM.
- **docs:** All ASCII art diagrams in `ARCHITECTURE.md` (7) and `FORMAT.md` (8)
  converted to Mermaid (`packet-beta`, `graph`, `flowchart`, `block`).
- **format:** Changed on-disk magic bytes from `ZMBZ` → `ZMBC` to align
  container name (`ZMBC`) with the actual file extension (`.zmbc`).
- **§6.27** — Panic paths hardened: 8 sites migrated from `unreachable!()` /
  `.unwrap()` / `.expect("...")` to proper `Result` propagation.
- **rust-toolchain.toml** — simplified to `channel = "1.97.0"` with MSRV
  grace note.
### Deprecated

### Removed

- **The pure-Rust `opus-decoder` fallback in the web player (2026-08-15,
  ROADMAP ).** The vendored `opus-decoder` 0.1.1 (plus its
  `[patch.crates-io]` entry and the `vendor/opus-decoder/` tree) is gone:
  it decoded at 0.76× real-time in wasm (PERF §6), so the browser's
  WebCodecs `AudioDecoder` is now the **only** Opus path. The wasm decoder
  always hands raw §6.35 packets to JS (`RawOpusInfo` sidecar); a browser
  without `AudioDecoder` gets silent Opus rather than a slow in-wasm
  decode, matching the existing degrade-to-silence policy. Removed with it:
  the in-wasm decode path (`decode_opus_gop_pcm`/`decode_opus_gop_checked`,
  the `OpusDecoder` init, and their unit tests) and the
  `opus_decode_bench.rs` timing probe; `set_opus_passthrough` is gone since
  passthrough is unconditional. Kept: the desktop player's libopus bindings
  (`opus` crate) and the shared packet-table logic in `zmbc-core::opus`.

- **"Subpixel Grid AA" scaling mode (2026-08-09).** Its R/B channels were
  shifted by ⅓ of a *source* texel (`third = s / 3.0`), making the colour
  fringe ⅔ of a source pixel — so it **grew with zoom: 3 px at 4×, 5 px at 8×,
  7 px at 10×, at full saturation (|R−B| = 1.0)**. That was a red/blue edge
  halo, not the "faint … eye averages it out, ClearType-style" effect the
  shader documented; an LCD subpixel is ⅓ of a *physical* pixel, a fixed size.
  Correcting the shift to be display-relative left the mode differing from
  *Integer + Smooth* on only **1.4–3 % of pixels of realistic content, by
  ~0.23** — a refinement, not a distinct look. It was removed rather than kept
  because (a) magnified pixel art has no sub-texel detail for subpixel AA to
  resolve — the edge position is exactly known, it is the block boundary — and
  (b) it silently assumed horizontal RGB subpixel order, which a browser cannot
  detect: on BGR panels the fringe inverts (worse than not having it), and
  OLED/pentile and rotated displays have no RGB stripe at all. The renderer
  drops from 9 GL programs / 18 shaders to 7 / 14.
  **Preference migration:** persisted `playerScaling: "subpixel"` is *mapped* to
  `"two-pass"`, not dropped — the plain fallback is `"padding"`, which would
  have bounced those users from a fill-the-viewport mode to a letterboxed one.

### Fixed

- **Audio clicks at every GOP boundary, plus noise and a ~1 s lag when seeking
  (2026-08-10).** Two independent defects, both surfaced by the WebCodecs
  switch below — the first caused by it, the second merely uncovered once the
  4–7 s boundary stall that had been masking it went away.

  **The decode worker re-entered one shared `AudioDecoder`.** Every worker
  message handler used to run start to finish without yielding, because
  decoding Opus was a synchronous wasm call. Making it `await` silently removed
  that atomicity, and the main thread keeps several requests in flight at once
  (`_callWorker` resolves by `id`, not in order). So `decodeFrameBlock` would
  suspend inside its audio read and the audio-only prefetch — which runs at
  *every* boundary once a GOP's pixels exceed the 192 MB decode-ahead ceiling —
  would start decoding on the same `WebCodecsOpusDecoder` instance, swapping
  its collector arrays and reconfiguring the decoder out from under the
  suspended call. One GOP came back carrying its neighbour's samples, the other
  came back silent. A `resetState` from a seek landing mid-await was worse
  still: the resumed handler read `last_audio_start_frame` off the freshly
  built decoder and posted the audio against the wrong timeline slot.
  `decodeGop` now serialises and binds each call's collector to that call, and
  the worker chains its handlers so they cannot interleave — the invariant the
  synchronous decode used to provide for free.

  **The last ~6.5 ms of every GOP's audio was never encoded.** §6.35 sized the
  packet table as `ceil(span / 960)`, but libopus delays its output by
  `pre_skip` (312 samples) and the decoder drops that many from the *head*, so
  a GOP's final sample only emerges once `span + pre_skip` samples have gone
  through the encoder. The encoder was dropped without a flush, leaving the last
  `pre_skip − (N × 960 − span)` samples inside it — positive for roughly a third
  of all spans, and zero-padded into silence by every decoder. A 9600-sample GOP
  decoded to 9288 usable samples. The count is now
  `ceil((span + pre_skip) / 960)`. Every test helper hand-rolled the same wrong
  loop, which is why round-trips agreed with each other and no test caught it;
  one even asserted the truncation as correct.

  **Existing files keep the gap** — the samples were never written, so only
  re-encoding restores them. Readers accept both packet counts, so files encoded
  before this change still play. See `FORMAT.md` §6.35.

- **Whole-GOP pixel buffer grew from empty (2026-08-09).** `decode_frame_block`
  accumulated ~101.6 MiB of RGBA into a `Vec::new()`, reallocating and copying
  the whole buffer ~27 times per GOP (73 ms). It is now sized once from
  `gop_width × gop_height × 4 × frame_count` (10–13 ms). Small next to the Opus
  finding above, but it was on the same critical path.

- **Scaling shaders: wrong leftmost/topmost column at fill scales in [1,2)
  (2026-08-09).** `ipos = v_uv * intermediate - 0.5` goes negative at the first
  output pixel whenever the canvas exceeds the intermediate image. Both scaling
  shaders clamped `base` but took `f` from the *unclamped* position, so the two
  decoupled and the wrapped fraction survived: on a `[black, white, …]` source
  at 1.25× fill the leftmost column rendered **0.9 instead of 0.0**. Realistic
  trigger — a 640×480 capture in a ~800×600 viewport. Hidden at s ≥ 2, where
  `b0 == b1` collapses the blend. Now the *position* is clamped before being
  split into integer and fractional parts, which fixes both axes at once. Found
  by simulating the GLSL against a step edge; the renderer tests run on a mock
  GL context and can only assert canvas sizing, so the pixel math had no
  coverage at all. `two-pass` output is unchanged where it was already correct
  (1-output-pixel seams, flat block interiors), and the "Sharp Bilinear"
  qualifier moved onto *Integer + Smooth*, which is the mode that implements
  the algorithm.

- **Watch header subtitle starts with a separator (commit `46003f6`,
  2026-08-07):** the metadata cluster (group · platform · party · year) now
  leads with a “·” so it visually separates from the bold title span — the
  header reads `name · group · platform · …`.
### Security

- **dd61fa3** — Cap GOP-block allocation against remaining stream length to
  prevent oversized allocation from malicious/corrupt inputs.
- **CI** — Added `cargo-audit` (known-vulnerability scan) and `cargo-deny`
  (license + advisory check) to CI pipeline.

---

## [0.1.0] — 2026-07-14

### Added

- **GOP-atomic container format (O.9b).** Stream of `GOPBlock`s, each
  containing a 28-byte lead-in (flags, video sizes, frame count,
  audio sizes) followed by compressed video + audio payloads. Eliminated
  per-frame FLAC audio layout — one continuous FLAC stream per GOP.
- **Self-describing 40-byte header** — magic (`ZMBC`), version, width/height,
  pixel format (pal8/RGB555/RGB565/RGB888/XRGB8888), compression type
  (Zlib/Zstd), audio codec (None/FLAC), exact rational framerate
  (`num/den`), frame count, display aspect ratio (PAR) byte, and reserved
  bytes.
- **`zmbc-core` crate.** Core library with `ZmbcHeader`, `ZmbcReader`,
  `SeekableZmbcReader`, `GopBlock`, `ContainerBlock`, `ZmbzDecoder`,
  `ZmbzEncoder`, `Footer` / `Trailer` — compiles to `wasm32-unknown-unknown`.
  - Planar+zstd codec (`Zmbz` prefix) with per-GOP CRC-32C integrity.
  - Footer index with per-GOP 4-byte entries (~300× smaller than per-frame).
  - 16-byte trailer with `index_start` + stream CRC-32C + magic.
  - GOP cache for zero-copy decode during within-GOP seeks.
- **`zmbc-encoder` crate.** `pack` (source → `.zmbc`, zlib pass-through or
  zstd deep re-encode), `info` (header dump), `verify` (CRC + decode walk).
  - Streaming encoder: processes one GOP at a time via `ffmpeg` pipe (no
    OOM on long captures).
  - Auto-detects display aspect ratio for common DOS resolutions
    (320×200, 640×400 → 4:3 PAR).
  - Encode report V2 with inline SVG bar chart and up to 10 evenly-spaced
    capture points.
  - `detect_zoom` two-pass lookup (exact native match first, then
    descending integer zoom).
- **`zmbc-player` crate.** `egui`/`eframe` desktop viewer.
  - Keyboard shortcuts: M (mute), O (OSD), B (benchmark), T (time), P
    (play/pause), ±10 page-step, `Ctrl+↑/↓` (±10% volume).
  - OSD readout: `vol=NN%` with `(M)` / `(zero)` suffix.
  - 3-state audio toolbar icon (🔇 / 🔈 dim-grey / 🔊).
  - Volume slider with `Arc<AtomicU32>` shared state for instant changes.
  - Headless screenshot backdoor (`ZMBC_PLAYER_SCREENSHOT=1`).
  - Seeking preserves playback state; audio plays through slider drags.
  - Per-frame PCM slicing via floor math from rational framerate.
- **`zmbc-decoder-wasm` crate.** `wasm-bindgen` bindings exposing stateful
  `ZmbcWasmDecoder` for range-requested GOP decoding.
- **`zmbc-inspect` crate.** Multiformat analyzer: `zmbc` (modern),
  `zmbc` subcommand (`.zmbc` decode + snapshot HTML report).
  - Default 16 evenly-spaced snapshots (`--select spaced`).
- **`zmbc-web-player (simple player route)`.** Minimal Vite + TypeScript shell consuming
  `.wasm`; WebGL nearest-neighbor rendering.
- **`zmbc-web-player`.** Richer browse-and-watch shell with `manifest.json`
  landing page and deep-linkable `#/watch?url=...` playback URLs.
- **`zmbc-web-player-shared`.** Shared decoder/renderer/shaders between
  the two web shells.
- **Conformance vectors.** 6 committed `.zmbc` + `.rgba` golden files
  (5 pixel formats + 1 multi-GOP seek vector) in `zmbc-core/tests/vectors/`.
- **Fuzz targets.** 3 `cargo-fuzz` targets for `ZmbcHeader::read`,
  `read_gop_block`, and `SeekableZmbcReader`.
- **Test infrastructure:**
  - ~303 tests across the workspace.
  - 19-fixture e2e lossless round-trip matrix (5 pixel formats, 2 modes,
    VFR, audio PCM bit-exact verification).
  - Large-fixture pre-push guard (50 MiB threshold).
  - CI with fail-fast ordering: clippy → fmt → build → test.
  - Conformance vector regenerator for independent decoders.
  - Pre-commit hooks (`prek`) for doc-drift + fixture-size checks.

### Changed

- **Header grew from 32 → 40 bytes** (T.8) to add `display_aspect_ratio`
  byte + 7 reserved bytes.
- **Footer index switched from per-frame 9-byte to per-GOP 4-byte entries**
  (O.9a) — ~300× smaller for typical captures.
- **Audio layout consolidated** from per-frame mini-FLAC streams to one
  continuous FLAC stream per GOP — ~42 bytes overhead per GOP instead of
  ~42 × `frame_count`.
- **`peek_frame_type`** fixed: reads exactly 1 byte from decompressor
  (replaced 64 KiB cap bug).
- **Streaming encoder** became the only `--from-video` path (removed
  non-streaming fallback).
- **OSD volume** — 3-state icon and keyboard shortcuts (`Ctrl+↑/↓`).
- **Naming audit** — codec types use `Zmbz*` prefix, container types carry
  `Zmbc*` aliases, on-disk magic is `b"ZMBC"`.

### Security

- **MAX_DIMENSION = 8192** enforced in header read; cap math uses `u64`
  arithmetic.
- **Audio cap** derived from audio params instead of `w·h·bppb`.
- **GOPBlock `frame_count`** validated (> 0, bounded by keyframe interval).
- **Audio codec = None** consistency enforced: all audio fields zero when
  no audio present.
- **Decompression bomb guards** — `gop_video_uncompressed` and
  `gop_audio_uncompressed` verified against decoder output.
- **Footer index** offsets validated (in-bounds, monotonically increasing).

### Fixed

- **xtal_004 e2e fix** — `detect_zoom` false-rescaling 640×400 → 320×200
  resolved via two-pass native-first lookup.
- **FABLE defects (6 closed)** — device-rate fallback, PTS frame clock,
  stateful resampler, speed/seek audio, PCM channels, FLAC bps parse.
- **§3.3 audio/video coverage** — per-pixel VFR fixtures, RGB888 (24-bit)
  codec coverage, `rgba_to_bgr24` inverse-map helper.
- **§6.12 doc-drift** — `AudioEngine` ring-buffer doc-comment "~2 s" → "~10 s".
- **§6.18 detect_zoom** — 7 named unit test cases pinning exact-match-first
  ordering.

---

<!--
   Templates for future entries:

## [0.3.0] — 2026-XX-XX

### Added
### Changed
### Deprecated
### Removed
### Fixed
### Security
-->

[Unreleased]: https://github.com/kassoulet/zmbc/compare/v0.2.0...HEAD
[0.2.0]: https://github.com/kassoulet/zmbc/releases/tag/v0.2.0
[0.1.0]: https://github.com/kassoulet/zmbc/releases/tag/v0.1.0
