# Changelog

All notable changes to this project are documented in this file. The format
follows [Keep a Changelog 1.1](https://keepachangelog.com/en/1.1.0/) and the
project uses [Semantic Versioning](https://semver.org/) as described in
[Versioning and releases](./CONTRIBUTING.md#versioning-and-releases): all workspace crates are released in
lockstep, and while the version is `0.x` a minor release may break
compatibility. The `.zmbc` wire format is **Version 1, work in progress, and
redefined in place** — breaking format changes are called out below, and files
written by an older release may need to be re-encoded.

## [Unreleased]

## [0.4.1] - 2026-12-14

### Security
- Updated Rust and npm dependencies (hono) to clear known advisories; added `npm audit` and `pip-audit` to CI and pre-commit.

### Added

- **Browse cards label their container.** A small badge on every card (and on
  the featured slides) reads `ZMBC` for the lossless container or `AV1` for an
  AV1 + Opus Matroska rendition, so the two are told apart at a glance.

- **Watch stats.** The web player records a watch when playback starts — the
  account when one is signed in, the client address otherwise — so the server
  can answer how often a video is watched and by whom. The admin Stats tab
  shows the totals, the most-watched videos and the recent watch trace; events
  are pruned after 180 days.

- **Watch time is counted server-side.** When it records a watch, the Worker
  stamps it with the catalogued video's runtime, so total and per-video watch
  time are plain sums of what the server already knows — the player reports no
  duration and makes no second request.

- **A slow link downloads instead of stalling.** The first chunk the stream
  fetches is also the measurement: if its speed cannot cover the video's
  average bitrate, the watch page says what it measured and downloads the file
  once, then plays from the local copy rather than stalling at the next GOP.
  The AV1 rendition takes the same decision on its head read. That download is
  kept in IndexedDB, so reloading plays the stored copy instead of fetching it
  again.

### Fixed

- **The browse card shows the picked thumbgrid cell itself.** A card at rest
  used to paint only the server-rendered poster (`<stem>.thumb.avif`) and kept
  the contact sheet's selected cell for hover, so a fresh studio pick could
  still show the previous frame. The card now crops the selected cell
  (`thumbnail_gop`, else `thumbnail_keyframe`, else the first cell) out of the
  thumbgrid as its resting image; the poster only covers the first paint while
  that sheet loads.

- **The watch page's full-file path handles a per-GOP file.** A file that
  stamps every GOP with its own pixel format has no file-level format, and the
  details line read it as if it always did — the full-file load, now reachable
  through the slow-link fallback, crashed instead of playing.
- **The browse card shows the thumbnail that was picked.** A card at rest shows
  a server-rendered poster (`<stem>.thumb.avif`), and only the hover sheet
  followed `thumbnail_gop`, so choosing a different GOP in the studio left the
  browse page on the previous frame until the video was reprocessed. A save
  that changes the pick now queues that re-render (and the card itself no
  longer waits for it — see above).

- **A picked thumbnail survives the save.** The studio sent `thumbnail_gop` and
  `thumbnail_keyframe` on every save, but the metadata PATCH built its `UPDATE`
  from an allowlist that did not name them: the request answered `200` and
  stored nothing, so reloading the studio showed the previous thumbnail however
  often the pick was repeated. Both fields are now stored as non-negative
  integers, and the catalogue maps them with `!= null` so GOP 0 reads back as a
  choice rather than "unset".

- **A metadata save is visible immediately.** The browse grid reads an
  edge-cached `?all=1` listing and the watch page its cached `?id=` row, so an
  edited title or a newly picked thumbnail stayed invisible until the cache
  expired. A successful save now drops those entries (and this video's `?key=`
  lookup) before it answers.

- **The studio's thumbgrid strip spins until the new grid exists.** Queuing a
  regeneration used to re-read the sheet on a fixed timer and repaint the old
  (or missing) grid, which looked like a finished render. The strip now shows a
  spinner and re-reads with a cache-buster until a grid actually arrives, then
  says so; after ~90 s it stops and asks for a reload instead of spinning on.

- **The studio can prefill a private video.** The keyed catalog lookup
  (`GET /api/catalog?key=…`) answered from `catalog_public`, which drops every
  row above the private visibility ceiling — including, to its own uploader, the
  video they were editing, so the form fell back to the `.meta.json` sidecar or
  a bare title. A `?key=` request that now carries a session reads a second view,
  `catalog_owner`, and the query itself adds `uploader = <caller>` or an admin,
  so the wider view exposes nothing to anyone else. That answer is marked
  `private, no-store` and never enters the shared edge cache; anonymous requests
  and every listing are unchanged, as is `?id=`.

- **The admin page per video loads, and nested routes are safe again.** The
  build used a relative `base`, so an `index.html` served from a two-segment
  path resolved its assets beneath that path (`/admin/assets/…`), the static
  host answered them with the SPA fallback, and the module scripts refused to
  execute — `/admin/video?key=…` was a blank page while every single-segment
  route worked. The page is now `/admin-video?key=…`, and the base is
  root-absolute for every build: the GitHub Pages landing one derives its
  prefix from the Pages repository (`/zmbc/`), and `ZMBC_BASE` overrides any
  of them. The injected `zmbc-config.js` follows the same base.

- **A video's owner can queue its thumbgrid regeneration.** The studio's
  "Regenerate thumbgrid" button called an admin-only endpoint, so the uploader
  the grid belongs to got `403 {"error":"admin required"}` — and the request
  also bypassed the cookie-bearing fetch helper, which lost the session
  entirely on a deployment whose API is not same-origin. The endpoint now
  accepts the video's owner or an admin (the same ownership rule the metadata
  PATCH uses) and the studio calls it through the shared API helper. A
  request is also answered within seconds now: it is queued under its own
  marker and drained by a short watcher, where before nothing consumed it at
  all (a catalog pass only reprocesses a video whose bytes changed) and the
  grid was never redrawn.

### Changed

- **Dependencies updated:** eframe/egui 0.38, serde 1.0.230, byteorder 1.5.1,
  and the pinned CI actions.

- **The API's origin allowlist is configuration, not code.** List your site's
  origins, comma-separated, in the Worker's `ALLOWED_ORIGINS` variable
  (`wrangler.toml` `[vars]`). **Set it before upgrading**: when it is unset,
  the API refuses every cross-origin browser request.
- **The repository ships no deploy workflows.** `worker-ts/wrangler.toml` is now
  a template with `EXAMPLE` values. Keep your filled-in configuration and your
  deploy pipeline in a repository of your own. The new opt-in
  `notify-downstream` workflow can trigger that pipeline on every push (see
  `docs/DOWNSTREAM.md` §5).

- **The upload page's AV1 rendition is 10-bit 4:4:4, rate-controlled to 2 Mbps
  mean / 4 Mbps peak.** The wasm rav1e encoder codes 10-bit 4:4:4 High profile
  at speed preset 6 with a 2 Mbps mean target and a one-second rate-control
  reservoir, so any one-second span stays near 4 Mbps; qindex 95 is the worst
  quality it may fall back to. The upload page always uses it: no shipping
  browser's WebCodecs can encode 10-bit AV1, so the 8-bit WebCodecs path is
  only a fallback for callers that do not supply the wasm encoder. The encoding
  report records the target and peak bitrate, quantizer, bit depth, chroma and
  speed, and the admin video page shows them.
  The bundled dav1d wasm decoder
  is rebuilt with both bit depths so 10-bit renditions still play in the custom
  player where WebCodecs cannot decode 4:4:4 (Firefox).

- **A deployment served from a subpath can reach its own routes.** The router
  strips the mount prefix before matching (`ZMBC_BASE=/zmbc/` at build time, or
  `window.ZMBC_BASE` at serve time) and puts it back on the links and history
  entries it generates, so `/zmbc/admin-video` renders the admin page instead
  of falling through to the gallery. With no prefix nothing changes, which is
  what a domain-root deployment like the upstream one uses.

- **The admin page's studio link works for AV1 renditions too.** It no longer
  reads ".zmbc only": the studio reads a rendition's header from the container.

- **No link in the app escapes a subpath deploy.** The landing page's player and
  encoder links, its two demo iframes, the browse grid's filter URL, the
  settings menu's nav links and the "back to browse" buttons were written as
  root paths (`/player`, `/?page=2`, …), so a deployment mounted at `/zmbc/`
  sent them to the domain root. They all go through the router's mount path
  now, which is also why the landing build no longer needs a relative base: its
  bundled demo resolves under the prefix, and the demo's own fetch stays
  inside it.

- **An AV1 rendition costs one range request per indexed cluster.** The player
  used to probe every Matroska `Cluster` with a 64-byte read for its element
  header, then fetch the payload. Two adjoining `Cues` offsets bracket a whole
  cluster, so the span is known and the header is now parsed out of the same
  buffer: `N` indexed clusters cost `N-1` fewer round trips, and a seek one
  fewer than that. Clusters the index cannot bound — the one after the last
  cue, a cue pointing inside a cluster, a file without `Cues` — still probe.

- **The studio edits AV1 `.mkv` renditions.** A rendition's header (geometry,
  frame rate, audio track) is read from the container's own `Info`/`Tracks`
  instead of the `.zmbc` wasm decoder, and the GOP picker takes its count from
  the catalog row, so the metadata form and thumbnail selection work for an
  `av1_mkv` entry; saving PATCHes the same catalog row as before. A video's
  encoding parameters (pixel format, compression, the encoding-report link)
  are shown to administrators only, and a refusal now names its real reason —
  "not hosted on this site" was the wrong diagnosis for a catalogued
  `av1_mkv` entry.

## [0.4.0] - 2026-11-01

### Added

- **The upload page exposes the AV1 rendition's quality settings.** Dropping an
  AVI now shows an **AV1 + Opus** group beside the lossless `.zmbc` rows:
  quantizer (default q12), keyframe interval (default 2 s) and the number of
  parallel encode workers (`Auto` by default). The same values drive a
  high-bitrate capture encoded up front and a `.zmbc` that turns out over
  budget after the pass. In forced AV1 mode the inapplicable lossless group is
  hidden; a deployment with browser AV1 encoding off hides the AV1 group.

- **A browser-encoded AV1 rendition can be downloaded before it is uploaded.**
  The AV1 result card saves the `.mkv` the encoder produced, the same way the
  `.zmbc` result card saves its file; the `.zmbc + .meta.json` action stays
  `.zmbc`-only, since that sidecar describes a `.zmbc`.

- **`zmbc-inspect` reports the per-GOP detail, including how each keyframe was
  stored.** The `zmbc` report gains a GOP section: a roll-up of the GOP count,
  frames per GOP, keyframe-body bytes and compression, plus one row per GOP
  (frame range, per-GOP dimensions and pixel format, keyframe and delta bytes,
  stored vs uncompressed, ratio) — and, per GOP, whether the keyframe body was
  stored PNG-Sub filtered (`SUB`) or as raw pixels (`raw`). That split is real
  and mixes within one file: the encoder builds both bodies for every keyframe
  and keeps whichever compresses smaller, and packed formats (RGB555/RGB565)
  have no planar body to filter, so they are always raw. The same data is in
  the `--json` report (`gops` / `gop_summary`) and the one-line stderr summary
  (`N GOP(s) [X SUB / Y raw]`). `zmbc-inspect zmbc <file> --gops` prints that
  table as fixed-width lines on stdout and writes no report — for scanning a
  capture (`| grep SUB`) or sorting it by ratio.

- **A video keeps its watch URL when its rendition is replaced.** A
  recompression publishes new bytes, and when it changes the container
  (`.zmbc` → AV1 `.mkv`) the object key changes with it — which used to mint a
  new video id, so every existing link broke. `POST /api/upload-complete` now
  accepts an optional `replace_id` (the `#/watch?id=` key): the new rendition
  inherits the video's id, short id, owner and attribution, the replaced rows
  are dropped and its objects move to `trash/`, and the video stays at the same
  watch URL. The watch page mounts its player from the catalog's `media_type`
  (`/api/resolve` now returns it) instead of sniffing the URL's extension, and
  `#/watch?id=…` — the id-based link — resolves the video's current rendition;
  the `.mkv` suffix remains only the fallback for a bare media URL that has no
  catalog row.

- **`ZMBC_DEBUG` keeps the upload trace in a built bundle.** An upload that
  never finishes had nothing to diagnose it with: `dbg()` was a no-op outside
  `vite dev`, and the encode Web Worker — where the encoder actually runs —
  cannot read `localStorage` to opt in. Setting `ZMBC_DEBUG` to a truthy value
  at build time now emits the `[upload]`, `[encode-worker]` and `[av1]` lines
  (per-GOP progress, worker count, phase timing) in production builds too.
  Unset by default; the page-side `localStorage["zmbc-debug"] = "1"` opt-in
  still works on its own.

- **The browser's AV1 encoder detects integer-scaled captures.** A DOSBox
  capture is often an integer zoom of the game's real framebuffer — a 640×400
  recording of a 320×200 screen is four times the pixels, and the AV1
  rendition used to spend four times the bitrate on detail the game never had.
  Before encoding, every source file's keyframes are scanned for one: each
  keyframe votes for the largest integer factor (2–4×) whose blocks are uniform,
  a solid keyframe abstains, a factor is only taken when its base is a size a
  framebuffer could be, and the **smallest** factor any keyframe exposes wins.
  The file is then coded nearest-neighbour at that base in both AV1 encoders
  (Chrome's WebCodecs and the bundled WASM rav1e), the Matroska track is that
  size, and the upload page reports the detection — the progress line says
  *Detecting integer scaling…* while the keyframe pass runs, and the resolution
  cell shows `512 × 384 → 256 × 192 (2× integer scale)`. There is no
  DOS-resolution whitelist: an 800×600 capture of a 400×300 framebuffer is
  detected like a 640×400 one of 320×200. The scan decodes each file once more,
  up front, so an integer-scaled capture costs a few extra seconds and saves
  most of the encode.


- **A modification trail.** Migration `0013_audit_log.sql` adds `audit_log`:
  one row per change — upload, metadata edit (per-field old → new), visibility,
  delete (with the trashed keys), admin and account actions — readable at
  `GET /api/admin/audit` (admin-only, optional `?key=` and `?limit=`) and in
  the admin panel's new **Activity** tab, which lists who changed what, when,
  with the fields that changed, filterable by action type and by video key.
  The admin panel also gains a read-only page per video (`#/admin/video?key=`):
  its catalog facts, a link to every object that shares its stem (media,
  thumbgrid, poster, `report.json`, `.meta.json`), and that video's own trail.
  The page also renders the video's encoding report inline: where the capture
  came from, the codecs and compression settings, and the per-GOP table
  (offset, size, frames, duration, bitrate, share) with its summary.
  Recording is best-effort: a failed row never fails the operation it records,
  and rows older than 180 days are pruned by the daily job. Operators sharing
  the D1 catalog (e.g. a catalog poller) append their own entries with the same
  shape. **Apply the migration** with
  `npx wrangler d1 migrations apply <database> --remote`.


- **The AV1 player's F1 overlay reports whether it kept up.** The Performance
  tab gains **Dropped frames** — frames the pacer superseded because a newer
  one was already due, the number a viewer calls a stutter — and **Buffer
  ahead** (decoded video waiting for the playhead, in seconds and frames),
  plus a **buffer-health plot** of the last 2.5 minutes: the buffer depth over
  time with a red tick where frames were dropped and the read-ahead budget as
  its full scale. The trace is sampled while the video plays, not while the
  overlay is open, so a dip is still visible after it recovered.

- **Uploads check the quota before they start, not after.** The upload page
  asks the Worker whether the signed-in user may upload *before* it begins an
  AVI transcode or the `.zmbc`/`.mkv` PUT, and refuses up front with the limit
  that was hit and when it resets — instead of failing at `upload-complete`
  once the encode and the transfer are done. The pre-flight
  (`POST /api/auth/upload-ok`) is read-only: it reports on the same hourly and
  daily counters the presign call enforces without spending one, so asking
  does not shorten a quota. A pre-flight that cannot be answered (offline,
  timeout) never blocks an upload; presign remains the enforcing check.

- **Uploads show a time remaining and land with an encoding report.** The
  upload page's progress line estimates what is left of the encode and of the
  upload, and every upload stages a  `<stem>.report.json` beside the video: the source capture(s) and their probe
  results, the codecs and compression
  settings used, and one entry per GOP (offset, size, frames, duration,
  bitrate, share of the file) with a summary. The studio's Video Info card
  links to it for a `.zmbc` it can see. The Worker signs it beside the video
  (`POST /api/presign-upload` with `kind: "report"`, capped at 4 MiB) and
  never reads it back for catalog fields.

### Changed

- **The `incoming/` staging backstops are gone.** Nothing writes that prefix
  any more, so the three pieces of machinery that existed for it are retired:
  `cf-media-hardening.sh` no longer installs the `lowres_incoming_expiry` R2
  lifecycle rule, the dev bucket policy no longer denies reads under it, and
  the daily cron no longer sweeps it (the scheduled run is down to D1 pruning
  plus the operator report). Objects an older release left there are left
  alone — a one-off lifecycle rule or a manual delete clears them.
- **An upload goes straight to the bucket.** A presigned URL now signs the
  object's final key, so the browser PUTs the video, its thumbnails, its
  encoding report and a retained source capture directly where they are served
  from — no byte of an upload passes through the Worker. `upload-complete`
  therefore validates the object already at its final key (re-reading the
  metadata, so a second PUT during validation is refused rather than
  catalogued) instead of copying a staged object into place, and a refused
  upload is deleted at its final keys. The `incoming/` staging prefix and the
  copy that published it are gone.
- **A retired rendition moves inside the bucket.** Retiring an object — a
  delete, or the rendition a replacement superseded — is the one operation
  that still copies, and it copies the largest object a video has. A bucket
  binding has no copy of its own, so the move streamed the whole object
  through the Worker. With `R2_SERVER_SIDE_COPY` on (set in `wrangler.toml`),
  the bucket's own S3 endpoint performs the COPY and no video byte passes
  through the Worker. R2's COPY implements no `x-amz-copy-source-if-match`, so
  "retire exactly the bytes that were there" is enforced by re-reading the
  source once the copy has run: an object that changed meanwhile has its copy
  deleted instead of kept. A failed or misconfigured S3 path falls back to the
  streaming copy and logs it, so a wrong endpoint costs speed rather than a
  delete that cannot retire.
- **Operator-forced transcode settings no longer come with a note.** When
  `ZMBC_TRANSCODE_FORCED` hides the settings UI on `#/encode` and the upload
  portal, the rows are simply gone; the "Settings locked by the operator"
  paragraph is no longer rendered on either page.
- **AV1 encoding picks 4:4:4 or the WASM encoder by capability.** The upload
  page used to choose its AV1 video encoder from the browser's user agent. It
  now probes the WebCodecs encoder itself, with the config it would encode
  with: when that encoder can produce 4:4:4 (High profile, single-pixel chroma
  preserved) it is used, and when it cannot the encode runs the bundled WASM
  rav1e encoder instead — also 4:4:4, on the CPU and single-threaded — with
  the upload page saying so while it runs. A browser with neither keeps the
  4:2:0 WebCodecs fallback, and the encoding report records which encoder
  produced the file.
- **An upload's `.zmbc` defaults to Opus at 128 kbps.** The upload portal's
  built-in transcode default drops from the 256 kbps ceiling to 128 kbps, the
  same rate the encode page's Opus switch and the server-side recompress use. Set
  `ZMBC_TRANSCODE_DEFAULTS`/`ZMBC_TRANSCODE_FORCED` with a different
  `opusBitrate` to keep a higher rate on a deployment.
- **The upload portal transcodes a high-bitrate capture to AV1 by default.**
  The input-bitrate rule used to be opt-in (`ZMBC_AV1_ENCODE`) and its
  threshold a code constant; it now applies unless a deployment turns it off,
  and the threshold is configuration. An AVI whose source video bitrate is at
  or above `ZMBC_AV1_THRESHOLD_BPS` (default 2 Mbps) is encoded as the HQ AV1
  + Opus Matroska rendition, and a `.zmbc` that still comes out over
  `ZMBC_AV1_BUDGET_BYTES` is replaced by one, as before. Set
  `ZMBC_AV1_ENCODE=0`/`false`/`no`/`off` to go back to lossless-only: the
  bitrate rule then selects nothing and the over-budget switch is off, so a
  capture that AV1 would have taken is transcoded to `.zmbc` like any other —
  including in a browser with no WebCodecs AV1 encoder, where the transcode
  used to be disabled. The AVI transcode itself still defaults to zstd
  **level 6** with **Opus at 128 kbps** rather than the delivery-grade
  settings, because the encode is the slow half of an upload; a deployment
  that wants the smaller file keeps forcing settings with
  `ZMBC_TRANSCODE_FORCED`.
- **The upload page keeps the original `.avi`.** A transcode can now store the
  capture it was made from beside the rendition, so the encoding can be redone
  later (a lower bitrate, a newer AV1 encoder) without asking the uploader for
  the file again. The "Keep the .avi" box is on by default; for an upload
  joined from several AVIs it keeps one object per part. The Worker signs it
  only as a sidecar of a video the caller owns
  (`POST /api/presign-upload` with `kind: "source"`, capped at 2 GiB rather
  than the 1 GiB rendition cap) and it lands at `<stem>-source.avi` /
  `<stem>-source-<n>.avi`; a replacement or a delete
  moves it to `trash/` with the video, and the bucket sweep counts it as
  registered rather than an orphan. Nothing serves it to a reader.
- **The upload transcode reports audio and video progress separately.** One bar
  could not describe both passes of an AVI transcode: the Opus pre-pass runs at
  roughly playback speed while the video pass recompresses every frame, so the
  combined bar used to sit at 50% a couple of seconds in and then crawl for the
  rest of the encode. The upload page now shows an **Audio · Opus** bar and a
  **Video · ZMBV → zstd** bar, each with its own percentage, and the video pass
  gets nearly all of the overall bar. `encode-worker.ts` reports the fraction
  within the current pass (`phaseProgress`) alongside the overall `progress`
  that the bar and the time estimate use.
- **A capture with no audio stream transcodes as a silent `.zmbc`.** Opus needs
  audio frames to hand `AudioEncoder`, so a silent AVI failed with "carries no
  audio chunks" once Opus was the default — from the portal and from `#/encode`,
  where a forced Opus setting did the same. The codec setting now picks how a
  capture's audio is written, not whether audio exists: a source with no audio
  stream goes through the no-audio path, and the upload page leaves the audio
  bar out.
- **The upload portal asks for a sign-in before it renders.** Without a session,
  `#/upload` shows the sign-in gate and leaves the portal out entirely ("Back"
  returns to browse). The Worker already refused the presign, the completion and
  the quota probe without a session, so the old flow let a guest pick a file,
  sit through a transcode and be turned away at the last step.
- **A built app with no `ZMBC_API_BASE_URL` talks to its own origin**, which is
  what the docs always said it did. A build emitted no API base at all, so a
  same-origin deployment (a Pages Function, a reverse proxy, `vite preview` in
  the local stack) failed sign-in with "API base not configured";
  `zmbc-config.js` now sets `window.location.origin` unless the variable is set
  explicitly.

- **Rate limits no longer apply to an admin.** An admin — the `users.admin`
  row read on that very request, never the JWT claim, so a demotion takes
  effect with the next request — is exempt from the upload quotas
  (`POST /api/presign-upload` and its `upload-ok` pre-flight: the 6/min burst
  and the 10/hour + 50/day counters), from the public catalog GET limiter and
  from the registration limiter. The last two know the caller only when one
  presents a session, so anonymous traffic pays no extra lookup and its brake
  is unchanged. **Login stays throttled for every account, admins included**:
  the role is only known after the password verifies, so exempting it would
  exempt every guess at the admin password. The retired `ADMIN_RATE_LIMIT`
  binding is gone from `wrangler.toml` — it keyed its bypass off a test-only
  actor and so never applied in a deployment.

- **The database is the catalog; `manifest.json` is gone.** Browse, watch and
  studio always read `GET /api/catalog` (the Worker's D1). The static-manifest
  fallback, its dev proxy, the bundled `public/manifest.json` and its schema are
  removed, and a video is listed the moment its row is written.
- **Uploads always go through the Worker** (presign → PUT → `upload-complete`),
  which writes that row, so an uploaded video appears in browse. The presigned-POST
  relay path and `ZMBC_DISABLE_WORKER_UPLOAD` are removed.
- **Local development keeps videos in the bucket too.** The API Worker speaks
  S3 to the dev stack's own object store (`worker-ts/src/s3.ts`): presign signs
  the browser's PUT against RustFS, `upload-complete` validates the object
  where the browser put it, and the dev server serves media from there. A
  Worker-local storage simulation (and the `PUT /api/dev-upload` route that
  fed it) is gone, so what the page uploads is what the
  bucket shows. `POST /api/presign-upload` answers `503` when no bucket is
  configured instead of failing mid-upload.

### Fixed

- **A large upload no longer looks like an API that never answered.** The
  upload page gave `POST /api/upload-complete` the 15 s presign budget, while
  the Worker could still be copying a 1 GiB rendition out of staging — and a
  retained source capture, which can be 2 GiB, on top of that. The browser
  aborted a request that was working. `upload-complete` now has its own
  five-minute deadline, and the work that is best-effort by design — retiring
  the rendition a replacement superseded to `trash/` — runs after the response
  in `waitUntil` instead of in front of it.

- **A browser-encoded `.zmbc` records the compression level that produced
  it.** The encoding report's `compression_level` was `null` whenever the
  portal had not performed the encode itself: a `.zmbc` uploaded directly has
  no form settings to report from, and the page's own Zlib transcodes had no
  level to name because the wasm encoder pins zlib at 6. The web encoder now
  stamps `compression` / `compression_level` into the META chunk it writes, and
  the portal reads that stamp back for a passthrough upload (ignoring it when
  it names a different compressor than the header's); its own transcodes
  report the Zstd level from the form and 6 for Zlib. The keys are listed in
  `docs/FORMAT.md`.

- **A display slower than the video is no longer reported as a pacing fault.**
  A 70 fps capture on a 60 Hz screen has to drop about one frame in seven;
  those drops used to show up as "late" ticks and resyncs even with zero
  decoder drops. The player now measures the display's refresh rate, counts
  those skips separately ("N dropped by the 60 Hz display"), and takes its
  frame grid from the vsync-aligned timestamp so the skips fall in an even
  pattern instead of irregular double-skips.

- **High-bitrate `.zmbc` files play without a hitch at every GOP boundary.**
  The next GOP is now decompressed in the decode worker while the current one
  is still playing, so crossing the boundary no longer waits on a whole-GOP
  zstd pass (about a quarter of a second for a 50 Mbps file). The compressed-GOP
  cache is also sized from the file's largest GOP instead of a fixed 24 MiB,
  which used to hold less than one block of such a file and evicted blocks
  the prefetch had just fetched.

- **A failed upload names the host that failed.** An upload talks to two
  origins — the API and the storage host its presign names — and everything
  after the presign used to surface as `Network error during upload`. The
  result card now names the storage host and lists what to check (the name does
  not resolve here, the connection is refused, or the host does not allow the
  page's origin), reports a host that answered and refused the bytes as
  `HTTP 403` instead of as unreachable, and reports an unreachable API as the
  API — not as the storage.

- **A local Worker whose public host only the browser can resolve completes
  uploads.** The dev stack's `PUBLIC_HOST` may be a name only the browsing
  machine knows (a `.local` alias, a hosts entry on that machine), and the
  Worker was using it for its own S3 calls too: `getaddrinfo(): DNS lookup
  failed` inside workerd turned every `upload-complete` into a `500` after the
  browser had already staged the file, while the browser's PUT to the same
  unresolvable name surfaced as a CORS/network error with no status. The
  Worker now fetches the bucket at `R2_ENDPOINT_INTERNAL`, which the local
  stack sets to `http://localhost:9000`, and the presigned URL still names
  `R2_ENDPOINT` for the browser. Unset, both use the one endpoint, as a
  single-endpoint deployment (R2) does.
- **Captures larger than 1 GiB no longer lose their tail.** A writer that
  splits an AVI into OpenDML `RIFF AVIX` segments (ffmpeg does, past the RIFF
  size limit) had everything after the first segment ignored: the encode
  stopped at the end of the first `LIST movi`, so the `.zmbc` was missing the
  rest of the video and the audio that went with it. The demuxer now continues
  into each following segment, and a browser Opus upload of such a file no
  longer fails with `GOP packet table(s) supplied but the pass-1 count is …`.

- **AV1 encoding is actually parallel now.** GOPs were handed to workers
  round-robin, but each worker accepted only 4 frames at a time, so the feed
  stalled on one worker while the others idled (effectively one thread). A
  worker now takes a whole GOP, within a queued-frame budget of at most 192 MiB
  (less on devices that report little RAM), and the software (wasm) encoder
  uses up to 6 workers, never more than one per GiB of device memory.

- Multi-file AV1 uploads encoded with parallel workers could encode a later GOP
  of a smaller file at the previous file's size: every keyframe now carries its
  video mode to the worker.

### Added

- **New look, bigger picture ("Signal").** The watch page and the players now
  use the whole window for the video: back, title, scrubber (with its
  thumbnail preview), transport, volume, scale, aspect and CRT float over the
  picture and fade after 2.5 s idle while playing (they stay up when paused).
  Notes float with them; the GOP strip is replaced by the scrubber preview.
  The site gets one neutral ground with a single blue accent, Space Grotesk
  and JetBrains Mono, in light and dark.

- Every accepted upload is catalogued, including an AV1 `.mkv` with no
  thumbgrid (it gets a plain card): what you upload, you can find in browse and
  watch.
- A video you just uploaded now shows up in the browse page right away: the
  page forgets its cached catalog after a successful upload, and the catalog
  API accepts `?fresh=` to skip its ~30 s edge cache and refresh it.

- **Parallel wasm AV1 on Firefox.** The upload page's wasm rav1e encoder now
  runs one GOP per worker, and the player's wasm dav1d decoder spreads GOPs
  over up to four workers (frames still present in order); the colour
  conversion moved off the main thread, and the decoded-frame read-ahead is
  capped in bytes.

- A production can carry optional free-form notes, shown in a scrollable block
  under the watch player. Notes are plain text (line breaks preserved) and
  published through the catalog API and manifest like any other metadata.
- Drop several `.avi` captures on the upload page to join them, in file-name
  order, into one video. Each file keeps its own resolution (and, for `.zmbc`,
  pixel format and frame rate): a `.zmbc` stores it per GOP, an AV1 rendition
  starts a new GOP with a new sequence header at each file. Audio must match
  across the files. The players follow each GOP's size and aspect instead of
  stretching a smaller GOP to the largest size. The upload page lists every
  file's name, size, resolution, frame count, framerate, duration and bitrate,
  alongside the joined summary.

### Changed

- The browser AV1 encoder now converts with BT.709 full-range colour and tags
  the stream (primaries, transfer, matrix, range), so players no longer guess
  a different matrix and shift colours. Previously encoded AV1 renditions keep
  their old colour data until re-encoded.
- The upload portal accepts `.mkv`: an AV1 + Opus MKV uploads as it is
  (nothing is read or transcoded in the browser), and the result card says
  it was checked and stored rather than that it is playable.
- Edit-metadata, Studio and Upload controls are hidden until you sign in.
- The nginx-based deployment moved to `examples/self-host/` as a community
  self-hosting example; the supported deployment is the Cloudflare Worker
  (`worker-ts/`) plus Cloudflare Pages.
- Local benchmark scripts moved to `scripts/bench/`.
- The integer-zoom detector binary is found through `ZMBC_INTEGER_ZOOM_BIN` or
  `PATH` instead of a hard-coded home-directory path.
- The encode farm encodes AV1 with `libsvtav1` at 10-bit 4:2:0
  (`yuv420p10le`) by default — roughly 4× faster than `libaom-av1` (which stays
  selectable for 4:4:4 pixel art), and the extra bit depth cuts banding on the
  gradients a lossy pass introduces.
- The browser AV1 encoder now writes 8-bit 4:4:4 (High profile) at quantizer 8
  instead of 8-bit 4:2:0 against a bitrate target: single-pixel chroma in pixel
  art survives, and quality no longer falls as a capture gets longer. 10-bit
  AV1 encode is still unavailable in Chrome's WebCodecs encoder.
- The browser's AVIF thumbgrid encode runs at speed 8 instead of 4 (quality
  95 unchanged): a long capture's contact sheet now takes seconds, not a
  minute, and no longer pins a core after the video pass.
- Firefox plays 8-bit 4:4:4 AV1 renditions with a bundled dav1d (wasm) decoder,
  since its WebCodecs decoder rejects AV1 profile 1; the player says so in its
  status line and details overlay. Other browsers still decode natively.
- Fixed pure red and pure blue being encoded with wrapped chroma (256 → 0) in
  the browser AV1 encoder.
- Firefox encodes AV1 with the bundled wasm rav1e encoder (8-bit 4:4:4, High
  profile, same constant quantizer as Chrome) instead of its slow, 4:2:0-only
  WebCodecs encoder. The upload screen and progress bar explain that this is
  software encoding and will take longer than Chrome/Chromium.
- Firefox's WebCodecs AV1 encoder is slower and lower-fidelity than Chrome's
  (it ignores quantizer mode and undershoots the bitrate ceiling), so the
  pre-encode note recommends Chrome/Chromium where visually lossless AV1
  matters. The encoder still gets a 2.5-bits-per-pixel target as a fallback.
- The browser AV1 encoder spreads video encoding across Web Workers (one
  `VideoEncoder` per worker, one whole GOP per assignment, up to four workers;
  the count is cores minus two, so the upload page's encode worker and the page
  itself keep a core), so the upload page uses the machine's cores instead of a
  single thread. Chunks
  are muxed back in timestamp order, so the file is the same stream; if fewer
  than two workers can create an encoder (no worker-side WebCodecs, a hardware
  encoder that allows only one instance), the single-threaded encoder runs
  instead, before any frame is read.
- The upload page's AVI pre-transcode status is a checklist: the container type
  and each codec get a green ✓ when accepted, or a red ✗ on the item that made
  the file ineligible (with the parsed details still shown).
- The web platform's `.zmbc` upload renders its AVIF thumbgrid and
  browse-card poster *during* the encode pass instead of re-parsing the
  finished file for a second pass — the frames are already in memory, so the
  result is identical for less work. The direct-upload thumbgrid path is
  unchanged.
- An AV1 + Opus MKV produced in the browser is now **catalogued** instead of
  only stored: the encode pass samples keyframes as WebCodecs runs, composes
  the same fixed-geometry grid + 320×240 poster, and uploads them beside the
  `.mkv`; a rendition uploaded without a grid stays stored but unlisted.
- Integer-zoom (GOP-resolution) detection in the browser encoder no longer
  requires a DOS resolution: any 4:3-ish base at least 256×192 (e.g.
  800×600 → 400×300) is considered, so upscaled non-DOS captures are
  downscaled per GOP too. DOS candidates (640×400, etc.) are still confirmed
  against the exact base.
- The upload page picks the media type from the input video bitrate: below
  2 Mbps it produces lossless `.zmbc`; at or above it encodes the HQ AV1 + Opus
  MKV rendition up front and says so on the pre-encode screen, since a lossless
  `.zmbc` is sub-optimal at that bitrate. AV1 is encoded in the browser only —
  there is no server-side encoder — so where the browser has no WebCodecs AV1
  encoder (e.g. Firefox, Safari, or a non-secure origin) Transcode is disabled
  with an explanation instead of silently producing a `.zmbc`.

### Added

- The player's `#/admin` video table shows each video's **resolution and
  duration** alongside its file size and frame count.
- The upload portal can produce the **AV1 + Opus Matroska** rendition in the
  browser. When an AVI's `.zmbc` comes out over the served-size budget
  (`ZMBC_AV1_BUDGET_BYTES`, default 200 MiB), the page does not stop at the
  lossless file: the wasm encoder hands out decoded frames and their PCM one at
  a time, the browser's own WebCodecs encoders produce AV1 and Opus, and a new
  Matroska writer muxes them with a `Cues` index — so the rendition plays and
  seeks in the existing AV1 player. AV1 *encode* is not available in every
  browser (and WebCodecs needs a secure origin); the page feature-detects it and
  offers the oversized `.zmbc` with a warning where it is unavailable.
- The web player plays an **AV1 + Opus Matroska** rendition. `/player?url=…`
  sniffs the container's magic bytes and, when it is Matroska, demuxes it in the
  browser and decodes it with WebCodecs — our own range fetching, one `Cluster`
  per request, so a seek costs the spans we choose rather than the 21–29 % of
  the object a native `<video>` seek reads. A seek jumps straight to the
  rendition's own `Cues` keyframe index, so it lands on the nearest keyframe
  instead of walking the clusters before it. Same scrubber, scale/CRT controls,
  fullscreen and audio path as a `.zmbc`. Browsers with no WebCodecs AV1
  (Safari on devices without an AV1 hardware decoder) get a native `<video>`
  fallback with a note saying so. No server-side change: a `.zmbc` URL behaves
  exactly as before. F1 opens a details overlay with Video, Stream,
  Performance, Cache and Memory tabs: the derived AV1 codec string, geometry,
  audio track, seek index, frame render cost, buffer depth and bytes fetched.
- `zmbc-inspect thumbgrid` renders the same grid + card poster for an **AV1 +
  Opus Matroska** rendition as for a `.zmbc` (one 160×120 cell per AV1
  keyframe, fixed 8 columns, ≤ 64 cells, `--poster` for the 320×240 card). The
  container is sniffed from its magic bytes, never taken from the extension, so
  one command covers both formats; the AV1 path uses `ffprobe` for the
  keyframe timestamps and `ffmpeg` for one frame per sampled keyframe, then the
  same cell resampler as the `.zmbc` path — so the two grids match cell for
  cell. The keyframe count printed is what a caller records as `gopCount` for
  the fixed-geometry mapping.
- Upload an **AV1 + Opus MKV** (`zmbc-inspect container` checks the
  container, the video codec, the Opus audio track, the geometry and the
  duration; the Worker re-checks the same things from the object's head with
  a bounded EBML walk, and the relay does the same before storing it). This
  is the rendition for a capture too large to store losslessly: the browser
  captures the encode pass's keyframes for `<stem>-thumbgrid.avif` and
  `<stem>.thumb.avif` and PUTs them beside the rendition, and the Worker
  catalogues it once they have arrived. A `.mkv` that arrives without a grid
  is catalogued too: its card simply has no thumbnail until one is rendered
  for it, since nothing appears in the library without a card to show.
- `zmbc-inspect container <FILE>` — validate a Matroska upload (EBML magic
  and `DocType`, the declared Segment size, `Info` duration, and `Tracks`:
  AV1 video with real geometry plus an Opus audio track). Same accept/reject
  wording as the `.zmbc` `validate` path, and no `ffprobe`/ffmpeg needed.
- The catalog carries a **media type**: `catalog.media_type` in the D1 schema
  (`'zmbc'`, the default, or `'av1_mkv'`), exposed by `GET /api/catalog`.
  The public catalog view lists
  both kinds (migration `0010_catalog_public_media_type.sql`), so a
  catalogued AV1 rendition appears in the library and plays through the same
  watch page; browse/watch key off the `.mkv` URL. An absent value means
  `zmbc`, so existing manifests and rows need no backfill.
- `testdata/av1/` — small real-muxer fixtures (an AV1 + Opus MKV and the
  H.264 / VP9 / no-audio / wrong-container / truncated negatives) shared by
  the Rust and `worker-ts` test suites, so the two checks cannot drift.
- `worker-ts/scripts/dev-seed-admin.mjs` prepares the local database for a
  local API run: migrations plus one admin account, replacing a hand-run
  `wrangler d1 execute --remote` against production.
- `worker-ts/scripts/dev-seed-catalog.mjs` mirrors a `manifest.json` into that
  local database, so a local API run (which serves the catalog from D1) shows
  the contents of the local media store.

### Fixed

- Deleting a video from `#/admin` now moves the video and every sidecar to
  `{OBJECT_KEY_PREFIX}trash/`, keeping the uploader's `u/<user>/` folder, so a
  mistaken moderation action is recoverable instead of destroying the object.
  The catalog row and public listing still go away immediately, and a failed
  bucket move now reports an error instead of silently leaving the video live.
  Deleting an AV1 `.mkv` rendition also removes its grid and poster (the
  sidecar stem only stripped `.zmbc`).
- Sidecar uploads (`-thumbgrid.avif` / `.thumb.avif`) no longer reach the
  server-side grid generator: it asserted on the missing video temp file and
  returned 500 for every sidecar, which left browser-encoded AV1 renditions
  uncatalogued.
- Signing in on a staging/preview Pages deployment no longer answers
  `{"error":"origin verification failed"}`: the Pages Functions copy of the
  origin check rejects an `Origin` it did not enumerate, while the SPA and the
  API share that same `*.pages.dev` host. A request's own origin is now
  accepted (a browser cannot forge `Origin` cross-site), and the staging
  hostnames are on the allowlist too.
- Uploads through the presigned-POST relay (`backend/zmbc-s3-presign`,
  local dev and self-hosted studio deployments) authenticate again: the
  upload portal sends the relay's `Authorization: Bearer` token, read from
  the runtime config (`window.ZMBC_S3_UPLOAD_TOKEN`, which the local stack's
  dev server injects) and sent only to the relay's own origin. Since the
  token was dropped from the built bundle every relay upload answered
  `401 missing bearer token`.
- The Studio thumbgrid picker now loads the grid from the media host instead of the site origin.
- A failed catalog load no longer draws the "Catalog offline" page over a view you already navigated to.
- `ZMBC_API_BASE_URL` reaches the dev server's runtime config, so `vite dev`
  can be pointed at a local API the same way a build is.
- An AV1 `.mkv` uploaded through the presigned relay keeps the thumbgrid and
  poster the browser produced: the relay returns the same sidecar grant as
  for a `.zmbc`, accepts `<stem>.thumb.avif`, and validates the grant against
  either `<stem>.zmbc` or `<stem>.mkv`. The grid and poster used to be
  rejected `403`/`400`, so the rendition stayed unlisted. When no grid is
  staged, the relay renders one server-side.

### Removed

- The unused server-side thumbnail-sheet crate.
- Internal planning notes, release checklists, one-off probe scripts, unmaintained
  bats tests and test videos that no test read.

### Security

- API: `GET /api/catalog` uses the first value of a repeated query parameter,
  matching its edge-cache key, so `?id=A&id=B` can no longer cache B's answer
  under A.
- API: login and register read a size-capped body, reject emails over 254
  characters, and only record a registration rate-limit hit after the captcha
  passes.
- API: an unauthenticated `GET /api/auth/me` no longer clears the session
  cookie, so a cross-site link cannot log users out.
- API: upload filename stems are capped at 200 characters.
- CI: third-party actions are pinned to commit SHAs, `wasm-pack` is installed
  from a checksummed release, and the main workflow runs with read-only
  repository permissions. `.env` and `.dev.vars` files are git-ignored.
- Frontend dependencies: both web packages clear every npm advisory. `vite`
  (dev-server advisories in 8.0.0–8.1.5, including serving files outside
  `server.fs.allow`), `vitest`/`@vitest/mocker`, and the transitive `undici`
  (via `jsdom`), `nanoid`, `source-map-js` and `postcss` are moved to patched
  releases — the transitive ones pinned with `overrides` — so `npm audit`
  reports nothing at any severity.
- API: `hono` moves to 4.13.x, closing the moderate advisory the previous
  range carried.
- Rust dependencies: `zstd` 0.14 and `libc` 0.2.191, and the yanked
  `clipboard-win` 5.4.1 (via `arboard`) is replaced by 5.4.3. The three
  unmaintained `zbus_names`/`zvariant` notices from the desktop player's
  accessibility stack are accepted in both audit gates and documented, since
  every crate in that stack is already at its newest release and `zbus` 6
  cannot be selected until accesskit ports to it.
- Tooling: npm 10.9.8 — the version bundled with Node 22 — cannot re-resolve
  the frontend trees at all: it crashes in arborist's peer-set walk while
  handling `jsdom`'s optional `canvas` dependency, which also breaks
  `npm update` and `npm audit fix` for anyone touching those manifests. The
  CI workflows and `scripts/dev/setup.sh` / `up.sh` now install with npm 11,
  and the GitHub Actions and Rust cache pins are at their current releases.
- Tests: the streaming e2e helpers match `.zmbc` requests on the URL pathname
  instead of the whole URL, so a watch page opened as `/watch?url=…zmbc` is no
  longer fulfilled with the video's bytes and downloaded; the GOP-boundary
  spec pauses with Space, which works once idle chrome hides the controls.
  The three load-sensitive measurement specs — excluded from CI but exercised
  locally — run again.

## [0.3.0] - 2026-10-08

### Added

- **Web player:** pixel-aspect correction — 320×200 now plays at 4:3 instead of
  16:10 — with a remembered 4:3 / 1:1 toggle.
- **Web player:** a rewritten CRT tier (Scanlines, Shadow Mask, Aperture Grille,
  Slot Mask, Arcade) rendered in one source-space pass, and a new CRT Deluxe
  tier with nine platform presets, warp, bloom, chromatic aberration, composite
  artifacts, noise, flicker and ghosting, tuned with Details / Wear / Curvature
  sliders. A new Smooth scaling mode joins the existing ones; `S`, `A` and `C`
  cycle scaling, aspect and CRT, and all three choices are remembered.
- **Web player:** render and presentation timings plus a frame-budget meter in
  the details overlay, and a console performance profile (silence it with
  `?perf=0`) that can be pasted into bug reports.
- **Web platform:** user accounts with unique usernames (2–32 characters,
  case-insensitive), a sign-in button on every view, and the upload portal and
  metadata studio on the public site for signed-in users.
- **Web platform:** uploads go straight to object storage through presigned
  URLs from the API, accept files up to 1 GiB, refuse an identical re-upload
  and offer "Upload another" when done.
- **Web platform:** the upload page renders the per-GOP AVIF thumbgrid in the
  browser for both AVI transcodes and direct `.zmbc` uploads, so thumbnails
  exist as soon as the upload lands; the encode page previews it and can
  download it.
- **Web platform:** browse cards show a small 320×240 poster
  (`<stem>.thumb.avif`) and load the full thumbgrid only on hover or focus;
  a 96-card page drops from about 35 MB to 2–3 MB transferred.
- **Web platform:** an `#/admin` operator panel (users, videos, stats) for
  administrators; the app version is shown in the settings popup.
- **API:** a daily scheduled report that checks every stored object against
  the catalog (orphans and missing videos), digests new users, videos and
  removals, emails it through Cloudflare Email Routing and shows it on the
  admin Stats tab. It only reports; it never deletes.
- **API:** the whole public catalog in one edge-cached request with an ETag,
  plus exact `?id=` and `key=` lookups.
- **API:** optional Cloudflare Turnstile captcha on registration.
- **Inspector:** `zmbc-inspect thumbgrid --poster` writes the browse-card poster.
- **Tools:** `scripts/zmbv-to-av1.sh`, a lossy ZMBV+PCM AVI → AV1+Opus Matroska
  transcode for sharing (about 20× smaller than lossless).
- **CI:** the database schema ships as numbered migrations applied before each
  API deploy, and the API deploys automatically from `main`.
- **CI:** whole-file decode, AVI and ZMBV fuzz targets; all six fuzz targets run
  in CI.

### Changed

- **Encoder:** 25–40% faster — one zstd context is reused for the whole run,
  each GOP is compressed once at the target level and the keyframe pre-filter
  trial runs at a fast level. Output frames are bit-identical.
- **Encoder:** `encode --from-zmbc` re-encodes GOP by GOP, cutting peak memory
  by up to 8× (e.g. 2.5 GB → 0.3 GB) with byte-identical output.
- **Encoder / player:** `verify`, seeking and the desktop player decode frame by
  frame instead of holding a whole GOP (`verify` peak memory e.g. 385 → 81 MB).
- **Web player:** the decoder steps frame by frame from an open stream instead
  of replaying from the start of the file, and reuses one frame buffer instead
  of allocating per frame.
- **Web player:** faster rendering on low-end GPUs such as the Raspberry Pi 4
  (integer-scale fast path, opaque WebGL context, in-place texture updates, no
  per-frame layout reads). What is drawn is unchanged.
- **Web platform:** the settings gear sits in each view's header, navigation
  moved into the settings popup, and upload progress reflects the real work.
- Thumbgrid AVIF quality raised from 85 to 95.
- User ids are now short (`u` + 8 hex digits) and upload keys are
  `u/<user>/<6 hex>-<name>.zmbc`; existing users must sign in again.
- Published videos and thumbgrids are served with a one-day `Cache-Control`.
- The per-GOP size ceiling is 256 MiB in the API and the player (real
  high-entropy captures exceed 64 MiB).

### Removed

- The Rust Cloudflare Worker (`zmbc-worker`). The TypeScript Worker in
  `worker-ts/` is the only API.
- The four output-space CRT shaders and the `phosphor-rgb` preset, replaced by
  the new CRT tier (`slot-mask` is the closest successor).
- The canvas-based in-browser thumbgrid generator, replaced by the wasm AVIF
  renderer.

### Fixed

- **Encoder:** `encode --from-zmbc --audio-codec opus` skipped resampling, so a
  non-48 kHz source played about 8.8% fast with periodic silent gaps. Re-encode
  affected files.
- **Player:** files whose GOPs use different pixel formats now decode each GOP
  with its own format.
- **Web platform:** videos listed by the API failed with "No seek index found".
- **Web platform:** sign-in and account buttons were only styled on screens up
  to 400 px wide.
- **Web platform:** the studio failed to find videos with long storage keys and
  could save to the wrong key.
- **Web platform:** registration created a local mock account instead of an
  API account; the admin badge and revoke toggle never worked; lazy-loaded views
  could race or go blank; dev builds contacted the production API.
- **Web platform:** the details overlay's tabs did nothing, it rebuilt itself
  every frame while hidden, several rows froze, and the decode rate could show
  `Infinity fps`.
- **API:** uploads failed with "catalog write failed", long uploads expired
  before completion, and schema changes never reached the production database.
- **Format tools:** metadata JSON output is valid, and duplicate metadata keys
  resolve last-wins as the spec says.

### Security

- **API:** sessions use an HttpOnly, Secure, SameSite=Strict `__Host-` cookie
  instead of a token readable by page scripts; cookies only authenticate
  state-changing requests from allowlisted origins, and logout is server-side.
- **API:** passwords use PBKDF2-SHA256 at 100k iterations with the count stored
  per hash; older hashes are upgraded on the next login and out-of-range counts
  are rejected.
- **API:** uploads require a per-user grant for an exact key and size; the
  container is validated from its real header, index and CRC-32C values before
  it is catalogued; catalog writes are atomic; users cannot overwrite others'
  videos; moderation deletes remove the objects and block the key from reuse.
- **API:** the admin role is re-read from the database on every request,
  demoting the last admin is refused atomically, CORS uses an exact allowlist,
  error responses no longer leak internals, and taken usernames and emails get
  the same answer.
- **API:** login has no timing oracle, usernames cannot mix look-alike
  characters from different scripts, and public endpoints are rate-limited at
  the edge rather than with a database write per request.
- **API:** rate limits are per policy, so an abusive client trips one brake
  rather than taking a whole route down. (This release shipped an
  `ADMIN_RATE_LIMIT` binding meant to exempt admins, but its bypass keyed off a
  test-only actor and so never applied in production; the real exemption — the
  database-backed role, on the upload quotas — is in [Unreleased].)
- **API:** a media-host hardening script adds `nosniff`, forces download of
  non-media types and expires abandoned staged uploads.
- **Web platform:** a strict Content-Security-Policy on every delivery path,
  with inline scripts pinned by hash and no `unsafe-eval`.
- **Web platform:** escaped output for catalog metadata, pouët data, avatars and
  the featured carousel; the mock-auth code and its secret only exist in dev
  builds; the studio can only save to the site's own media origins.
- **Upload relay (self-host / local dev):** it only writes the expected file
  names with server-chosen content types and never overwrites an existing
  video, so the public upload token can no longer replace the catalog or plant
  HTML.
- **Decoders and parsers:** hardened against crafted `.zmbc` and AVI input —
  decompression-bomb caps (a zero cap no longer means "unlimited"), audio caps
  derived from each GOP's sample span, bounded allocations for chunks, AVI
  headers, ZMBV frames and RGBA buffers, CRC-32C checks in the web player,
  rejection of unknown per-GOP pixel formats and bad indexes, and an error
  instead of silent saturation for GOPs over 255 frames.

## [0.2.0] - 2026-08-18

### Changed

- **Breaking `.zmbc` format changes.** Files written by 0.1.0 cannot be read
  and must be re-encoded:
  - Every top-level block is a fourcc chunk (`name | length | CRC-32C |
    content`). Per-chunk CRCs replace the file-level stream CRC and trailer;
    the header is 36 bytes inside a `ZMBC` chunk.
  - The `ZIDX` seek index sits right after the header, so one read fetches
    header and index. Entries are 5 bytes (GOP size + frame count), GOPs hold
    at most 255 frames (the new default keyframe interval), and the header
    records the GOP count.
  - Each GOP carries its own dimensions, aspect ratio and (header flag bit 5)
    pixel format, allowing resolution and format changes mid-file.
  - Audio payloads are stored raw (header flag bit 6) instead of wrapped in a
    second zlib/zstd layer.
  - Opus audio is a per-GOP table of fixed-duration packets. The packet count
    now covers the encoder lookahead, so the last ~6.5 ms of each GOP is no
    longer lost (older Opus files still play, but keep the gap).
  - Tags live in a `META` chunk after the GOPs (null-separated `name=value`).
- **Encoder:** `--mode zlib|zstd` replaces `-m 0|1`; zstd is the default and
  zlib prints a deprecation warning.
- **Encoder:** integer-zoom detection votes per GOP on all of its frames
  (desktop and web), instead of guessing once from a sample.
- **Encoder:** thumbgrids are AVIF only, 8 columns of 160×120 cells, at most
  64 cells, with gamma-correct bilinear resampling identical in Rust and the
  browser. The `layout.json` sidecar and the `--thumbgrid-max-gops`,
  `--max-gops`, `--cols`, `--cell-w` and `--cell-h` options are gone.
- **Web player:** streaming opens with a single Range request, then fetches
  batches of at least two whole GOPs (1 MiB floor, 8 MiB cap); far seeks jump
  straight to the target GOP.
- **Web player:** decoding uses a bounded 16-frame window instead of whole GOPs
  (e.g. 29 MiB instead of 467 MiB at 800×600). Scrubbing backwards past the
  window re-decodes from the GOP's keyframe (roughly 50–400 ms).
- **Web player:** Opus audio decodes through the browser's WebCodecs
  `AudioDecoder`.
- **Web player:** canvas sizing accounts for padding and device pixel ratio, so
  integer scaling is pixel-exact on screen.
- **Web platform:** browse shows one 96-card page at a time, and the page and
  filters live in the URL.
- **Web platform:** videos have stable ids (`#/watch?id=…`) that survive renames
  and re-encodes; `?url=` still works.
- The local development stack launcher moved to `scripts/dev/up.sh`.

### Added

- **Encoder:** native ZMBV+PCM AVI decoding — DOSBox captures encode without
  ffmpeg, with output identical to the ffmpeg path.
- **Encoder:** Opus audio (`--audio-codec opus --opus-bitrate N`).
- **Encoder:** `--from-zmbc` re-encodes an existing `.zmbc`, including Opus
  audio and files with per-GOP formats and dimensions.
- **Encoder:** multi-input concatenation with `--loose-concat` (coerce inputs
  to the first one's spec) and `--multi-res` (keep each input's resolution).
- **Encoder:** `--force-keyframe <FRAME>` (repeatable), `--force-rgb888`, and
  `--zlib-level` / `--zstd-level` now honoured on every path.
- **Encoder:** per-GOP PAL8 auto-detection, tag stamping into the `META` chunk
  (`zmbc-encoder tags`), a Zoom column in `--report`, and a batch progress bar
  for multi-file runs.
- **Encoder:** `verify` checks Opus files correctly and warns about GOPs whose
  audio span is off (non-fatal).
- **Core:** a streaming GOP decoder that yields one frame at a time instead of
  decoding a whole GOP into memory.
- **Web player:** Padding and Integer + Smooth (sharp bilinear) viewport scaling
  modes, remembered across sessions.
- **Web player:** a tunable fetch policy (`?fetchFloor=`, `?fetchGops=`,
  `?fetchCap=` or the details-overlay editor) and a reworked details overlay
  with duration, bitrate, audio backend and GOP-boundary statistics.
- **Web platform:** a read-only public site deployed to Cloudflare Pages from CI.
- **Scripts:** `scripts/zmbc-concat.sh` for batch concatenation;
  `scripts/zmbc-encode.sh` runs jobs in parallel.
- **Project:** MIT / Apache-2.0 licensing, `CONTRIBUTING.md`,
  `CODE_OF_CONDUCT.md`, `SECURITY.md`, this changelog,
  `docs/ARCHITECTURE.md` with Mermaid diagrams, a pinned Rust 1.97.0 toolchain,
  and `cargo-audit` / `cargo-deny` in CI.

### Removed

- **Web player:** the pure-Rust wasm Opus decoder (slower than real time).
  Browsers without WebCodecs `AudioDecoder` play Opus files silently.
- **Web player:** the "Subpixel Grid AA" scaling mode; a saved preference for it
  maps to Integer + Smooth.

### Fixed

- **Web player:** clicks at every GOP boundary, noise and a ~1 s lag after
  seeking, and audio/video gaps at GOP boundaries.
- **Web player:** FLAC audio was silent in the streaming player.
- **Web player:** the player crashed on load in every browser (shader varying
  mismatch), and the canvas could grow past the window and push the controls
  off-screen.
- **Web player:** the leftmost and topmost pixel column was wrong at fill
  scales between 1× and 2×.
- **Encoder:** concatenated Opus files no longer fail `verify`.
- Internal panics on malformed input in eight places now return errors.

### Security

- GOP block allocations are capped by the bytes actually left in the stream.

## [0.1.0] - 2026-07-14

### Added

- The GOP-atomic `.zmbc` container: a self-describing header (pixel format,
  compression, audio codec, exact rational framerate, aspect ratio) followed by
  GOP blocks holding compressed video and one continuous FLAC stream per GOP,
  with per-GOP CRC-32C and a compact per-GOP seek index.
- `zmbc-core`: header, readers (including a seekable reader), the planar + zstd
  video codec for pal8, RGB555, RGB565, RGB888 and XRGB8888; builds for
  `wasm32-unknown-unknown`.
- `zmbc-encoder`: `pack`, `info` and `verify`, with a streaming one-GOP-at-a-time
  encoder fed by ffmpeg, aspect-ratio detection for DOS resolutions, integer-zoom
  detection and an HTML encode report.
- `zmbc-player`: an egui desktop player with seeking, volume control, an on-screen
  display and keyboard shortcuts.
- `zmbc-decoder-wasm` and the web players: a browse-and-watch site driven by a
  `manifest.json` catalog with deep-linkable `#/watch?url=…`, a minimal player,
  and a shared decoder/renderer library.
- `zmbc-inspect`: an analyzer that decodes `.zmbc` files into snapshot HTML
  reports.
- Conformance vectors for every pixel format plus a multi-GOP seek vector,
  three fuzz targets, a lossless round-trip end-to-end test matrix, CI and
  pre-commit hooks.

### Fixed

- Integer-zoom detection no longer downscales native 640×400 captures.
- Desktop audio: device sample-rate fallback, frame clock, resampler state,
  seeking and speed changes, channel handling and FLAC bit-depth parsing.

### Security

- Header dimensions are capped at 8192, all size math uses 64-bit arithmetic,
  GOP frame counts and index offsets are validated, and declared uncompressed
  sizes are checked against decoder output to stop decompression bombs.
