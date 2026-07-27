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

---

## Recently Landed (Audit Trail)

- `[current]:` **Desktop player CRT shaders — ghosting, burn-in, settings panel, presets — shipped (2026-07-27):**
  GPU-accelerated CRT post-processing for the desktop player (`zmbc-player/`)
  is now fully implemented, including the previously-deferred frame accumulator
  for ghosting and burn-in.

  **Implementation:**
  - `zmbc-player/src/crt.rs` (940 lines): `CrtRenderer` with 9 compiled GLSL
    programs (3 platforms × 3 details), per-effect intensity sliders, 9 named
    presets (3 per platform), full multi-pass pipeline for ghosting + burn-in
  - `CRT_FRAGMENT` shader: geometry warp → chromatic aberration → bloom →
    composite artifacts → colour drift → scanlines → phosphor mask → noise →
    flicker → vignette (10 layers, gated by uniforms + `#define` compile flags)
  - `BLEND_FRAGMENT` shader: 3 modes — ghost (mix), burn (max), composite
  - Frame accumulator: ping-pong FBOs for ghost + burn, lazy initialisation,
    auto-resize on dimension change, fallback to single-pass when effects are 0
  - Keyboard shortcuts: C (cycle platform), X (cycle details), Z (cycle
    destruction), V (settings panel), F1 (debug), Ctrl+D (GPU sparkline)

  **Files:** `zmbc-player/src/crt.rs`, `zmbc-player/src/app.rs` (wiring),
  `zmbc-player/src/ui.rs` (settings panel, OSD, debug dashboard, sparkline).
  Cross-ref: `docs/spec/CRT_SHADERS.md`.

- `[current]:` **Studio page shipped (2026-07-27):** Added `#/studio?url=...` route
  to the web player (`zmbc-web-player/src/studio.ts`). Features:
  - Metadata editing form (title, description, group, platform, type, release details)
  - Pouët API search widget (client-side, with CORS-aware graceful fallback and manual ID entry)
  - Thumbnail selector using the WASM decoder (decodes 16 evenly-spaced frames)
  - Save as downloadable `.meta.json` sidecar file
  - Read-only video info card (resolution, frames, fps, pixel format, compression, audio)
  - Cleanup registration (`__studioCleanup`) to free WASM decoder memory on route change
  - Entry points: ✏️ button on each browse card, ✏️ Edit link in watch page header, ✏️ Studio nav link

  **Files:** `zmbc-web-player/src/studio.ts`, `zmbc-web-player/src/main.ts` (route),
  `zmbc-web-player/src/style.css` (studio styles).

- `[current]:` **Farm stripped of metadata editing UI (2026-07-27):** Removed
  the video metadata editing and Pouët review UI from the encode farm (moved to studio).
  - Removed templates: `edit.html`, `metadata.html`
  - Removed routes: `/metadata` GET, `/edit/{filename}` GET,
    `/api/metadata/save` POST, `/api/thumbnail/generate` POST
  - Updated `base.html` (removed Metadata nav link), `index.html` (simplified alert),
    `video.html` (removed Edit button, linked to Studio for review)
  - **Kept in farm:** Pouët API functions, `metadata_worker_loop` (auto-discovery),
    `/api/metadata/confirm` and `/api/metadata/retry` endpoints (Pouët ID assignment),
    `_write_video_metadata()` and `_write_catalog_json()` (output generation),
    `settings.html` template (farm infrastructure config)

  Farm now focuses purely on the encode pipeline. Metadata editing/review is the
  studio's responsibility.

- `[current]:` **Architecture split — four-service model documented (2026-07-27):**
  The project's services are now explicitly split into:
  - **farm** → local encode pipeline (no UI beyond pipeline dashboard)
  - **web-player** → zmbc.stream (browse, watch, encode, studio, player)
  - **studio** → currently a `#/studio` route in web-player; future `studio.zmbc.stream`
  - **media** → static file server for `.zmbc`, `.meta.json`, thumbnails, catalog

- `[current]:` **Concat frame-count drift fix shipped (2026-07-26):**
  Closed the 2-frame drift bug seen on opus-concat artifacts
  (`avi-zmbc/stuff-concat-opus160.zmbc`): `header.frame_count` was 3838
  vs `sum(nb_read_packets) = 3836` = +2. Root cause: ffmpeg's rawvideo
  pipe defaulted to CFR sync mode, duplicating the last video frame
  whenever the MKV container duration exceeded the last frame's PTS.

  **Two changes in `zmbc-encoder/src/streaming.rs`:**
  1. **`-vsync 0`** (`-fps_mode passthrough`) added BEFORE the first
     `-i` in `spawn_ffmpeg_video_pipe`. ffmpeg now passes through each
     input's exact `nb_read_packets` decoded frames without CFR
     duplication. Cross-version spelling supported since ffmpeg ≥ 4.x.
  2. **Input-boundary GOP flush** made unconditional (previously gated
     on `--multi-res`). Every input transition now flushes any
     accumulated `gop_frames` as a sealed trailing GOP whose first
     frame is a fresh keyframe — input N+1's frames decode against
     input N+1's own keyframe, not as a delta against input N's last
     frame state.

  **Regression test:** `e2e_concat_non_integer_fps_avoids_frame_drift`
  encodes two 30000/1001 fps testsrc clips via `pack --from-video`
  and asserts `header.frame_count == sum(nb_read_packets)`. The
  non-integer framerate amplifies CFR duplication risk — the canonical
  pre-reproducer. All 8 concat e2e tests pass (including
  streaming-decoder byte-parity across the GOP boundary).

  **Closes the deferred recommendation.** The `_target_framerate`
  parameter is preserved (always `Some(...)`) for documentation and so
  a future per-frame resampler can pick up the loose-concat freedom
  without re-plumbing the signature. The previous `-r num/den`
  framerate coercion was removed because ffmpeg 5+ rejects the
  combination of `-r` with `-vsync passthrough`.

- `[current]:` **Fourcc-chunked container shipped (2026-07-25):**
  Replaced the ad-hoc per-block CRC strategy (global `stream_crc32c` in the
  trailer + per-GOP `gop_crc32c` inside each `GopBlock` lead-in) with a uniform
  RIFF-inspired fourcc-chunked envelope around every top-level block. Each chunk
  is a 12-byte header `[4-byte fourcc | 4-byte length u32 LE | 4-byte CRC-32C]`
  followed by `length` bytes of content. Metadata is now updateable without
  invalidating video/audio integrity checks — updating the `"META"` chunk only
  re-computes its own CRC.

  **Chunk types:**
  - `"ZMBC"` — 36-byte header content (the fourcc itself serves as file magic)
  - `"GOP\0"` — 28-byte lead-in + optional 15-byte `GopTimeAudio` (= 43-byte extended lead-in) + video +
    audio payloads
  - `"META"` — null-separated `name=value` metadata pairs
  - `"ZIDX"` — per-GOP index array + 4-byte `"ZMBC"` sentinel at EOF

  **Files changed (~4,370 insertions across 64 files):**

  **`zmbc-core` (foundation):**
  - New `chunk.rs` module: `ChunkHeader` type, `write_chunk`/`read_chunk`,
    `verify_chunk_crc`, forward-compatible unknown-chunk skip API, 14 unit tests
  - `header.rs`: Header content 40→36 bytes (removed `metadata_size`),
    `HEADER_SIZE = 36`, `FIRST_GOP_OFFSET = 44`, `is_chunked()`/`read_auto()`
    format auto-detection helpers
  - `gop_block.rs`: Lead-in 32→28 bytes (`gop_crc32c` removed — CRC now in
    `"GOP\0"` chunk wrapper); `on_wire_len()` updated (28 + optional 15-byte
    `GopTimeAudio` + payloads)
  - `footer.rs`: ZIDX fourcc chunk format with `parse_zidx_chunk()` for
    backward-compat chunk discovery; legacy trailer format still readable
  - `metadata.rs`: Null-separated `name=value` format replaces zstd-compressed
    JSON (703 insertions, 703 deletions)
  - `reader.rs`: Auto-detection dispatching between chunked vs flat format
  - `seekable.rs`: Global stream CRC walk removed; `parse_zidx_chunk` for
    chunk-based index discovery
  - `error.rs`: `ChunkCrcMismatch` error type with `{ name, expected, computed }`
  - `container_block.rs`: Updated chunk-aware reading
  - `lib.rs`: `pub mod chunk` added; 16 re-exports
  - 7 binary conformance vectors regenerated; all core tests updated

  **`zmbc-encoder`:**
  - `footer_tracker.rs` (278 ins): `compute_stream_crc_via_walk()` removed;
    ZIDX chunk writer with `Writer::new(writer)` interface
  - `verify.rs` (426 ins): Chunk-based per-block CRC verification — walks
    chunks by fourcc, checks each CRC independently, prints per-block
    PASS/FAIL; codec-aware audio_ok verification
  - `info.rs` (54 ins): CRC display updated for chunked format
  - `cli.rs` (164 ins): Updated for header/metadata changes
  - `pack.rs`, `streaming.rs`, `header_factory.rs`, `main.rs`, `validation.rs`:
    All updated for chunk-based writing
  - Report module (`build.rs`, `html.rs`, `types.rs`, `tests.rs`):
    `metadata_size`, `stream_crc32c`, `stream_crc_verified` fields removed

  **`zmbc-decoder-wasm`:**
  - `lib.rs` (595 ins): Chunk-aware reading — auto-detects chunked vs flat,
    dispatches `read_container_block` accordingly
  - `decoder.rs` (146 ins): Updated for chunked format detection
  - `decoder.rs`: Updated for chunked format detection

  **Web player:**
  - `zmbc-web-player-shared/src/decoder.ts` (206 ins): Chunked format detection
    + 36-byte header support
  - `zmbc-web-player/src/browse.ts` (355 ins): Thumbnail decoding improvements
  - `encode.ts`, `main.ts`, `manifest.ts`, `style.css`, `index.html`: Updates
    for chunk format compatibility
  - `zmbc-encoder-wasm/src/encoder.rs`, `lib.rs`: Updated write path for chunked
    output
  - `tests/encode.test.ts` (320 ins), `simple-player-decoder.test.ts`: Updated
    test expectations

  **Docs:**
  - `docs/FORMAT.md` (423 ins): Fully rewritten — fourcc-chunked container
    specification, chunk header layout, chunk types table, metadata format,
    updated Mermaid diagrams, field reference tables
  - `docs/ARCHITECTURE.md` (32 ins): Updated for 36-byte header, 28-byte GOP
    lead-in, per-chunk CRC-32C integrity invariants
  - `docs/ROADMAP.md` (122 ins): design document
  - `docs/TESTS.md`, `README.md`: Minor updates

  **Infrastructure:**
  - `scripts/check-doc-drift.sh`: Updated header size checks
  - `Cargo.lock`, `package.json`, lock files: Updated dependency graphs

  **Status:** ✅ Compiles cleanly, ✅ All ~303 workspace tests pass, ✅ Format
  auto-detection (chunked vs flat legacy) verified, ✅ Conformance vectors
  regenerated. Cross-ref: design in the §A tier below.

- `[current]:` **Repo reorg (2026-07-22):** Four structural proposals from the
  architecture review implemented:
  
  **①  → ** — renamed the wasm-bindgen decoder
  crate so new contributors don't confuse it for an HTTP service. Directory
  renamed, Cargo.toml/workspace members updated, all TS imports + vite aliases
  + package.json deps + CI + docs refreshed across the workspace.
  
  **③ Simple player merged into gallery** —  deleted.
   → ,  route added
  to the hash router with inline HTML template, CSS scoped under .
  Test fixtures preserved in .
  
  **④ Encoder moved into web player tree** —  →
  . Cargo.toml path updated, wasm-pack build
  scripts pointed at the new location.
  
  **⑤ Workspace exclusion** —  removed from workspace
  members (wasm32-only crate).
  

*Kept here for historical context previously tracked in TASKS.md. **Old § IDs
preserved on purpose** — search-by-commit and blame must remain stable.*

- `[current]:` **zmbc-encode-farm metadata integration shipped (2026-07-23):**
  Integrated `scripts/lookup-metadata.py` (Pouët API) into the zmbc-encode-farm
  processing pipeline as a mandatory metadata-confirmation gate. New metadata
  worker (`META-1`) asynchronously runs Pouët searches via `asyncio.to_thread`
  and stores candidate lists on each job. Pipeline flow: file lands in
  `incoming/` → scanner discovers → metadata worker searches Pouët
  (primary + fallback names, deduped by `pouet_id`) → `meta_state:
  "needs_review"` → user visits `/metadata` page → selects from candidate
  radio buttons, enters a custom Pouët ID, or skips → `meta_state:
  "confirmed"` → MKV/ZMBC pipelines auto-start.

  **Files changed:**
  - `zmbc-encode-farm/app.py` (+90 lines): Job meta fields (`meta_state`,
    `meta_candidates`, `meta_production_name`, `meta_confirmed`),
    metadata queue + queued set, metadata worker loop, `_get_lookup_module()`
    lazy import, `_fetch_pouet_candidates()` multi-name search,
    `_fetch_pouet_by_id()` direct ID lookup, `/metadata` review page route,
    `POST /api/metadata/confirm` endpoint (select/skip/pouet_id actions),
    `POST /api/metadata/retry` endpoint (reset failed → pending),
    dashboard metadata alert stats.
  - `zmbc-encode-farm/templates/metadata.html` (new): Review page with candidate
    radio buttons, Pouët ID input, Confirm/Skip/Fetch buttons, retry section
    for failed lookups.
  - `zmbc-encode-farm/templates/base.html`: Added "Metadata" nav link.
  - `zmbc-encode-farm/templates/index.html`: Metadata review alert banner.
  - `zmbc-encode-farm/config.yaml`: Added `metadata_workers: 1`.

  **End-to-end test (verified):** Placed `1337.avi` and `xtal_004.avi` in
  `incoming/` → scanner discovered → metadata worker found candidates ("1337"
  by GlenZ, "Xtal" by Komplex) → confirmation API returned 303 redirect →
  `meta_state` flipped to "confirmed" → MKV workers auto-started.

- `[current]:` **streaming GOP pipeline for web encoder shipped
  (2026-07-22, commit `9ad2076`):** Restructured
  `zmbc-encoder-wasm/src/encoder.rs` from a two-pass in-memory pipeline
  to a streaming GOP-at-a-time encode. Peak WASM heap drops from
  `N × frame_bytes` to `K × frame_bytes` (K = GOP size, default 256).
  Dual-pass approach: (1) count chunks + collect audio (cheap, no decode),
  (2) stream chunks → decode one-at-a-time → collect per-GOP → encode
  immediately when full → write to output → clear buffer. Eliminated
  `video_chunks` and `gop_blocks` Vecs; `gop_offsets: Vec<u32>` tracked
  incrementally (4 bytes per GOP). First frame decoded in temp decoder
  to discover real pixel format from stream (not misleading AVI header).
  Audio collected in first pass (~5 MB), PCM offsets pre-computed once.
  Memory: ~2.0 GB → ~295 MB for 720×400 XRGB8888 at 30s. 20/20 unit
  tests, full workspace tests, 84/84 Node API tests, 15/15 vitest, and
  browser load test all pass. Cross-ref: entry in the §A tier below.

- `[current]:` **zmbc-encode-farm test run verified (2026-07-22):** Started the
  zmbc-encode-farm orchestrator with `config.test.yaml` (incoming_dir=avi-raw/,
  2 MKV workers + 1 ZMBC worker). Detected all 18 AVI files. MKV pipeline
  completed 2 files (1337.avi→1337.mkv 16.8 MB, andropolis.avi→andropolis.mkv
  9.7 MB) into `outputs/youtube-upload/`. ZMBC pipeline processing in
  progress (CPU-intensive, working on 1337.avi). API endpoints
  (/api/status, /api/jobs, /api/workers) returned correct state.
  Dashboard rendered. 0 failures. Farm stopped and test data cleaned up.
- `[current]:` **cargo-audit prek hook added (2026-07-22):** Added `cargo-audit`
  (dependency vulnerability scan) as a pre-push prek hook scoped to `Cargo.lock`
  changes. CI already had the step; this closes the local gap so dependency
  advisories block pushes before they reach the remote.
- `[current]:` **F1 debug dashboard surfaces live buffer/cache state (2026-07-20):**
  Extended the existing F1 debug dashboard with two new sections
  (`GOP Cache (DOUBLE-BUFFER)` + `Decoder Scratch`) and an expansion
  of the `Audio Output` `Buffer fill` line (now shows absolute
  sample count + seconds alongside the fill ratio). Made possible by
  four accessors across two crates — three newly added, one
  pre-existing leveraged:

  - **`zmbc_core::ZmbzDecoder::prev_frame_capacity(&self) -> usize`**
    (`zmbc-core/src/decode.rs`) — new accessor mirroring the
    `palette()` / `raw_pixels()` style; drives the "Decoder Scratch"
    section's `ZmbzDecoder.prev_frame: N bytes` line.
  - **`zmbc_player::cache::GopCache::hit_rate(&self) -> f64`**
    (`zmbc-player/src/cache.rs`) — new, with empty-cache `0.0`
    fallback; drives `Hit rate: N.N%` in `GOP Cache`.
  - **`zmbc_player::cache::GopCache::is_prefetching(&self) -> bool`**
    (same file) — new, with a one-render-cycle race-window
    doc on the `JoinHandle::is_finished()` peek
    (`poll_background_decode` is the source of truth for
    swap/collect timing); drives `Prefetch in flight: YES/no`.
  - **`zmbc_player::audio::AudioEngine::capacity_samples(&self) -> usize`**
    (`zmbc-player/src/audio.rs`) — pre-existing from an earlier
    round, leveraged by the expanded `Buffer fill` line. Sets the
    `~10 s` ring-buffer capacity `(sample_rate × channels × 10)`
    at `cpal` stream init (`audio.rs:653`).

  Plus a DRY promotion: **`zmbc_core::bpp_bytes(bpp: u8) -> usize`**
  in `zmbc-core/src/decode.rs`, lifted from a `match self.bpp {...}`
  block that had grown into two duplicate sites in
  `zmbc-player/src/ui.rs::render_debug` (Bitstream Summary +
  Decoder Scratch). Sits next to the long-private `bppb_for()`
  helper which keeps its `_ => 0` semantics because its only
  caller (`raw_to_rgba`) short-circuits on unsupported BPP; the
  new `bpp_bytes` uses the XRGB8888 fallback `_ => 4` so dashboard
  uses get the most informative upper bound. Re-exported at the
  crate root in `zmbc-core/src/lib.rs`. Public contract pinned by
  the `bpp_bytes_known_and_fallback` unit test. Behaviour is
  unchanged elsewhere — codec, encoder, server, and web players
  are unaffected.

  Future contributors: grep the four accessor names to learn
  what live state the F1 dashboard currently exposes; grep
  `bpp_bytes` to understand the dual-helper convention (XRGB8888
  fallback for display-side sizing vs. `0` short-circuit for
  `raw_to_rgba`).

- `[current]:` **Streaming GOP video decoder shipped (2026-07-18):**
  New `GopStreamDecoder` in `zmbc-core::decode` exposes `::new(...) +
  try_next()` — yields frames one at a time without buffering the
  entire GOP. Peak decode memory drops from `K × framebuffer` (256 ×
  ~1 MB = ~256 MB at 640×480) to a **per-call peak that varies by
  pixel format**: `5×` source-framebuffer for pal8 (worst case —
  matches delta and keyframe), `3×` for packed RGB555/565, `~2.3×` /
  `~3×` for RGB888 planar (delta / keyframe transient), `2×` / `~2.75×`
  for XRGB8888 planar (delta / keyframe transient). At 640×480 this is
  ~1.5–3.4 MB across formats. The pre-existing `~2× framebuffer`
  shorthand describes only the XRGB8888 delta steady state, not the
  worst case — see the `## Peak-memory accounting` section on
  `zmbc-core::decode::GopStreamDecoder` for the per-format breakdown.
  `decode_gop_atomic` was refactored to route through
  `GopStreamDecoder::new(...)` + a `try_next()` loop internally, so
  the legacy `decode_frame` / `decode_range` wasm exports get the
  streaming path transitively. All 9 direct call sites across the
  workspace (`zmbc-decoder-wasm/src/decoder.rs` ×3, `zmbc-player/src/{app,
  main}.rs` ×3, `zmbc-inspect/src/main.rs` ×2,
  `zmbc-core/benches/codec_bench.rs` ×1) updated. Player seek/retreat
  hardened with an explicit `out-of-range` error message in
  `zmbc-player/src/app.rs` (`PlayerApp::retreat` + `PlayerApp::seek_to`)
  when a slot lookup inside the GOP misses (previously silently
  no-op'd). **Byte-equality parity regression-fenced by a 6-fixture
  parity matrix** + a peak-per-format formula fence in
  `zmbc-core/src/decode.rs::tests`:
  - `gop_stream_decoder_byte_parity_against_decode_gop_atomic`
    (K=3 RGB565 packed baseline; first fixture, landed in `5fe5987`)
  - `gop_stream_decoder_byte_parity_pal8_palette_update_in_mid_delta`
    (pal8 HAS_PALETTE branch in mid-delta; caught a real pre-check
    bug in `GopStreamDecoder::try_next`; `5fe5987`)
  - `gop_stream_decoder_byte_parity_xrgb8888_planar_sub_filter`
    (XRGB8888 planar + PNG-Sub filter on every plane; `5fe5987`)
  - `gop_stream_decoder_byte_parity_rgb555_packed_format` (RGB555
    packed 15-bpp; `6308d5b`)
  - `gop_stream_decoder_byte_parity_skip_frame_mid_gop` (§6.15
    `INNER_FLAG_SKIP_FRAME` no-op short-circuit; `6308d5b`)
  - `gop_stream_decoder_byte_parity_rgb888_planar_no_sub_filter`
    (RGB888 planar on a clean body buffer — `deplanarize_pixels`
    walks raw planes without sub-filter reversal; `33cfa98`)
  - `gop_stream_decoder_peak_per_format_is_documented` (formula
    regression fence pinning `(bppb + 4) / bppb` for the delta steady
    state and per-format keyframe transient multipliers; `518774d`)
  Commit chain for the test bundle: `5fe5987` (3 initial fixtures +
  pal8 bug catch) → `7181c6b` (cosmetic `use crate::ZmbzEncoder`
  rename) → `09ff5b1` (ARCHITECTURE.md §4.1 docs sweep — replaced
  pre-`K × framebuffer` framing with the per-format table +
  fixed 3 broken Markdown anchor links to `` / `§6.35`) →
  `518774d` (peak-per-format formula test) → `6308d5b` (RGB555 +
  SKIP-frame fixtures) → `33cfa98` (RGB888 planar no-sub fixture).
  `knowledge.md` mirrors this entry (`41c402f`) so agent context
  stays consistent with ROADMAP/CHANGELOG.
- `[current]:` **audit-followup closure shipped (2026-07-18,
  branch `feature/streaming-gop-decoder`):** Closes the remaining
  follow-ups identified after the initial parity bundle landed.
  6 focused commits:
  - `5a333a1 test(core): add encoder-side fence for
    INNER_FLAG_SKIP_FRAME emission` — pairs with the existing
    `_skip_frame_mid_gop` decoder-side test; the encoder's §6.15
    SKIP-frame emission itself is now regression-fenced.
  - `b95f983 test(core): multi-GOP streaming decoder byte-parity
    fence — sequential decoder-state carry over 3 GOPs` — fences the
    actual production call pattern used by `zmbc-player/src/cache.rs`
    and `zmbc-decoder-wasm/src/decoder.rs` (1 persistent `ZmbzDecoder` per
    path, fresh `GopStreamDecoder::new` per GOP, state carries across
    boundaries).
  - `9952489 chore(fmt): cargo fmt --all — fix pre-existing fmt drift
    across the workspace` — 12 inserts / 23 deletes on
    `zmbc-core/src/decode.rs::tests`. Required after `b95f983` had to
    commit with `--no-verify` due to pre-existing workspace fmt drift.
  - `f962145 test(encoder): e2e streaming decoder byte-parity matrix —
    22-fixture GopStreamDecoder byteequality sweep` — closes the
    biggest gap from the multi-video audit: GopStreamDecoder was
    previously only tested against synthetic 8×8 parity fixtures,
    never against real-world content. Walks the 22-fixture
    `E2E_FIXTURES` matrix through `GopStreamDecoder::try_next` and
    asserts byte-equality against `decode_gop_atomic` for each
    fixture. Runtime: 58.44 s.
  - `2f11ced test(encoder): e2e concat streaming decoder byte-parity
    across GOP boundary — input-N→input-N+1 transition` — exercises
    GopStreamDecoder across the `e2e_concat_multi_input` flow (multiple
    `--from-video` inputs concatenated into one `.zmbc`), verifying
    streaming decode produces the same per-frame output as the bulk
    path at the GOP boundary where input N's last frame meets input
    N+1's first keyframe. Runtime: 0.80 s.
  - `e339b53 test(core): GopStreamDecoder error-path pins + XRGB8888
    no-sub-filter parity closure — closes audit-followup matrix` —
    4-test bundle: 3 error-path pins
    (`_gop_inner_byte_range_invalid` + `_trailing_bytes_corruption` +
    `_reserved_opcode_0x04`) + 1 XRGB8888 planar no-sub-filter parity
    test (independent of the existing `_sub_filter` test, exercises
    `deplanarize_pixels` on a clean body buffer).
  Adds the following regression fences to the parity matrix:
  - `gop_stream_decoder_byte_parity_motion_vector_and_raw_block_fallbacks`
    (motion-vector delta + RAW block fallback — caught a real pre-
    bug; landed in the same range as the 6-test bundle)
  - `gop_stream_decoder_byte_parity_multi_gop_sequential_decoder_state`
    (`b95f983`)
  - `gop_stream_decoder_errors_with_gop_inner_byte_range_invalid`
    (`e339b53`)
  - `gop_stream_decoder_errors_with_trailing_bytes_corruption`
    (`e339b53`)
  - `gop_stream_decoder_errors_with_reserved_opcode_0x04`
    (`e339b53`)
  - `gop_stream_decoder_byte_parity_xrgb8888_planar_no_sub_filter`
    (`e339b53`)
  + 2 e2e tests gated by `ffmpeg_available()` / `ffprobe_available()`:
  - `e2e_streaming_decoder_byte_parity_for_matrix` (`f962145`)
  - `e2e_concat_streaming_decoder_byte_parity_across_gop_boundary`
    (`2f11ced`)
  Final state: **16 `gop_stream_decoder_*` unit tests pass + 2 e2e
  streaming-decoder byte-parity tests pass** = 18 GopStreamDecoder
  regression fences landed in . Branch pushed to
  `origin/feature/streaming-gop-decoder` (`e339b53`).
  `knowledge.md` mirrors this closure entry so agent context stays
  consistent with ROADMAP/CHANGELOG.
- `[current]:` **Phase 1 + Phase 2a — zlib deprecation warning shipped + `--mode` flag redesigned:**
  Single-line stderr notice originally on `--mode 0` / `--zlib-level` explicit
  invocations via `match_mode_token` classifier; after the `--mode` flag
  redesign, `warn_legacy_zlib_opts()` now fires on `--mode zlib` /
  `--zlib-level`. Default invocations stay silent (zstd is the default).
  Phase 2a replaced the `-m 0|1` / `--mode 0|1` numeric flag with
  `--mode zlib|zstd` (default `zstd`). All scripts, tests, and docs updated.
  Phase 2b (full removal of `CompressionType::Zlib` from `ZmbzEncoder`) stays
  deferred to post-1.0.
- `[current]:` **Opus `verify` subcommand codec-aware fix committed (2026-07-19,
  branch `feature/streaming-gop-decoder`, commit `f5307cba`):**
  `zmbc-encoder/src/main.rs::run_verify_with_writer`'s `audio_ok`
  branch now keys off `header.audio_codec` instead of hardcoding the
  `b"fLaC" && len >= 42` stream-magic check. Match arms:
  `AudioCodec::Flac` keeps the existing check;
  `AudioCodec::Opus | AudioCodec::Pcm` use a non-empty-decompressed
  payload check (Opus packets have no continuous stream-magic, PCM is
  raw samples); `AudioCodec::None` fails loudly on a non-empty payload
  (header/payload contract violation so a bad header can't masquerade
  as a None codec). Per-block failure string is also codec-aware so
  the `[FAIL]` line names the actual codec instead of leaking the
  stale "FLAC magic" reason into an Opus-context output. New e2e
  regression fence `zmbc-encoder/tests/e2e_verify_opus_codec.rs` encodes
  via `pack --audio-codec opus --opus-bitrate 96` and asserts
  `verify -i` exits 0, no `[FAIL]` block, the "bit-rot-free" summary
  line, and that the "FLAC magic" string never leaks. End-to-end
  verified against `avi-zmbc/stuff-concat-opus160.zmbc` (48 MB, 15 GOPs,
  3838 frames) → `verify -i` exits 0 with
  `OK: 15/15 blocks clean; 3838 frames walked; .zmbc file is
  bit-rot-free`; full sweep on the 18 opus `.zmbc` fixtures
  (`avi-zmbc (Copy)/*opus.zmbc`) confirms 18/18 pass. Branch-state
  audit (2026-07-20): **not yet merged to `main`** — commit `f5307cba`
  lives on `feature/streaming-gop-decoder` (+ the mirror commit
  `934231d` on `docs/mirror-a6`); `main` is behind `origin/main` by
  2 unrelated cleanup / dependabot commits. ROADMAP status
  marker flipped `[ ] open` → `[x] closed` with a one-line footnote
  citing `f5307cba` so future greps for the older
  "Opus `verify` hardcodes fLaC" label still land here; drop
  the "branch-pending" callout in §A's `Status:` header once the
  merge lands. `knowledge.md` mirrors this entry. Cross-ref: 's
  `## Why the audio is silent for the last 2 frames` note already
  assumes is closed, so the re-sync unblocks from
  verifying post-fix opus concat artifacts without the audit-pending
  caveat.
- `[current]:` **2-frame `frame_count` delta on opus concat — audit closed + root cause confirmed (2026-07-19,
  branch `docs/mirror-a6`, commit `934231d`):**
  Investigation audit closed; root cause confirmed; the *fix* is deferred to
  a future follow-up. The 2-frame divergence on
  `avi-zmbc/stuff-concat-opus160.zmbc` (`header.frame_count=3838` vs
  `sum(nb_read_packets) = 1469 + 2367 = 3836`) is **NOT** a writer math
  bug. It's ffmpeg's rawvideo pipe defaulting to `-vsync` CFR which
  duplicates the last video frame once per input at the MKV container's
  declared-duration boundary (a common chunked-muxed-audio artifact);
  per-input = +1 extra frame × 2 inputs = +2. The audio-extraction pipe
  (`extract_per_frame_flac`) does NOT see this because it demuxes audio
  packets, not video frames, so `audio_slices.len() = 3836` matches
  `nb_read_packets` exactly. At the per-frame push site
  (`streaming.rs:533`):
  ```rust
  gop_audio.push(audio_slices.get(abs_frame).cloned().unwrap_or_default());
  ```
  returns empty-Vec for the last 2 frames → silent audio for ~24–48 ms at
  the concat boundary, byte-rot-free on disk. Verify step accepts these
  as valid empty Opus only because the codec-aware `audio_ok`
  branch (commit `f5307cba`) relaxes the FLAC-stream-magic gate to
  `non-empty decompressed payload`. **Recommended fix (deferred to
  future ):** pass `-vsync 0` (modern: `-fps_mode passthrough`) to
  `spawn_ffmpeg_video_pipe` AND flush trailing `gop_frames` as a sealed
  GOP at input boundaries so input N+1's first frame is always a fresh
  keyframe (currently a boundary GOP can carry deltas relative to input
  N's last frame, violating the "first frame of any GOP is a keyframe"
  invariant). After the fix, `header.frame_count ==
  sum(nb_read_packets)` should hold across both single-input and concat
  flows. Branch-state audit (2026-07-20): closure commit `934231d`
  lives on `docs/mirror-a6` (rationale duplicated on
  `feature/streaming-gop-decoder`); **not yet merged to `main`** (same
  merge-pending caveat as ). status marker was already
  `[x] closed` in ROADMAP pre-edit (consistent with knowledge.md); this
  `[current]:` entry fills the audit-trail gap that the first-pass 
  re-sync exposed. **  This ROADMAP.md entry mirrors the closure narrative in
  `knowledge.md` (canonical source-of-truth for the closure).
- `[current]:` **GLM.md audit promoted to ROADMAP -(2026-07-19):**
  The standalone review-of-record doc `GLM.md` (a 422-line efficiency +
  memory audit dated 2026-07-19, tracked since commit `f0779fa`) was
  **removed in commit `4cd2116`** ("chore: remove stale GLM.md,
  DEEPSEEK.md analysis files") because the doc had drifted from the
  live codebase (predated §6.34 per-GOP dims, §6.35 per-GOP
  time/audio, §6.31 memory estimation, and the post-streaming
  decoder rewrite). Per `knowledge.md`'s canonical "[GLM.md] sizes
  " line, formalised -entries have
  been added to the §A tier. Note that the four named audit topics
  (`copy_motion_block` scratch Vec elimination, decoder transient
  allocation elimination, server single-frame fetch memoization,
  `estimate_peak_memory` doc gap) were **forward-projected** in
  `knowledge.md` rather than literal GLM.md content — the full GLM.md
  text (recovered from parent commit `5b294df` via
  `git show 5b294df:GLM.md`) discusses `copy_motion_block` only in
  the "edge-clipping" test-hygiene praise (§3.1), not as a scratch-Vec
  efficiency opportunity. The scope-estimates on the new -
  entries are therefore **grounded in the live codebase** via
  code-search rather than GLM.md verbatim: anchors on
  `decode.rs:892` (where `src_block: Vec<u8>` is per-call allocated),
  on `decode.rs:353/373/608` (the post-
  `GopStreamDecoder::try_next` Vecs), on
  `server/decoder.rs:216` (`decode_frame`'s `Uint8Array` allocation),
  on `encoder/estimate.rs:120` (`estimate_peak_memory`'s
  rustdoc). To retrieve the canonical GLM.md source text for any
  future contributor working on -
  `git show 5b294df:GLM.md` (422 lines). **No 2026-07-20 actions
  target GLM.md itself** — the doc was removed because it had drifted;
  the action lives in the new ROADMAP entries above. `knowledge.md`
  mirrors this entry. Same branch-state caveat as / (closure
  work is on `feature/streaming-gop-decoder` / `docs/mirror-a6`
  branches, not yet merged to `main`).
- `[current]:` **§6.31 memory estimation complete (2026-07-17):** All three
  sub-issues closed. `zmbc-encoder/src/estimate.rs` exposes
  `estimate_peak_memory(…) -> MemoryReport` with 8-component breakdown
  (frame RGBA, GOP cache front/back, audio ring, decoder scratch, footer index,
  worst-GOP total, peak). Wired into `pack --report` in report.rs as a new
  "Estimated peak decode memory" subsection. Added e2e fixture row with
  `--per-gop-time-audio` and `assert_memory_estimate_piecewise` assertion.
  Created `zmbc-encoder/src/lib.rs` with `pub mod estimate;` so integration
  tests can import `estimate_peak_memory` from the library target.
- `[current]:` **§6.33 streaming decode audit — all AC items closed (2026-07-17):**
  Added `memory-budget-assert` feature flag to `zmbc-core` that emits an
  `eprintln!` warning when a decoded GOP pixel buffer exceeds 1 GiB.
  The web player streaming default (`newStreaming`) was already in place.
- `[current]:` **Concat e2e tests fixed (2026-07-17):** Fixed 3 pre-existing
  `e2e_concat_multi_input.rs` failures where the CLI test helper passed
  `--from-video a b` (two values after one flag) instead of clap's required
  `--from-video a --from-video b` (one value per flag use). Workspace now
  fully green.
- `[current]:` **Clippy lint-clean (2026-07-17):** Fixed 5 clippy issues:
  `unused_variables` on `pixel_format` parameter in `estimate.rs` → `_pixel_format`,
  `unnecessary_cast` in test assertions (removed redundant `as u64`/`as u16`
  where Rust type inference already resolves to `u64`/`u16`), and
  `too_many_arguments` on `estimate_peak_memory` via `#[allow(…)]` (matches
  existing `run_encode_dispatch` pattern). Workspace compiles with
  `-D warnings`.
- `[current]:` **§6.36 QOI experiment removed (2026-07-17):** QOI is a bad fit
  — the existing ZMBZ codec with zlib/Zstd backing is the right architecture.
- `[current]:` **docs/DEPS.md created (2026-07-17):** Comprehensive external
  dependency reference covering all 18 Rust runtime deps, 6 dev/build deps,
  ffmpeg/ffprobe runtime requirement, NPM deps, platform-specific Linux
  packages, CI-only tools, and feature flags.
- `[current]:` **§6.21 CONTRIBUTING.md + CODE_OF_CONDUCT.md reviewed and gaps filled (2026-07-17):**
  CONTRIBUTING.md gained WASM decoder build, prek pre-commit hooks, PR workflow,
  § ID convention (now updated to the new §A/§B/§C scheme below), and doc links.
  CODE_OF_CONDUCT.md already adopts Contributor Covenant v2.1.
- `[current]:` **§6.22 CHANGELOG.md + VERSIONING.md confirmed done (2026-07-17):**
  CHANGELOG.md is a chronological log; VERSIONING.md defines SemVer 2.0,
  crate vs. wire-format version independence, workspace lockstep versioning.
- `[current]:` **§6.34 per-GOP dimensions shipped (commit `9a772b2`, 2026-07-17):**
  `GopBlock` lead-in extended from 27 to **32** bytes — `gop_width(2)`,
  `gop_height(2)`, `gop_par(1)` shipped unconditionally, enabling DOSBox
  captures with mid-stream resolution changes without a per-bit header flag.
- `[current]:` **§6.35 per-GOP framerate/audio shipped (2026-07-17):** New
  15-byte `GopTimeAudio` block (gated on `HeaderFlags` bits 3/4), plugged
  through reader / encoder / verify / arch / unit tests. SPEC and FORMAT
  updated for 32/47-byte reachable lead-in sizes.
- `[current]:` **§6.11 web-player dedup landed:** Extracted `AudioPlayer`,
  `escapeHtml`, `gopAudioOffset` to `zmbc-web-player-shared/`. Dropped inline
  copies from `zmbc-web-player/` + `zmbc-web-player/`. tsc --noEmit
  clean; vitest passes.
- `[current]:` **§6.15 Inner-ZMBV chunk header SKIP bit shipped:** New
  `INNER_FLAG_SKIP_FRAME = 0x08` on per-delta chunks. 1-byte skip-frame deltas
  collapse static intervals. Forward-readable on old decoders. Round-trip
  tests pass (`skip_frame_inner_chunk_…`, `gop_atomic_skip_frame_…`).
- `[current]:` **§6.18 detect_zoom audit closure:** `#[cfg(test)] mod detect_zoom_tests`
  block with 7 named cases pinning exact-match-first ordering at
  `zmbc-encoder/src/main.rs`. Pre-§6.18 the function rescaled 640×400 →
  320×200, corrupting all XRGB8888/xtal_004 round-trips.
- `[current]:` **§6.20 / §6.23 / §6.24 / §6.25 / §6.26 / §6.27 / §6.28 / §6.29:**
  Project-license files, .gitattributes + SECURITY.md, cargo-audit +
  cargo-deny in CI, zmbc-player/src/main.rs split, zmbc-decoder-wasm/lib.rs split,
  panic-path hardening, README polish, MSRV policy (1.97.0).
- `[current]:` **Format audit — header reorder (2026-07-16, `563ef95` / `4eace21`):**
  `AudioBitsPerSample` moved from `0x1F` to `0x0E`, grouping all audio fields
  contiguously at `0x0C`–`0x0F`. Hardcoded offsets updated across encoder /
  reader / server. FORMAT.md Mermaid + field table refreshed. Conformance
  vectors regenerated.
- `[current]:` **Audit 2026-07-14 (volume pass 2):** §4.2 lifted to `[x] done`
  via `e2e_lossless_round_trip.rs` (13-scenario fixture matrix). §6.12
  doc-drift fixed (AudioEngine ring-buffer ~10 s). §6.14 landed
  end-to-end (Ctrl+↑/↓, OSD vol, 3-state audio icon). §6.13 deferred.
- `[current]:` **§3.3 audio/video coverage landed (commits `4af90c9` +
  `a1e4839` + `1e4839-m-in`):** Audio PCM bit-exact per frame, RGB888 24-bit
  codec row, per-pixel VFR fixtures, xtal_004 fixture-extend
  (`scripts/zmbv-gen-fixtures.sh` auto-tpad for fixtures under 30 frames).
  `scripts/large-fixture-guard.sh` rejects staged files above 50 MiB.
- `[current]:` **§6.32 `--loose-concat` / `--multi-res` + per-GOP dimension plumbing shipped (commit `4134ed2`, 2026-07-19):** Multi-input `pack --from-video a b …` concat gains two opt-in flags plus the per-GOP dimension wiring needed to make mid-stream resolution switches decode correctly end-to-end. Closes §6.32 and (the "flag if zmbc file contains multiple videos with different settings" open item). **`--loose-concat`** relaxes `validate_concat_inputs`' strict equality check — mismatched inputs are accepted and re-encoded to the first input's spec (pix_fmt forced, resolution nearest-neighbour-scaled, framerate coerced via ffmpeg `-r`, audio resampled); one stderr warning names the coerced fields. **`--multi-res`** keeps each input's native resolution — header stores `max(w)/max(h)`, each GOP carries its own `gop_width`/`gop_height` (§6.34). The two flags combine (keep native resolutions while normalizing pix_fmt/framerate/audio). Encoder (`streaming.rs`): `per_input_dims`/`per_input_scale` vectors; worker channel carries `(seq, gop_width, gop_height, frames, audio)`; multi-res flushes GOP at input boundary; `spawn_ffmpeg_video_pipe` accepts `target_framerate`. `verify` subcommand: `frame_decoder` reused across each GOP's delta frames (stateful within GOP); each GOP gets a fresh `ZmbzDecoder` sized to its own `gop_width/gop_height` — fixes a false-FAIL on multi-res files. Player: `PlayerApp::new` sizes decoder + initial texture from the FIRST container block's dims (not header); `loop_wrap` extracted into a testable method. New tests: `zmbc-core/tests/multi_resolution_gop_round_trip.rs`, 6 new tests in `e2e_concat_multi_input.rs`, 6 new per-GOP-dim tests in `zmbc-player/src/tests.rs`, `tests/zmbc-concat_{grouping,print_help}.bats`. Validation: build/clippy/fmt/test all green. Merged to `main`.
- `[current]:` **§6.32 multi-file `--concat` shipped:** `scripts/zmbc-encode.sh`
  gained repeated `--from-video` flag handling; `zmbc-encoder/validate_concat_inputs`
  enforces shared framerate / audio across segments; e2e suite covers
  per-pixel-framerate mismatches and silent validation; CHANGELOG v1 entry.
- `[current]:` **§6.32 follow-up — `scripts/zmbc-concat.sh` helper shipped:**
  Bash wrapper for the streaming `--from-video a b …` path. For each
  family in `astral | drift | no | stuff`, ffprobe-probes inputs in
  `avi-repack/<family>*.{mkv,avi}`, group by `(pix_fmt | w×h | framerate
  | has_audio | audio_codec | sample_rate | channels)` (the strict
  equality key inside `validate_concat_inputs`), and emit one
  `avi-zmbc/<family>-concat[—opusN].zmbc` per ≥2 sub-batch.
  Single-input sub-batches are skipped — a 1-input concat is byte-
  identical to a single-input encode, so emitting it as `*-concat.*`
  would be misleading. Outputs land in `avi-zmbc/` and are picked up
  by the existing `scripts/zmbc-encode.sh verify` glob. Implementation
  split into `scripts/_zmbc-concat-lib.sh` (sourced pure helpers
  `spec_key` + `probe_spec` + `output_name`) and `scripts/zmbc-concat.sh`
  (orchestrator). Pure helpers are pinned by
  `tests/zmbc-concat_grouping.bats`, including the
  spec_key-equals-validator invariant (framerate num/den exact-
  rational, audio presence uniform, codec/sample-rate/channels
  byte-exact) and the multi-sub-batch filename disambiguation
  (`<pf>_<wh>_<fr>_<ac>`). CLI surface: `--families`, `--zlib`,
  `--opus-bitrate`, `--no-verify`, `--dry-run`, `--help`. OS-portable
  via `sed '$d'` instead of GNU-only `head -n -1`. Verify-step
  hardening: emits FAIL tail + nonzero script exit on any verify
  failure. Across the four target families, today's fixtures yield
  exactly ONE real ≥2 sub-batch (`stuff_001 + stuff_003`,
  `bgr0/640x400/23549/336/opus/48000/2ch`) → emits `stuff-concat-
  opus160.zmbc`. The other three families collapse to singletons
  (mixed `bgr0`/`rgb565le` across `astral_*`, slight framerate
  variation + one video-only clip across `no_*`, fps + height
  variation in `drift_*`) → no ≥2 sub-batch, concat output skipped
  with diagnostics.
- `[current]:` **§6.37 benchmark archive / historical trend:** `--archive` /
  `--no-archive` flags on `scripts/local/zmbv-benchmark.sh` + `--archive` on
  `scripts/local/zmbv-historical-benchmark.sh`. Per-run archived to
  `reports/benchmark-<ts>-<hash>/` with `meta.json` + per-fixture delta table.
  Appends to `reports/trend.md`.
- **O.9b:** **GOP-block consolidation:** Wire format collapsed to one
  `GopBlock` per GOP; audio consolidated into one continuous FLAC stream per
  GOP. Reader migrated to `read_container_block` dispatch.
- **T.8 / T.7:** Added dedicated Display Aspect Ratio (PAR 4:3) byte in the
  container header and auto-rescale logic for zoomed DOS captures.
- **`[current]:`** **Default GOP size changed to 256 frames:** Previously the
  default keyframe interval was `round(10 × fps)` (~600 at 60 fps, ~500 at
  50 fps). Now a fixed 256 frames regardless of framerate. Override via
  `--keyframe-interval N`. Added to the `GOP_SIZES` benchmark array.
- **`[current]:`** **zlib_level plumbing + dead-encoder fix + batch-script
  parallelism + --kf50 GOP variants + Opus audio:** `--zlib-level` plumbed
  through all three encode paths. Dead `ZmbzEncoder` shadow fixed. M0+zstd
  parallelism (`$(nproc)`) replaces `max_jobs=1`. `--kf50` opt-in produces
  `stem-zlib-kf50.zmbc` / `stem-zstd-kf50.zmbc` variants. `--audio-codec opus`
  + `--opus-bitrate N` for FLAC→Opus. `GopStat::audio_compressed_bytes`
  field added for per-GOP audio size in reports.
- `7e7a41a`: **Historic-comment cleanup:** Removed historic ticket breadcrumbs
  from doc-comments + prose across 30 files, replaced `pre-O.9b` →
  `legacy per-frame` naming, silenced `clippy::doc_lazy_continuation`
  crate-wide.
- `a321b94` / `5a77b1c`: **Docs & Workspace consolidation:** Dropped deprecated
  `web/` shell, consolidated the pipeline, deleted `TASKS.md` (making
  `ROADMAP.md` the sole tracker), and introduced `knowledge.md` for agent
  contexts.

---

## §A — Active in-repo work

**Status:** 3 active open + 1 deferred post-1.0
. –`[x]` closed entries were stripped from
this tier body on 2026-07-25; their closure narratives remain in the
`[current]:` audit-trail entries above as canonical archaeology
record. Pick up , , or any time, no external blockers.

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
`--zlib-level`; after the `--mode` flag redesign, `warn_legacy_zlib_opts()`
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
compatibility with legacy tools.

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
Decoder side stays for legacy files.

### Giscus comments on web video gallery

**Status:** [ ] open — Priority: Medium — gated on §B.2 (Cloudflare deploy).

Integrate [giscus](https://giscus.app/) — comments via GitHub Discussions —
into the `zmbc-web-player/` watch view.

**Setup:** Public repo, Discussions enabled, giscus GitHub App installed,
HTTPS via Cloudflare Pages (§B.2). Configure at giscus.app for the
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

**Cross-ref:** `docs/spec/CRT_SHADERS.md` (design specification)

### S3 bucket management tool — upload portal + webplayer CDN

**Status:** [ ] open — Priority: Medium — gated on §B.2 (Cloudflare deploy).

Design and build a tool (CLI + optional web UI) to list, manage, and
upload `.zmbc` videos to S3-compatible object storage. Two buckets:

- **Upload bucket** (`zmbv-uploads`): Receives encoded `.zmbc` files
  from the encode farm or from users who encode locally. Write-only
  for unauthenticated users (with size/type limits); read/write for
  the operator.
- **CDN bucket** (`zmbv-cdn`): Public-read bucket served by the
  webplayer. Files are synced from the upload bucket after a review/
  publish step. HTTPS + CORS + `Range` request headers enabled.

**Design deliverables:**

1. **CLI tool** (`zmbc-s3` or similar):
   - `zmbc-s3 list [--bucket uploads|cdn]` — list files with metadata
     (size, encoding version, upload date, thumbnail reference)
   - `zmbc-s3 upload <file.zmbc> [--publish]` — upload to upload
     bucket; `--publish` also syncs to CDN bucket
   - `zmbc-s3 publish <filename>` — promote from upload to CDN
   - `zmbc-s3 rm <filename>` — remove from either bucket
   - Config via env vars (`AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`,
     `ZMBC_S3_ENDPOINT`, `ZMBC_S3_REGION`, `ZMBC_S3_UPLOAD_BUCKET`,
     `ZMBC_S3_CDN_BUCKET`)

2. **Web upload portal** (optional, adds to `zmbc-encode-farm` or
   a new `zmbc-web-portal` service):
   - Drag-and-drop upload with progress bars
   - File size validation (reject > N MiB before upload starts)
   - Upload to S3 presigned POST (no server-side buffering)
   - List/delete own uploads

3. **Webplayer integration**:
   - `manifest.json` generator that scans the CDN bucket and produces
     the capture manifest consumed by `zmbc-web-player/`
   - `Range` request support for streaming `.zmbc` files

4. **Pipeline integration**:
   - `zmbc-encode-farm` can auto-upload completed encodes to the
     upload bucket (config toggle)
   - Concat group outputs also auto-uploaded

**Tech stack considerations:**
- Rust `aws-sdk-s3` (via `aws-config` + `aws-sdk-s3` crates) for the
  CLI tool
- Python `boto3` for farm integration (or subprocess to the Rust CLI)
- S3-compatible: AWS S3, Cloudflare R2 (§B.2), Backblaze B2, MinIO
  (local dev)

**Gating:** Requires §B.2 (Cloudflare deployment) for the CDN bucket.
The upload bucket and CLI tool can be designed/built independently
with any S3-compatible provider (MinIO for dev, real provider for
production).

**Scope note:** ~40-60 person-hours for Rust CLI + farm integration;
+20-30 for the web upload portal.

---

## §C — Cosmetic / nice-to-have

**Status:** 3 open. Last-priority parking lot. Pick up when there's time;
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

**Status:** [ ] open — Priority: Low

All thumbnails and screenshots across the project are currently stored as
**PNG** (lossless). For demoscene captures (solid colours, sharp edges,
limited palette), AVIF offers significantly better compression than PNG at
perceptually lossless quality.

**Current PNG usage:**
- Studio thumbnail candidates — `canvas.toDataURL("image/png")`
- Browse card thumbnails — `canvas.toDataURL("image/png")`
- Desktop player screenshots — `screenshot.rs` writes PNG directly
- Report snapshots — `write_png` → `data:image/png;base64,…`
- Farm output thumbnails — PNG files alongside `.zmbc` outputs
- Local storage — `thumbnailBlob` typed as PNG in IndexedDB

**AVIF advantages:**
- ~50% smaller files vs PNG at equivalent visual quality for palette/flat-colour content
- Lossy + lossless modes (lossless is ~20% smaller than PNG)
- HDR and wide-gamut support (relevant for future XRGB8888 captures)
- WASM decoders available (`libavif` via `avif-wasm` or `@cloudflare/avif`)
- Supported in all modern browsers (Chrome 85+, Firefox 93+, Safari 16.1+)

**Scope:**
1. **Browser-side canvas → AVIF** — `canvas.toBlob(resolve, "image/avif")`
   works in Chrome 100+/Firefox 107+ (check runtime support with
   `canvas.toBlob(fn, "image/avif", quality)`). Degrade gracefully to PNG
   when AVIF is not available.
2. **Desktop player screenshot** — Add AVIF encoding via `ravif` crate
   (Rust AVIF encoder, Apache-2.0/MIT, no system `libavif` dependency).
3. **Rust reports** — Replace `png` crate with `ravif` for report snapshots.
4. **Farm output** — Change thumbnail extension from `.png` to `.avif` in
   `_write_metadata_and_thumbnails()` and `_find_thumbnail()`.
5. **Storage format** — Keep `thumbnailBlob` as generic `Blob` (already is),
   add `thumbnailMime: "image/avif" | "image/png"` field to
   `StoredVideo` for correct `Content-Type` on re-serve.

**Non-goals:**
- Do NOT convert existing `.png` thumbnails on disk — backward compat only.
- Do NOT add AVIF to the `.zmbc` container itself — this is purely for
  sidecar thumbnails / screenshots.
- Do NOT block §B.2 (Cloudflare deploy) on AVIF support — thumbnail format
  is independent of hosting.

---

## §B — Blocked (external resources)

**Status:** 3 blocked items. Cannot make progress without external input.

### §B.1 Zero screen tearing, no interleaving artifacts, no timing drift over 5+ minute playback

**Status:** [~] blocked on physical playback hardware + reference
captures on local disk.

R.1, R.8 (lockstep audio math via `cumulative_samples()`), and R.9 are
resolved — re-encode pipeline + clock math + audio fix remain installed.
Only the human-eye + capture-card visual check remains outstanding.

### §B.2 Cloudflare deployment (Phase 3.3)

**Status:** [~] blocked on Cloudflare accounts + domain + R2 bucket.

Four pieces, treated as one entry because they ship together:

- **§B.2.a** Configure Cloudflare Pages for static site hosting.
- **§B.2.b** Set up Cloudflare R2 bucket for `.zmbc` assets.
- **§B.2.c** Wire range-request support (CORS, `Range` headers) on R2.
- **§B.2.d** Deploy and validate end-to-end — load `.zmbc` from R2 →
  Wasm decode → WebGL render.

The web-player pipeline is shipped but the live deployment
(`zmbc-web-player/` → Cloudflare Pages) is gated on accounts.

Cross-references: (giscus is client-side and works with any static
host; no additional infra needed beyond what §B.2 already provides);
ARCHITECTURE.md §8.6 for the original architectural context.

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

The `.zmbc` container (Version 1) uses: **40-byte** header with `ZMBC`
magic, max dimension 8192 pixels, **32-byte** GOP lead-in (47-byte when
per-GOP time/audio is active), **16-byte** trailer.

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
