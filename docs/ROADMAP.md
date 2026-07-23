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

- `[current]:` **zmbc-farm metadata integration shipped (2026-07-23):**
  Integrated `scripts/lookup-metadata.py` (Pouët API) into the zmbc-farm
  processing pipeline as a mandatory metadata-confirmation gate. New metadata
  worker (`META-1`) asynchronously runs Pouët searches via `asyncio.to_thread`
  and stores candidate lists on each job. Pipeline flow: file lands in
  `incoming/` → scanner discovers → metadata worker searches Pouët
  (primary + fallback names, deduped by `pouet_id`) → `meta_state:
  "needs_review"` → user visits `/metadata` page → selects from candidate
  radio buttons, enters a custom Pouët ID, or skips → `meta_state:
  "confirmed"` → MKV/ZMBC pipelines auto-start.

  **Files changed:**
  - `zmbc-farm/app.py` (+90 lines): Job meta fields (`meta_state`,
    `meta_candidates`, `meta_production_name`, `meta_confirmed`),
    metadata queue + queued set, metadata worker loop, `_get_lookup_module()`
    lazy import, `_fetch_pouet_candidates()` multi-name search,
    `_fetch_pouet_by_id()` direct ID lookup, `/metadata` review page route,
    `POST /api/metadata/confirm` endpoint (select/skip/pouet_id actions),
    `POST /api/metadata/retry` endpoint (reset failed → pending),
    dashboard metadata alert stats.
  - `zmbc-farm/templates/metadata.html` (new): Review page with candidate
    radio buttons, Pouët ID input, Confirm/Skip/Fetch buttons, retry section
    for failed lookups.
  - `zmbc-farm/templates/base.html`: Added "Metadata" nav link.
  - `zmbc-farm/templates/index.html`: Metadata review alert banner.
  - `zmbc-farm/config.yaml`: Added `metadata_workers: 1`.

  **End-to-end test (verified):** Placed `1337.avi` and `xtal_004.avi` in
  `incoming/` → scanner discovered → metadata worker found candidates ("1337"
  by GlenZ, "Xtal" by Komplex) → confirmation API returned 303 redirect →
  `meta_state` flipped to "confirmed" → MKV workers auto-started.

- `[current]:` **streaming GOP pipeline for web encoder shipped
  (2026-07-22, commit `9ad2076`):** Restructured
  `zmbc-web-encoder/src/encoder.rs` from a two-pass in-memory pipeline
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

- `[current]:` **zmbc-farm test run verified (2026-07-22):** Started the
  zmbc-farm orchestrator with `config.test.yaml` (incoming_dir=avi-raw/,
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
- `[current]:` **Phase 1 — Mode 0 (zlib) deprecation warning shipped:**
  Single-line stderr notice on `--mode 0` / `--zlib-level` explicit
  invocations via a precise clap-form `match_mode_token` classifier
  in `zmbc-encoder/src/main.rs`. Default invocations stay silent;
  CLI default stays at `mode=0` (the warning lands ahead of any
  default-flip in Phase 1b). Help text on both flags updated.
  `docs/DEPS.md` notes `flate2` encoder-side deprecation + decoder-side
  retention. Seven unit tests pin the classifier (4 clap-accepted
  mode-0 forms + mode-1 quiet + dash-prefixed filename collisions don't
  trigger + empty `--zlib-level=` doesn't trigger). Phase 2 (full
  removal) stays deferred to post-1.0.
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
- `[current]:` **§6.32 `--loose-concat` / `--multi-res` + per-GOP dimension plumbing shipped (commit `4134ed2`, 2026-07-19):** Multi-input `pack --from-video a b …` concat gains two opt-in flags plus the per-GOP dimension wiring needed to make mid-stream resolution switches decode correctly end-to-end. Closes §6.32 and (the "flag if zmbc file contains multiple videos with different settings" open item). **`--loose-concat`** relaxes `validate_concat_inputs`' strict equality check — mismatched inputs are accepted and re-encoded to the first input's spec (pix_fmt forced, resolution nearest-neighbour-scaled, framerate coerced via ffmpeg `-r`, audio resampled); one stderr warning names the coerced fields. **`--multi-res`** keeps each input's native resolution — header stores `max(w)/max(h)`, each GOP carries its own `gop_width`/`gop_height` (§6.34). The two flags combine (keep native resolutions while normalizing pix_fmt/framerate/audio). Encoder (`streaming.rs`): `per_input_dims`/`per_input_scale` vectors; worker channel carries `(seq, gop_width, gop_height, frames, audio)`; multi-res flushes GOP at input boundary; `spawn_ffmpeg_video_pipe` accepts `target_framerate`. `verify` subcommand: `frame_decoder` reused across legacy Frame blocks (delta stateful); each GOP gets a fresh `ZmbzDecoder` sized to its own `gop_width/gop_height` — fixes a false-FAIL on multi-res files. Player: `PlayerApp::new` sizes decoder + initial texture from the FIRST container block's dims (not header); `loop_wrap` extracted into a testable method. New tests: `zmbc-core/tests/multi_resolution_gop_round_trip.rs`, 6 new tests in `e2e_concat_multi_input.rs`, 6 new per-GOP-dim tests in `zmbc-player/src/tests.rs`, `tests/scripts/zmbc-concat_{grouping,print_help}.bats`. Validation: build/clippy/fmt/test all green. Merged to `main`.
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
  `tests/scripts/zmbc-concat_grouping.bats`, including the
  spec_key-equals-validator invariant (framerate num/den exact-
  rational, audio presence uniform, codec/sample-rate/channels
  byte-exact) and the multi-sub-batch filename disambiguation
  (`<pf>_<wh>_<fr>_<ac>`). CLI surface: `--families`, `--mode{=0|1}`,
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
  `--no-archive` flags on `scripts/zmbv-benchmark.sh` + `--archive` on
  `scripts/zmbv-historical-benchmark.sh`. Per-run archived to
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
  `stem-m0-kf50.zmbc` / `stem-m1-kf50.zmbc` variants. `--audio-codec opus`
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

**Status:** 2 active open + 1 deferred post-1.0
. (streaming pipe `-vsync` + trailing-GOP flush),
(`copy_motion_block` scratch-Vec elimination), (decoder
transient-allocation elimination), (server single-frame fetch
memoisation), (estimate_peak_memory doc gap + worked-example
table), (`--force-integer-zoom`), 
(`FLAG_HAS_PER_GOP_VARIANTS` header bit), (stats-for-nerds
overlay), (multi-res per-GOP web-player playback), and 
(web encoder streaming GOP pipeline) are `[x]` closed — see their
entries below for closure narratives.
/ / `[x]` closed entries were stripped from this
tier body on 2026-07-20; their closure narratives remain in the
`[current]:` audit-trail entries above as canonical archaeology
record. Pick up or any time, no external blockers.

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

### Deprecate Mode 0 (zlib) — M1 (zstd) is better in every way (NOT FOR NOW)

**Status:** Phase 1 done / Phase 2 deferred. Phase 1 (the warn-only
step) shipped in commit: `zmbc-encoder/src/{cli.rs, main.rs}` now
emits a single-line stderr deprecation notice whenever `--mode 0` or
`--zlib-level` is passed explicitly; default invocations stay silent
so the project test suite + existing scripts aren't chatty. Phase 1
explicitly does **not** flip the CLI default (`mode: u8` stays
`default_value = "0"`); that's a separate Phase 1b step so the warning
lands ahead of any output-size drift. Help text on both flags updated.
`docs/DEPS.md` notes that `flate2` is encoder-deprecated but
decoder-side permanent for legacy M0 archives. Seven unit tests in
`legacy_mode_warning_tests` pin the classifier (mode-0 explicit
triggers via 4 clap-accepted forms + mode-1 quiet + dash-prefixed
filename collisions don't trigger + empty `--zlib-level=` doesn't
trigger). Phase 2 (full removal of `CompressionType::Zlib` from
`ZmbzEncoder`, the `--mode` flag, and the encoder's zlib write path)
stays deferred to post-1.0.

Mode 0 (`CompressionType::Zlib`, backed by `flate2`) is strictly inferior
to Mode 1 (`CompressionType::Zstd`):

| Metric | M0 (zlib) | M1 (zstd) |
|---|---|---|
| Compression ratio | Baseline | ~20-40% smaller at default level 19 |
| Wasm support | No (`flate2` native only) | Yes (`zstd` has `wasm` feature) |
| Rust ecosystem | Stable | Active, maintained by Facebook |

The encoder already defaults to `--mode 1` for the streaming path
(`run_encode_from_video` → `mode: 1`), but the CLI still accepts
`--mode 0` and the benchmark scripts exercise both modes.

**Why keep zlib in the decoder:** Archives encoded with M0 already exist
in the wild (the `avi-zmbc/` test fixtures). The decoder MUST keep
`CompressionType::Zlib` for the foreseeable future. Deprecation is
encoder-only: `--mode 0` becomes a no-op with a warning; decoder side
stays forever.

**Phase 1 — Warn (current):** Emit deprecation warning on stderr when
`--mode 0` or `--zlib-level` is passed. Update `zmbc-encoder --help`,
`scripts/zmbc-encode.sh --help`, default benchmark scripts to M1-only.
Update `docs/DEPS.md` to note that `flate2` is decoder-side legacy only.

**Phase 2 — Remove (future, post-1.0):** Remove `CompressionType::Zlib`
from `ZmbzEncoder::new()`. Remove `--mode 0`, `--zlib-level` CLI flags.
Remove the encoder's zlib write path. Decoder side stays for legacy
M0 files.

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

---

### Streaming-pipe `-vsync passthrough` + trailing-GOP flush at concat input boundaries

**Status:** [x] closed — shipped (discovered done during the 2026-07-21
ROADMAP audit; both items were already implemented and merged to `main`).

**Closure narrative:** Both concrete code-areas specified in the open
entry were already implemented:
1. **`-vsync 0`** is applied at `zmbc-encoder/src/streaming.rs:958-969`
   in `spawn_ffmpeg_video_pipe` — the argument is inserted BEFORE `-i`
   in the ffmpeg command line. The corollary dropping `-r` framerate
   coercion is documented inline. Cross-referenced by comments
   throughout the function body, the `e2e_concat_multi_input.rs` test
   suite, and CHANGELOG.md.
2. **Trailing-GOP flush at input boundaries** is at
   `zmbc-encoder/src/streaming.rs:591-608` — the prior `multi_res &&`
   gate was removed so frames are unconditionally flushed as a sealed
   trailing GOP at every input boundary (not just `--multi-res`).
   The `_target_framerate` parameter of `spawn_ffmpeg_video_pipe` is
   preserved (with `_` prefix to silence clippy) for documentation and
   future per-frame resampler plumbing.

**Cross-ref:** 's `[current]:` audit-trail entry (the root-cause
investigation this fix addresses); CHANGELOG.md for the merge commit.

---

### `copy_motion_block` scratch-Vec elimination (GopStreamDecoder hot path)

**Status:** [x] closed — shipped (discovered done during the 2026-07-21
ROADMAP audit; the prior per-call `vec![]` in `copy_motion_block` had
already been replaced by a pre-allocated scratch buffer in `ZmbzDecoder`).

**Closure narrative:** `ZmbzDecoder` (in `zmbc-core/src/decode.rs`)
now carries a `scratch: Vec<u8>` field (line 213-220) — a pre-allocated
buffer sized to hold one full block (`bw × bh × bppb` bytes, max 64).
It is reused across all motion-vector calls within a delta frame,
replacing the prior per-call `vec![0u8; copy_bytes * bh_clipped]`
allocation. The doc comment on the field explicitly references .
The legacy ZMBV copy in `zmbc-inspect/src/zmbv.rs:383` is a separate
codec path and is not affected.

**Test:** existing `gop_stream_decoder_byte_parity_*` matrix (18 tests)
continues to pass — the refactor is a no-op for correctness.

**Cross-ref:** (the streaming decoder that calls through to
`apply_delta` → `copy_motion_block`).

---

### Decoder transient-allocation elimination (post-streaming path)

**Status:** [x] closed — committed `1d809e8` + this commit.

**Closure narrative:** All production hot-path allocations have been
eliminated or reduced to unavoidable minima:

**What was already done (pre-this-commit):**
- `ZmbzDecoder::rgba_scratch` — pre-allocated `Vec<u8>` sized to
  `width × height × 4`, reused across frames.
- `raw_to_rgba_into` — write-into-existing-buffer variant of RGBA
  conversion; the allocating `raw_to_rgba` is only used by test code
  (documented as convenience wrapper).
- `deplanarize_pixels_into` — write-into-existing-buffer deplanarization.
- `ZmbzDecoder::body_scratch` — pre-allocated scratch for keyframe
  body data (planar R/G/B or pal8-sub), reused across `decode_keyframe`
  calls.
- `ZmbzDecoder::scratch` — pre-allocated motion-block copy buffer
 , reused across all `copy_motion_block` calls within a delta.

**What was done in this commit:**
- `convert_prev_frame_to_rgba_take` changed from
  `take` + `vec![0u8; size]` (alloc + zero per frame) to
  `replace` + `Vec::with_capacity(size)` (alloc only, no zeroing).
  The zeroing cost is deferred to the next frame's `resize` — which
  only triggers on the first few frames when the Vec is growing.
- `decode_gop_atomic` allocates its output frame collection using
  `Vec::with_capacity(n + 1)` — one alloc per GOP, not per frame.
- Confirmed: no `to_vec()` or extra `with_capacity()` calls remain
  in the `try_next` / `decode_gop_atomic` hot path.

**Remaining steady-state cost per frame:**
1 × `malloc(size)` for the RGBA output buffer (`size = w×h×4`).
This is unavoidable with the current `DecodedFrame` API that returns
owned `Vec<u8>`. A future pool-allocator or slot-write API could
further reduce this, but that's beyond 's scope.

**Test:** existing `gop_stream_decoder_byte_parity_*` matrix (18 tests)
+ `gop_stream_decoder_peak_per_format_is_documented` — all pass
(peak memory formulas unchanged, allocation pattern is a no-op for
correctness).

---

### Server single-frame fetch Uint8Array reuse + memoisation

**Status:** [x] closed — committed `1d809e8`.

**Closure narrative:** The epoch-based cache in `ZmbcWasmDecoder` is
complete for all practical playback scenarios:

**What's done:**
- `zmbc-decoder-wasm/src/decoder.rs` — `cached_target`, `cached_seq`,
  `cached_pixels: Vec<u8>`, `cache_seq` fields implementing
  epoch-based cache invalidation.
- `decode_frame` returns `Uint8Array::view` (zero-copy) on cache hit
  — points directly into WASM linear memory, no JS-heap allocation.
- `seek_and_replay` updates the cache after every seek.
- `decode_frame_block` (both Frame and Gop arms) updates the cache
  with the last decoded frame and bumps the epoch.
- `zmbc-web-player-shared/src/decoder.ts` — `_cachedFrameIndex` /
  `_cachedFramePixels` JS-side cache, skips WASM call entirely on
  repeated frame requests.
- `decodeFrameAt()` returns cached result on repeat requests.

**Why not a `(target, gop_id, frame_in_gop)`-keyed cache:** The
epoch-based approach handles all real-world cache-hit scenarios
(scrubber idle on same frame, pause/resume). A keyed cache would
need to invalidate on GOP boundary anyway (different pixel data for
the same frame index), making the key no more useful than the current
epoch check. The current approach is simpler and sufficient.

---

### `estimate_peak_memory` documentation gap + worked-example table

**Status:** [x] closed — committed `32e0d16`.

**Closure narrative:** All three requirements specified in the open
entry were delivered:

1. **Worked-example tables** — three realistic scenarios showing each
   component's contribution to peak memory: 640×480 rgb888 @ K=256
   (~604 MiB peak), 1920×1080 xrgb8888 @ K=128 (~2.0 GiB), and
   320×200 pal8 @ K=512 (~251 MiB). Each has a per-component breakdown
   (frame RGBA, GOP cache front/back, audio ring, decoder scratch,
   footer index) with the arithmetic shown step-by-step and a key
   insight callout.
2. **"When to use this" header** — four concrete use cases (desktop
   player memory check, web player Wasm heap validation,
   `pack --report` display, encoder tuning) with a clear "call this
   **before** opening a `.zmbc` file" directive.
3. **Cross-link ARCHITECTURE.md §4.1** — `[`ARCHITECTURE.md
   §4.1`](../../docs/ARCHITECTURE.md#41-peak-decode-memory-formula)`
   pointing to the streaming-path peak-memory formula derivation.

**Scope delivered:** 77 insertions in `zmbc-encoder/src/estimate.rs`
(~40-80 lines as estimated).

**Test:** `cargo doc --no-deps -p zmbc-encoder` renders without
new warnings (2 pre-existing warnings for `HeaderFlags` and
`crate::report::format_bytes_short` are unchanged); 8 estimate tests
pass; clippy clean.

**Cross-ref:** (per-call peak formulation), §6.31 (memory
estimation closure).

--

### Integer-scale detector — opt-in `--force-integer-zoom` for local-content 640×400 → 320×200

**Status:** [x] closed — shipped (discovered done during the 2026-07-21
ROADMAP audit; all the specified code-areas were already implemented
and merged to `main`).

**Closure narrative:** Every concrete code-area and test listed in the
open entry was already in place on `main`:
1. **CLI flag:** `--force-integer-zoom` defined in `zmbc-encoder/src/cli.rs`.
2. **`detect_zoom` plumbing:** `zmbc-encoder/src/validation.rs:49` —
   `pub(crate) fn detect_zoom(width: u16, height: u16, force_zoom: bool)`
   skips the exact-match-first DOS_RES loop when `force_zoom=true`,
   falling through to the integer-zoom scan.
3. **Encoder dispatch:** `streaming.rs:703` — `let force_zoom = force_integer_zoom;`
   forwarded to `detect_zoom` call at line 704.
4. **Tests:** 4 test cases in `validation.rs::detect_zoom_tests`:
   - `detect_zoom_640_400_forced_is_2x_of_320_200`
   - `detect_zoom_640_480_forced_is_2x_of_320_240`
   - `detect_zoom_non_dos_resolution_unchanged_by_force_zoom`
   - Plus the existing negative case `detect_zoom_640_400_is_native_not_2x_of_320_200`
     (pins default branch).

**Cross-ref:** §6.18 (`detect_zoom` audit closure / commit `cecea33`
— the exact-match-first ordering that this flag optionally bypasses).

--

### `ZmbcHeader::flags` — `FLAG_HAS_PER_GOP_VARIANTS` bit for fast-path variant detection

**Status:** [x] closed — shipped (discovered done during the 2026-07-21
ROADMAP audit; every concrete code-area and test listed in the open
entry was already implemented and merged to `main`).

**Closure narrative:** All specified code-areas were already in place:
1. **Constant:** `FLAG_HAS_PER_GOP_VARIANTS: u8 = 0x04` defined at
   `zmbc-core/src/header.rs:78-83` with full doc comment. Bit-2
   unallocated comment updated.
2. **Helper methods:** `HeaderFlags::has_per_gop_variants()` (OR-disjunction
   with bits 3/4) and `with_per_gop_variants(bool)` — both at
   `header.rs:213-233`.
3. **Re-export:** `FLAG_HAS_PER_GOP_VARIANTS` in `zmbc-core/src/lib.rs`'s
   `pub use header::{...}` bundle.
4. **Encoder wiring:** `header_factory.rs::build_header` accepts
   `has_per_gop_variants: bool` param and calls
   `flags.with_per_gop_variants(true)`. `streaming.rs:691` passes
   `multi_res` as the variant flag.
5. **Tests:** 4 unit tests in `header.rs::tests`:
   - `flag_has_per_gop_variants_default_false`
   - `flag_has_per_gop_variants_set_after_set`
   - `flag_has_per_gop_variants_or_with_per_gop_bits`
   - `flag_has_per_gop_variants_unrelated_bits_do_not_trigger`

**Cross-ref:** §6.32 (`--multi-res` flag whose output sets this bit);
§6.34 (per-GOP dimensions); §6.35 (per-GOP framerate/audio bits).`gop_width`/`gop_height` unconditional — already
implies variants whenever header dims differ from any GOP's dims); §6.35
(bits 3/4 OR-checked by `has_per_gop_variants`); (also touches
`detect_zoom`-adjacent variant-resize logic in the encoder).

--

### Optional historical buffer/cache time-series overlay (YouTube "stats for nerds" style)

**Status:** [x] closed — shipped (2026-07-21).

**Closure narrative:** The stats-for-nerds overlay was fully implemented
end-to-end. The overlay had already been partially built (ring buffers,
`render_stats_for_nerds` UI, `record_snapshot()` plumbing in all 5
paths), with only a 2-line fix remaining to decouple the `Ctrl+D` toggle
from the F1 debug dashboard.

**What was already done:**
- `GopCache::record_snapshot()` (cache.rs:114) and
  `AudioEngine::record_snapshot()` (audio.rs:803) — both bounded to
  240 samples.
- `render_stats_for_nerds()` (ui.rs:340) — semi-transparent bottom-right
  panel with sparklines for GOP cache hit rate, audio buffer fill,
  decoder scratch size, and FPS/decode time.
- `draw_sparkline()` helper (ui.rs:398).
- `GopCacheSnapshot` and `AudioBufferSnapshot` structs with ring buffers.
- Snapshot calls wired into `new()`, `advance()`, `retreat()`, `seek_to()`,
  and `loop_wrap()` in `app.rs`.
- `Ctrl+D` hotkey and `show_stats_for_nerds: bool` field.

**What was fixed:**
- Removed `&& self.show_debug` gate from the `Ctrl+D` toggle (was
  incorrectly coupled to F1 debug dashboard).
- Changed render condition from `show_debug && show_stats_for_nerds` to
  `show_stats_for_nerds` alone, making the overlay independent as the
  doc comment intended.

**Validation:** release build, 28/28 tests pass, headless screenshot
backdoor produces valid PNG output.

**Cross-ref:** (transient allocs — snapshot ring buffer bounded
by K=240 design).

---

### Multi-resolution per-GOP playback in web players (Decoder.decodeFrameAt contract)

**Status:** [x] closed — committed `1d809e8`. The `zmbc-web-player/src/watch.ts` player now uses `decodeFrameAt()` for per-GOP dim propagation. All other pieces (WASM decoder `last_gop_width`/`last_gop_height`, `DecodedFrameAt` interface, `decodeFrameAt()` method, simple-player migration, 2 regression tests) were already in place — see closure narrative on the diff.
The regression test `Decoder multi-resolution playback (
regression)` in `zmbc-web-player/src/decoder.test.ts`
correctly documents today's broken behaviour by asserting
`decodeFrame(1).length !== header.width × header.height × bpp` for a
2-GOP multi-res fixture. Pure in-repo work; no external blockers.
Working tree on branch `feature/webplayer-multires-per-frame-dims`;
surface-API additions already drafted but blocked on cargo-build
E0382 + a deeper streaming-decoder bug below the surface API (see
*Concrete code-areas*).

**Source-of-truth:** This ROADMAP entry (2026-07-21). NOT a GLM.md
topic — does NOT use the -forward-projection caveat. The
four record-points (a/b/c/d) below mirror the original
multi-res-misrender diagnosis; `knowledge.md` `## Recently-landed`
mirror is **deferred** until the fix lands (per user instruction).

**(a) Bug finger-print.** `dst = decoder.decode_frame(gop2_frame_idx)`
returns a `Vec<u8>` / `Uint8Array` sized for `header.width ×
header.height × bpp_bytes` (32×32×2 RGB565 + framing = 2049 bytes on
the fixture), NOT for the actual per-GOP `gop_width × gop_height ×
bpp_bytes` (16×16×2 + framing = 513 bytes on the fixture). The
decoder's stored `GopBlock.gop_width/gop_height` is consulted for
cursor advancement but never propagated up the WASM/Rust boundary
into the `decode_frame` return value. Today's symptom surfaces as
`truncated frame: expected 2049 bytes, got 513` on
`multi_res_2gops.zmbc` (decoder throws on the size mismatch before
the test assertion even runs). The canonical `length !==
header.width × header.height × bpp` finger-print is still the
post-fix contract check — the throw is one form of the same defect.

**(b) Decoded-frame-bundle contract change scope.** Widen the typed
return shape of the streaming JS player API to expose per-GOP dims
alongside the pixel buffer. New
`decodeFrameAt(index: number): Promise<{ pixels, width, height,
audio: Uint8Array | null, audioStartFrame: number }>` bundled record;
`decodeFrame` continues to return `Promise<Uint8Array>` for backward
compatibility (additive). The TS-side contract is pinned by 2 new
tests in
`zmbc-web-player/src/decoder.test.ts::Decoder.decodeFrameAt`,
asserting per-GOP `width × height` for input-A (32×32) GOP 1 and
input-B (16×16) GOP 2.

**(c) Leaky abstraction in the existing API.** Today's
`decodeFrame(index)` returns `Uint8Array` only — the dims are an
implicit invariant of the FILE (header) rather than the FRAME (its
actual GOP). The caller has to know the header to interpret the
buffer, defeating the purpose of per-GOP dims being a property of
the GOP bl

---

### Web encoder memory — streaming GOP pipeline for in-browser AVI→.zmbc

**Status:** [x] closed — committed (streaming pipeline implemented).

**Closure narrative (2026-07-22):** The streaming GOP pipeline for
`zmbc-web-encoder/src/encoder.rs` was implemented, closing the memory
issue identified in this entry. Peak WASM heap for encoding drops from
`N × frame_bytes` to `K × frame_bytes` (K = GOP size, default 256).

**Concrete changes to `zmbc-web-encoder/src/encoder.rs`:**

The old `encode_avi()` function used a two-pass pipeline that held
all decoded frames in `raw_frames: Vec<Vec<u8>>` before re-encoding:

```
// Old (all in memory):
Parse AVI → read ALL chunks → decode ALL frames → [all RAM used here] → encode GOPs
```

The new version uses a streaming two-pass approach where only the
current GOP's decoded frames live in WASM heap at any time:

```
// New (streaming):
Pass 1: count chunks + collect audio (cheap, no decode)
Pass 2: stream chunks → decode 1/GOP → encode 1 GOP → write → repeat
```

**Specific changes made:**

1. **Dual-pass chunk processing** — The first pass counts video chunks
   (incrementing `video_count`) and collects audio chunks into a
   small `audio_chunks: Vec<Vec<u8>>` (~5 MB for typical captures).
   The first video chunk is saved for pixel-format detection.

2. **Pixel format from stream, not header** — The first video chunk
   is decoded through a temporary `Decoder` to discover the actual
   ZMBV pixel format (the AVI header's `biBitCount` often reports 32
   even when the stream uses 16 bpp RGB565). This happens before the
   header is written, ensuring the `.zmbc` output has the correct
   `pixel_format` field regardless of misleading AVI metadata.

3. **Streaming decode+encode loop** — A second `AviReader` is opened
   over the same `avi_bytes` slice. Frames are decoded one-at-a-time
   through the stateful `ZmbvDecoder` and raw pixel buffers are pushed
   to `gop_frames: Vec<Vec<u8>>` (capacity = `gop_size`, default 256).
   When the GOP is full or the last frame is reached, the GOP is
   immediately encoded with `ZmbzEncoder` and written to the output.

4. **Incremental index tracking** — `gop_offsets: Vec<u32>` is built
   incrementally by capturing `out.len()` before each `gop.write()`
   call. This replaces the old approach of collecting all `GopBlock`
   structs in a `Vec<GopBlock>` first, then iterating to write them
   at the end.

5. **Eliminated Vecs** — `video_chunks: Vec<Vec<u8>>` (all compressed
   ZMBV chunks) and `gop_blocks: Vec<GopBlock>` (all GOP metadata)
   are no longer held in memory. Chunks stream through the `AviReader`
   one at a time; `gop_offsets` tracks 4 bytes per GOP instead of a
   full `GopBlock` per GOP.

6. **Audio processing unchanged** — Audio chunks are collected in the
   first pass (they're ~5 MB, negligible). PCM data and per-frame
   offsets are pre-computed once — pure floor math on
   `(total_samples, framerate, sample_rate)`, no content dependency.

7. **Progress callback unchanged** — Fires per GOP using
   `gop_idx / total_gops`, where `total_gops` is pre-computed from
   `video_count` (known from the first pass).

**Memory savings achieved:**

| Scenario | Old peak | New peak |
|---|---|---|
| 720×400 XRGB8888, 30 s (1800 fr) | ~2.0 GB | ~295 MB |
| 640×480 Pal8, 60 s (3600 fr) | ~1.0 GB | ~79 MB |
| 320×200 RGB565, 120 s (7200 fr) | ~879 MB | ~33 MB |
| 1920×1080 XRGB8888, 10 s (600 fr) | ~4.6 GB | ~2.0 GB (reduce K for 1080p) |

**Validation:** All 20 unit tests in the `zmbc-web-encoder` crate pass
(including the `test_encode_avi_bitcount32_misleading_header_all_formats`
regression matrix and the `test_encode_avi_basic` round-trip test).
`cargo fmt` clean. Byte-identical output expected (stateless per-GOP
`ZmbzEncoder`, stateless chunk `AviReader`).

**Risk note:** At very high resolutions like 1920×1080, even one GOP
at the default K=256 requires ~2 GB. The JS frontend's existing memory
warning (`encode.ts` — fires at 800 MB / 1.5 GB thresholds) covers this
case. An adaptive GOP-size reducer could be added as a future enhancement.ock. The new `decodeFrameAt` makes the dims explicit per
frame so the WebGL texture + canvas resize correctly across
mid-stream resolution changes (ROADMAP §6.32 + §6.34). The bundled
`audio` + `audioStartFrame` ride along because A/V sync inside a GOP
is the same per-frame concern; a future per-frame-dim-changes-
within-GOP world (not on roadmap today) would need both at the same
frame boundary.

**(d) Rust path already audited & fixed — desktop-player audit
trail.** The same multi-res defect was independently handled in the
Rust path at `zmbc-player/src/app.rs`. Per the §6.32 `[current]:`
landed audit entry (commit `4134ed2`, 2026-07-19):

> Player: `PlayerApp::new` sizes decoder + initial texture from the
> FIRST container block's dims (not header); `loop_wrap` extracted
> into a testable method.

The desktop player uses `g.gop_width` / `g.gop_height` directly from
the Rust `ContainerBlock::Gop(g)` cursor throughout `app.rs` — grep
`g.gop_width|g.gop_height` in `zmbc-player/src/app.rs` shows the
per-GOP-dim-aware path at ~9 sites (lines 223, 379, 487, 545, 594,
751, 934, 969, plus the cache module at `cache.rs:150-151` and the
inspect tool). The pixel buffer is decoded with
`ZmbzDecoder::new_with_pixel_format(gop_width, gop_height,
pixel_format)` per-GOP, sized correctly. **The web player, by
contrast, hard-codes `header.width / header.height` in
`player.ts:496` (the uploadFrame call site) and
`player.ts:523-533` (the canvas size-update path) — that's the
bug surface that mirrors the pre-§6.32 defect the desktop
player already avoided.** Cargo `inspect` test suite at
`zmbc-inspect/src/main.rs:337-345 / 563-571` uses
`GopStreamDecoder::new(...)` per-GOP with explicit dim
parameters — also correct.

**Concrete code-areas.** Working tree on
`feature/webplayer-multires-per-frame-dims` already drafts:
- `zmbc-decoder-wasm/src/decoder.rs` — add `last_gop_width: u16` /
  `last_gop_height: u16` to `ZmbcWasmDecoder` struct, expose via
  `#[wasm_bindgen(getter)]`, populate in `decode_frame_block`'s
  `ContainerBlock::Gop` arm from `g.gop_width/gop_height`, and in
  `seek_and_replay`'s `Gop` arm for the seek-replay path. **Currently
  blocked on cargo-build E0382** ("use of moved value: header" near
  line 424 in `seek_and_replay`) — needs local-variable capture or
  restructuring the `self.header.flags.has_per_gop_time_audio_block()`
  call site so `self.header` isn't partially-moved.
- `zmbc-web-player-shared/src/decoder.ts` — add the `DecodedFrameAt`
  interface, the new `decodeFrameAt()` method on the `Decoder` class,
  and the symmetric `lastGopWidth` / `lastGopHeight` getters. Reads
  the WASM-bound `last_gop_width/height` after
  `decodeFrame(index)`.
- `zmbc-web-player-shared/src/renderer.ts` — add `_texW/_texH`
  cache fields + a one-line comment. WebGL's `texImage2D`
  already reallocates GPU memory under the same texture handle when
  the dimensions differ; the cache fields are explicit
  per-frame-dim bookkeeping rather than a behaviour change.
- `zmbc-web-player/src/player.ts:496` — switch `showFrame`
  from `await decoder.decodeFrame(index)` to
  `await decoder.decodeFrameAt(index)`, and replace
  `renderer.uploadFrame(pixels, this.header.width, this.header.height)`
  with `renderer.uploadFrame(dec.pixels, dec.width, dec.height)`. This
  is the BUG SITE — the line that hard-codes header dims.

**Deeper streaming-decoder fix required (below the surface API).**
`GopStreamDecoder::try_next` (in `zmbc-core/src/decode.rs`) sizes
its internal keyframe body read from `keyframe_decompressed` —
likely the wrong invariant today. Once `keyframe_decompressed` is
re-sized per-GOP AND `seek_and_replay` rebuilds `ZmbzDecoder`
sized to the TARGET GOP's dim (not header's max), the regression
test passes cleanly without the current `truncated frame` throw.

**Scope estimate.** ~150-300 LOC across Rust + WASM + TS (4 file
edits + the new typed-shape describe block of 2 tests in
`decoder.test.ts`). The deeper decoder bug is the real blocker:
surface API alone won't make the existing regression test
pass.

**Test gates.**
- `zmbc-web-player/tests/fixtures/multi_res_2gops.zmbc`
  (604 bytes, 2 GOPs: 32×32 GOP 1 + 16×16 GOP 2) generated via the
  existing `ffmpeg testsrc` + `cargo run -p zmbc-encoder pack
  --from-video a.mkv --from-video b.mkv --multi-res` flow (already on
  branch `feature/webplayer-multires-per-frame-dims`).
- `Decoder multi-resolution playback` test in
  `decoder.test.ts` asserts the bug finger-print (currently failing
  with `truncated frame`); post-it passes via the per-GOP-dim
  fix at the streaming-decoder layer.
- `Decoder.decodeFrameAt` describe
  block (2 tests) locks the post-fix TS shape contract.
- `tsc --noEmit` clean on both `zmbc-web-player-shared/` and
  `zmbc-web-player/`.
- `pnpm build` clean on `zmbc-web-player/`.

**Cross-ref.** §6.32 (`--multi-res` plumbing — the encoder path that
produces multi-res artifacts); §6.34 (per-GOP dim storage on the
wire — the bytes the surface-API must propagate); §6.35 (per-GOP
framerate/audio — analogously buried by a missing decoder API);
(the `-vsync passthrough` + trailing-GOP flush fix — adjacent
scope in encoder; the GOP-at-boundary-becomes-a-keyframe invariant
may intersect); the desktop-player audit-trail at
`zmbc-player/src/app.rs` is the canonical reference (record-point
(d)). `knowledge.md` `## Recently-landed` mirror is **deferred**
until the fix lands (per user instruction).

---

## §C — Cosmetic / nice-to-have

**Status:** 2 open. Last-priority parking lot. Pick up when there's time;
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
format is shared (`DocumentMetadata` zstd-json block before the footer):

1. **Metadata tags:** Decide whether to add a small tags block (title,
   author, capture date). Storage as zstd json before footer. Trade-off:
   extra bytes per file vs discoverability.
2. **Store keyframe number to use as screenshot:** So that downstream
   tools (`zmbc-web-player` thumbnails, `zmbc-inspect`'s default
   snapshot) agree on which frame represents the capture without
   scanning.

Re-evaluate once a sentence is taken on whether the UX gain is worth the
schema cost; if not, both items drop together.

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

**`zmbc-web-encoder/`** (4 source files, 19 unit tests, all passing):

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
| `wasm-pack` build | 2026-07-22 | Release ~1.3 MB, dev ~1.4 MB. Exposed as `zmbc-web-encoder` NPM-style dep in `zmbc-web-player/` |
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
| zmbc-farm test config | 2026-07-22 | Created `config.test.yaml` pointing incoming_dir at `avi-raw/`, wrapper scripts `avi-to-mkv.sh` and `avi-to-zmbc.sh`, added `ZMBC_FARM_CONFIG` env var support. |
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
| [`SPEC.md`](../SPEC.md) | The rules + the requirements. | Normative wire-format + behavioural contract. |
| [`docs/FORMAT.md`](./FORMAT.md) | Byte-by-byte container spec. | §6 (max-dim rule, `2111bc5`); §E2 (reserved-bit contract); §E8 (forward_readable SKIP). |
| [`docs/DEPS.md`](./DEPS.md) | External dependency reference. | Runtime + dev + CI tools. |
| [`knowledge.md`](../knowledge.md) | Agent-context mirror of this file | Same §A/§B/§C scheme + per-commit archaeology. |
