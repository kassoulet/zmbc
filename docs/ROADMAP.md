# Roadmap — zmbv.tv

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
| 2026-07-29 | — | Cargo.toml dependency path fix (`../../`→`../`) for `zmbc-encoder-wasm`; WASM encoder rebuilt (dev+release); E2E verification: `test_demo.avi` (320×240, 10 frames) and `minimal.avi` (4×1, pal8) encoded & play back in browser; vitest 131/131, cargo test ~380/380, clippy clean. |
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

**Status:** 3 active open + 1 deferred post-1.0
. –`[x]` closed entries were stripped from
this tier body on 2026-07-25; their closure narratives remain in the
`[current]:` audit-trail entries above as canonical archaeology
record. Pick up any time; and are gated on §B.2 (S3 bucket).

### Desktop player: ffmpeg-backed general player (NOT FOR NOW)

**Status:** [ ] open — Priority: Medium

**Two-phase plan:**

1. **Rename current `zmbc-player/` → `zmbc-player-minimal/`** — the
existing egui/eframe desktop player that decodes only `.zmbc` files via
`zmbc-core`. Serves as a reference implementation. Workspace `Cargo.toml`
and CI scripts need updating to reflect the rename.

2. **Create a new `zmbc-player/` that also uses ffmpeg as a decoding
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

### Giscus comments on web video gallery

**Status:** [ ] open — Priority: Medium.

Integrate [giscus](https://giscus.app/) — comments via GitHub Discussions —
into the `zmbc-web-player/` watch view.

**Setup:** Public repo, Discussions enabled, giscus GitHub App installed,
HTTPS on the web player host. Configure at giscus.app for the
`data-repo-id`, `data-category-id` mapping parameters.

**Deliverables:** Rendered comment thread under each capture; reactions
(👍 ❤️ 🎉) without page reload; pure client-side JS; setup documented in
CONTRIBUTING.md.

### Fourcc-chunked container — wrap all blocks in `[name / length / CRC32C / content]`

**Status:** [x] closed — Priority: High

Shipped 2026-07-25. See `[current]:` Fourcc-chunked container shipped
entry in the **Recently Landed** audit trail above for full details.

The design document below is preserved as a tombstoned reference for
archaeology; the implementation matched the design closely.

**Design summary:**

Replaced the ad-hoc per-block CRC strategy (global `stream_crc32c` in the
16-byte trailer + per-GOP `gop_crc32c` inside each `GopBlock` lead-in) with a
uniform **RIFF-inspired chunk wrapper** around every top-level block:

```
[ 4-byte fourcc name ] [ 4-byte length (u32 LE) ] [ 4-byte CRC-32C ] [ content (length bytes) ]
```

Four chunk types: `"ZMBC"` (header, serves as file magic), `"GOP\0"` (GOP
block), `"META"` (null-separated `name=value` metadata), `"ZIDX"` (footer
index with `"ZMBC"` sentinel). No separate trailer — the ZIDX chunk's
trailing `"ZMBC"` serves as the EOF identifier. Metadata is updateable
without invalidating video/audio payload CRCs.

**Removed:** `stream_crc32c`, `compute_stream_crc_via_walk()`,
`FooterIndexTracker::stream_crc`, `SeekableReader::computed_stream_crc()`,
report module's `stream_crc32c`/`stream_crc_verified` fields, GOP lead-in
`gop_crc32c` (32→28 bytes), header `metadata_size` (40→36 bytes).

**Added:** `ChunkHeader` type, `write_chunk`/`read_chunk` helpers, 14 chunk
unit tests, format auto-detection (`is_chunked()`/`read_auto()`), null-
separated `name=value` metadata format.

**Net overhead:** ~12 bytes per block (216 bytes for a typical 60s 60-fps
file with GOP size 256). ~4,370 insertions across 64 files.

**Key files:** `zmbc-core/src/chunk.rs` (new), `zmbc-core/src/{header,
footer,gop_block,metadata,reader,seekable,error}.rs` (updated), `zmbc-encoder/src/{footer_tracker,verify,cli,info}.rs`
(updated), `zmbc-decoder-wasm/src/{lib,decoder,legacy}.rs` (updated).

### Desktop player CRT shaders — platform-specific emulation for MS-DOS, Amiga, C64

**Status:** [x] closed — Priority: Medium (shipped 2026-07-27)

Implement GPU-accelerated CRT shader post-processing for the desktop player
(`zmbc-player/`), giving an authentic retro-CRT viewing experience for
demoscene captures. Three platform presets, each with independent details
and destruction levels.

**Platform presets:**
- **MS-DOS** (VGA monitor): 31 kHz, 0.28 mm dot triad shadow mask, thin scanlines, sharp RGBHV signal
- **Amiga** (Commodore 1084S): 15 kHz, 0.4 mm slot mask, clean scanlines, warm RGB with PAL 50 Hz flicker
- **C64** (Commodore 1702): 15 kHz composite, 0.6 mm coarse slot mask, thick soft scanlines, chroma artifacts & dot crawl

**Details axis** (low/medium/high): Controls mask precision, scanline sharpness, convergence accuracy.
- Low: Broad scanlines only
- Medium: Visible phosphor mask pattern + bloom
- High: Full per-subpixel mask, chromatic aberration, phosphor glow

**Destruction axis** (low/medium/high): Controls age-related degradation.
- Low: Subtle noise + vignette
- Medium: Colour drift, interference lines, ghosting (5-10% afterimage)
- High: Screen burn-in, geometry distortion, severe noise, chromatic aberration

**Implementation:**
- New `zmbc-player/src/crt.rs` module with `CrtRenderer` + `CrtPlatform`/`CrtDetails`/`CrtDestruction` enums
- 9 compiled GLSL programs (3 platforms × 3 details levels) via `#define`-based code sharing
- Frame accumulator FBO for ghosting + burn-in effects
- `egui::PaintCallback` overlay for GL post-process pass
- Keyboard shortcuts: `C` cycle platform, `X` cycle details, `Z` cycle destruction
- Full design spec at `docs/spec/CRT_SHADERS.md`  **Keyboard shortcuts:** `C` cycle platform, `X` cycle details, `Z` cycle destruction,
  `V` toggle intensity settings panel (10 per-effect sliders), `F1` debug dashboard
  (CRT preset/details/destruction/FPS impact), `Ctrl+D` stats-for-nerds overlay
  (CRT GPU overhead sparkline).

  **Scope:** ~400-600 lines across `zmbc-player/src/crt.rs`, `app.rs`, `ui.rs`, `main.rs`

**Cross-ref:** `docs/spec/CRT_SHADERS.md` (design specification)### Studio upload portal + S3 CDN

**Status:** [ ] open — Priority: Medium — Upload portal frontend shipped (`#/upload` route, drag-and-drop, progress bar, presigned POST, WASM header parsing, auto-redirect to studio). S3 CDN deployment gated on §B.2 (S3 bucket setup).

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

1. **Upload portal** (`zmbc-web-player/src/upload.ts`, `#/upload`):
   - Drag-and-drop `.zmbc` file upload with progress bar
   - Presigned POST to S3 endpoint
   - Header parsing via WASM decoder for file metadata display
   - Local IndexedDB fallback for offline/dev use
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
- Rust `object_store` crate for all S3 interactions (farm uploads, catalog
  generation). `object_store` provides a uniform async trait-based API across
  AWS S3, GCS, Azure, and any S3-compatible provider — no Python boto3.
- Upload portal uses presigned POST to the S3 bucket; falls back to
  browser's IndexedDB when no S3 endpoint is configured
- All `object_store` backends are interchangeable via endpoint URL

**Gating:** Requires §B.2 (S3 bucket setup) for the media store.
The upload portal can be designed/built independently with any S3-compatible
backend for local dev (e.g. MinIO).

**Scope note:** ~40-60 person-hours for Rust CLI + farm integration;
+20-30 for the web upload portal.

### Studio upload + AVI→ZMBC transcode-on-upload

**Status:** [x] closed — Priority: Medium (shipped 2026-07-28)

Extend the studio app (`#/studio` route) to allow users to upload `.zmbc`
files directly to a media storage bucket, and to transcode local AVI (ZMBV)
captures to `.zmbc` during the upload flow.

**Upload flow for existing `.zmbc` files:**
- Drag-and-drop zone (or file picker) accepting `.zmbc` files
- Upload to S3-compatible storage (same upload bucket as 's `zmbv-uploads`)
- Progress bar during upload
- On completion: write `.meta.json` sidecar, trigger catalog refresh,
  navigate to watch page
- File size validation before upload starts

**Transcode-on-upload flow for `.avi` (ZMBV codec) files:**
- Accept `.avi` files via the same drop zone
- Detect ZMBV codec stream via `probe_avi()` (reusing the existing WASM
  encoder probe from the `/encode` route)
- Show file metadata card (resolution, frames, fps, pixel format, audio info)
- Transcode in-browser using the existing `zmbc-encoder-wasm` Web Worker
  pipeline (`encode-worker.ts`), reusing the streaming GOP pipeline
- Show per-GOP progress during transcode
- On completion: auto-upload the resulting `.zmbc` to the storage bucket,
  then open the studio metadata editor to fill in title/author/description
  before finalising

**Architecture notes:**
- Reuses the existing WASM encoder worker (`encode-worker.ts`) from the
  `/encode` route — no new Rust code needed for ZMBV→ZMBC transcode
- Reuses the S3 upload infrastructure from (Rust `object_store` crate
  — CLI or farm subprocess)
- Upload bucket is shared with the farm pipeline output
- Metadata editing step uses the already-shipped studio metadata form
  (`studio.ts`)
- Transcode happens entirely in the browser (no server-side processing)
- Upload bucket must accept `.zmbc` and `.meta.json` files with appropriate
  `Content-Type` headers

**Gating:** (S3 bucket/upload infrastructure) must ship first for the
storage target. Transcode-only (download the result) can ship independently
of .

### Video visibility (public / private / unlisted)

**Status:** [x] Phase 1 shipped (2026-07-28) — type defs, studio UI, browse filter, encode default. Phase 2 (server-side enforcement) gated on §B.2. — Priority: Medium

Add a `visibility` field to video metadata (`public` / `private` / `unlisted`)
so captures can be hidden from the browse grid and direct discovery while
remaining accessible to anyone with the URL (unlisted) or restricted to
authenticated users (private).

**UI scope:**
- Visibility selector in the studio metadata editing form (radio group or
  dropdown alongside title/description)
- Filter chips on the browse page to show/hide private/unlisted videos
- Visual indicator on browse cards (padlock icon, "Unlisted" badge)
- Default: `public` for all existing videos (no migration needed)

**Data scope:**
- `visibility` field in `.meta.json` sidecar files
- `visibility` field in the local IndexedDB storage (`StoredVideo` type)
- `visibility` column in the farm's pipeline metadata

**Server/media scope (future, gated on §B.2):**
- S3 bucket policies to block public read on `private` objects
- Signed URL or token-based access for `private` videos
- Unlisted: no index listing but open URL access

**Non-goals (Phase 1):**
- No authentication / user accounts. `private` is a no-op without auth.
- No per-user access control lists. Just the three-tier visibility model.

**Gating:** Independent of §B.2 for the metadata + UI work. Server-side
enforcement (private ≠ no public read) is gated on §B.2 (S3 bucket policies).

---

## §C — Cosmetic / nice-to-have

**Status:** 2 open (§C.1, §C.2) + 1 shipped (§C.3). Last-priority parking lot. Pick up when there's time;
safe to scope down or drop if too-low-value.

### §C.1 Structured logging

**Status:** [ ] open — Priority: Low — explicitly deferred per user direction.
The migration scope (211 `eprintln!` sites across `zmbc-player`,
`zmbc-encoder`, `zmbc-encoder/tests`, `zmbc-core/tests`, `zmbc-inspect`,
`zmbc-decoder-wasm`, plus conformance / pal8 round-trip tests) was flagged as too
wide for the current release. The call remains in the ROADMAP until the
player gains a proper release workflow.

The project uses raw `eprintln!` for all diagnostics. When this lands,
add a lightweight logging facade (`log` + `env_logger` or `tracing`).
Becomes more relevant once (ffmpeg-backed desktop player) ships,
since ffmpeg diagnostics should go through a logging facade.

### §C.2 Metadata UX — title/author/date tags + default-screenshot keyframe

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

### §C.3 Use AVIF to store thumbnails / screenshots

**Status:** [x] shipped (2026-07-28) — Priority: Low

All 5 scope items delivered:

| # | Item | Status |
|---|---|---|
| 1 | Browser canvas → AVIF (`canvasToBlob`/`canvasToDataURL` with PNG fallback) | ✅ `image-format.ts` shipped |
| 2 | Desktop player screenshot (`write_avif_rgba` via `ravif`) | ✅ `screenshot.rs` + `ui.rs` shipped |
| 3 | Rust reports (`encode_avif_base64` via `ravif` in encoder + inspect) | ✅ `report/png.rs` + `render.rs` shipped |
| 4 | Farm output (`.thumb.avif` file generation + discovery) | ✅ `app.py` already ships `.avif` thumbnails |
| 5 | Storage format (`thumbnailMime` field on `StoredVideo`) | ✅ `storage.ts` already has `thumbnailMime` |

**Key files:**
- `zmbc-web-player-shared/src/image-format.ts` — `canvasToBlob()`, `canvasToDataURL()`, `isAvifSupported()`
- `zmbc-player/src/ui.rs` — `write_avif_rgba()` via `ravif::Encoder` (quality 85.0, speed 4)
- `zmbc-player/src/screenshot.rs` — `decode_to_png` supports `.avif` extension
- `zmbc-encoder/src/report/png.rs` — `encode_avif_base64()`
- `zmbc-inspect/src/render.rs` — `render_snapshot_avif()`, `encode_avif_base64()`
- `zmbc-web-player/src/simple-player.ts` — `exportPngSequence` uses `canvasToBlob()` (AVIF with PNG fallback)
- `zmbc-encode-farm/app.py` — writes `.thumb.avif` files

**Verification:**
- TypeScript: `tsc --noEmit` ✅ 0 errors, `vitest` ✅ 131/131 passed
- Rust: `cargo build -p zmbc-encoder -p zmbc-inspect` ✅ compiles with `ravif` + `rgb`

**Non-goals restated:**
- Existing `.png` thumbnails on disk are NOT converted — backward compat only
- AVIF is NOT used inside the `.zmbc` container — purely for sidecar assets
- AVIF adoption does NOT block §B.2 (thumbnail format is independent of hosting)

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
backend. Any provider supporting the S3 API works (MinIO for local dev, AWS S3, etc.).

Four pieces, treated as one entry because they ship together:

- **§B.2.a** Create an S3 bucket (`zmbc`) in the desired region.
- **§B.2.b** Generate S3 access key + secret key via the provider's console.
- **§B.2.c** Configure bucket CORS policy and public-read ACL.
- **§B.2.d** Deploy and validate end-to-end — upload `.zmbc` to S3 →
  nginx proxy → Wasm decode → WebGL render.

**Endpoint format:** `https://s3.REGION.example.com/BUCKET/...` (path-style)

**Web player hosting** is separate from the S3 bucket (not gated on this item).
The web player (nginx + Vite-built SPA) proxies media requests to the
S3 bucket or accesses it directly via CORS presigned URLs.

Cross-references: (upload portal writes to S3); (giscus
comments only need the web player host to have HTTPS — independent of
§B.2).

### §B.3 In-browser wasm encoder (custom Rust ZMBV decoder)

**Status:** [x] done — core crate, encode page (Web Worker, progress
callback, 14 e2e tests), audio metadata, theme consistency,
memory-limit warning, responsive CSS, flacenc wasm bugfix, favicon fix,
and keyboard shortcuts all shipped. The original ffmpeg.wasm approach
was replaced with a pure Rust ZMBV decoder (see architecture change
below).

**Architecture change (2026-07-22):** The original plan called for a
custom `ffmpeg.wasm-core` build with `--enable-decoder=zmbv` — a ~5 MB
wasm binary requiring Docker + Emscripten. Instead, we fork the existing
Rust ZMBV decoder (`zmbc-inspect/src/zmbv.rs`) + AVI RIFF reader
(`zmbc-inspect/src/avi.rs`) into a dedicated crate. This avoids ffmpeg
entirely:

```
AVI bytes → [AviReader (pure Rust)] → [ZmbvDecoder (pure Rust)] →
raw pixels in source format → [ZmbzEncoder (zmbc-core)] → .zmbc bytes
```

**Advantages over ffmpeg.wasm:**
| Metric | ffmpeg.wasm approach | Custom Rust approach |
|---|---|---|
| Wasm binary size | ~5 MB | ~1.3 MB (release) |
| Build complexity | Docker + Emscripten toolchain | `cargo build` (same as rest of workspace) |
| Browser threading | SharedArrayBuffer + COOP/COEP headers required | Web Worker (off-main-thread) + main-thread probe |
| Pixel format mapping | Rawvideo → must detect + convert | Raw pixels in ZMBV source format — direct input to ZmbzEncoder |
| New deps | ffmpeg.wasm npm package + custom build infra | None (all crates already in workspace) |

**What ships in each crate:**

**`zmbc-encoder-wasm/`** (4 source files, 19 unit tests, all passing):

| File | What it does |
|---|---|
| `src/avi.rs` | AVI RIFF reader with audio stream parsing. |
| `src/zmbv.rs` | ZMBV bitstream decoder with `raw_frame_ref()` / `palette_ref()`. |
| `src/encoder.rs` | Full pipeline: AVI demux → ZMBV decode → per-GOP encode → FLAC audio → .zmbc assembly. Accepts optional `&mut dyn FnMut(f64)` for per-GOP progress reporting. |
| `src/lib.rs` | `#[wasm_bindgen]` surface: `encode_avi()`, `encode_avi_with_progress()` (with JS callback), `probe_avi()`, `probe_avi_details() -> AviMetadata`. |

**Dependencies:** `zmbc-core`, `wasm-bindgen`, `flate2`, `byteorder`,
`flacenc`, `zstd` (all already in the workspace).

**What's shipped (2026-07-22):**

| Milestone | Date | Details |
|---|---|---|
| Rust crate + tests | 2026-07-22 | 19 unit tests passing; AVI demux, ZMBV decode, ZmbzEncoder re-encode, FLAC audio |
| `wasm-pack` build | 2026-07-22 | Release ~1.3 MB, dev ~1.4 MB. Exposed as `zmbc-encoder-wasm` NPM-style dep in `zmbc-web-player/` |
| `/encode` route + page | 2026-07-22 | Hash router, drag-drop zone, file metadata card, settings panel (Zlib/Zstd toggle, zstd level, GOP size), progress bar, download button |
| Web Worker | 2026-07-22 | `encode_avi()` runs in a separate Vite-bundled worker (`encode-worker.ts`). Result buffer transferred back zero-copy. UI stays responsive. |
| Per-GOP progress callback | 2026-07-22 | `encode_avi_with_progress()` fires JS callback after each GOP → real percentage bar replaces indeterminate pulse |
| e2e tests | 2026-07-22 | 14 vitest tests: probe, metadata, encode round-trip, progress callback, audio fixture, memory estimation |
| Audio metadata display | 2026-07-22 | `audio_bits_per_sample` added to `AviMetadata` wasm struct; file info card now shows `"PCM N-bit · Mono/Stereo · X kHz"` |
| Audio fixture e2e test | 2026-07-22 | `buildAviWithAudio()` fixture with PCM 16-bit stereo 44.1kHz stream; test asserts `has_audio`, `channels`, `sample_rate`, `bits_per_sample` |
| Encode page theme consistency | 2026-07-22 | Header uses shared `watch-header`/`watch-title` classes; full-width `--bg-elevated` header matches watch page; stale mobile CSS cleaned up |
| Memory-limit warning | 2026-07-22 | `estimatePeakMemory()` with 4 Bpp + 20% overhead formula; amber/red warning banner with dismiss; encode button blocked until dismissed |
| Responsive CSS polish | 2026-07-22 | Comprehensive mobile styles at 640px and 400px breakpoints: drop zone, file info, settings, buttons, progress, memory warning, result section. Touch-friendly sizing and tighter spacing. |
| flacenc wasm bugfix | 2026-07-22 | `flacenc` crashed on wasm32-unknown-unknown with I/O error from `std::thread::available_parallelism()`. Fixed by setting `multithread = false` on encoder config. Verified via browser e2e encode test. |
| zmbc-encode-farm test config | 2026-07-22 | Created `config.test.yaml` pointing incoming_dir at `avi-raw/`, wrapper scripts `avi-to-mkv.sh` and `avi-to-zmbc.sh`, added `ZMBC_FARM_CONFIG` env var support. |
| Memory-warning e2e test | 2026-07-22 | Uploaded 226 MB / 50,815-frame `1337.avi`; verified red danger banner (~24.5 GB estimate), encode button disabled, dismiss re-enables. |
| Round-trip verification | 2026-07-22 | Encoded `astral_001.avi` → `.zmbc` via CLI, verified 2/2 clean blocks, CRC-32C match, 291 frames walked, player decode OK. |
| Favicon 404 fix | 2026-07-22 | Added inline SVG data-URI favicon (teal `Z` on rounded square) to suppress browser's automatic `/favicon.ico` request which returned 404. |
| Keyboard shortcuts | 2026-07-22 | `Ctrl+E` navigates to encode page from anywhere (guarded against input fields); `Escape` cancels in-progress encoding. Keyboard hints shown at bottom of page. |

**Deeper architecture:**

1. **`encode-worker.ts`** — Web Worker that dynamically imports the
   encoder wasm, initialises it once (`wasmReady` flag), calls
   `encode_avi_with_progress()` with a JS callback that posts
   `{ type: "progress", progress }` messages to the main thread.
2. **Main thread** (`encode.ts`) — `startEncoding()` spawns the worker,
   sends the AVI bytes (copied, not transferred — keeps `length` for
   result comparison), handles progress messages to update the bar,
   and receives the result buffer (transferred, zero-copy). Worker is
   terminated on completion, error, or page re-render.
3. **Rust callback** (`encoder.rs`) — `encode_avi()` accepts
   `Option<&mut dyn FnMut(f64)>`. `total_gops = frames.len().div_ceil(gop_size)`;
   `cb(gop_idx / total_gops)` fires after each GOP. Wrapped in
   `lib.rs` via `js_sys::Function::call1()` for the wasm export.

**Cross-refs:** §C.2 (metadata UX — title/author/date tags in the
encode UI, relevant for the post-encode metadata editor).

---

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
| `S3_BUCKET` | Bucket name (e.g. `zmbc`) |
| `S3_ACCESS_KEY` | S3 access key (generated by provider) |
| `S3_SECRET_KEY` | S3 secret key (generated by provider) |
| `MEDIA_BASE_URL` | S3 API endpoint used by nginx proxy_pass |
| `ZMBC_S3_UPLOAD_URL` | Upload portal presigned POST endpoint |
| `ZMBC_CDN_BASE_URL` | Public CDN base URL for watch/studio links |

**Bucket policy:** Public-read for serving files. Write operations use
access keys. CORS policy must allow the web player's origin.

**Setup steps (one-time):**

```bash
# 1. Configure your S3 provider (example with MinIO Client)
mc alias set my-s3 https://s3.REGION.example.com \
  $S3_ACCESS_KEY $S3_SECRET_KEY --api S3v4
mc mb my-s3/zmbc
mc anonymous set download my-s3/zmbc

# 2. Set CORS policy
cat > cors.json <<EOF
{
  "CORSRules": [{
    "AllowedOrigins": ["*"],
    "AllowedMethods": ["GET", "HEAD", "PUT", "POST"],
    "AllowedHeaders": ["*"],
    "ExposeHeaders": ["Accept-Ranges", "Content-Range", "Content-Length"]
  }]
}
EOF
mc admin bucket cors import my-s3/zmbc cors.json

# 3. Upload test file
mc cp demo.zmbc my-s3/zmbc/zmbc-tv/
```