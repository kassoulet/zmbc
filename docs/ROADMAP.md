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

*Kept here for historical context previously tracked in TASKS.md. **Old § IDs
preserved on purpose** — search-by-commit and blame must remain stable.*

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
  workspace (`zmbc-server/src/decoder.rs` ×3, `zmbc-player/src/{app,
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
    and `zmbc-server/src/decoder.rs` (1 persistent `ZmbzDecoder` per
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
  copies from `zmbc-web-player-simple/` + `zmbc-web-player/`. tsc --noEmit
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
  cargo-deny in CI, zmbc-player/src/main.rs split, zmbc-server/lib.rs split,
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

**Status:** 3 active open + 1 deferred post-1.0
 + 4 GLM-derived efficiency/observability tier (
scratch Vec, transient allocs, server memoization, 
doc gap) + 1 integer-scale detector opt-in (, local-content
640×400 → 320×200) + 1 header-variant-meta flag (, fast-path
variant-detection bit at `ZmbcHeader::flags` 0x04) + 1 optional
stats-for-nerds overlay (, YouTube-style buffer-history
sparklines). / / `[x]` closed entries were stripped
from this tier body on 2026-07-20; their closure narratives remain
in the `[current]:` audit-trail entries above as canonical archaeology
record. Pick up or any time, no external blockers;
-are all in-repo work, zero external dependencies.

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

**Status:** [ ] open — Priority: Medium — fix scope was specified
verbatim in `knowledge.md`'s `✅ done` entry + the corresponding
`[current]:` Recently Landed audit-trail entry.

**Source-of-truth:** 's `[current]:` Recently Landed audit-trail
entry (canonical closure narrative including the
"Recommended fix (deferred to future )" paragraph that lived in
's now-stripped tier body). **NOT** derived from GLM.md (which
predates the root-cause finding); the fix scope was specified
verbatim there — ~1-3 lines in `spawn_ffmpeg_video_pipe` + 1 unit test.

**Concrete code-areas:**
- `zmbc-encoder/src/streaming.rs:760-783` (`spawn_ffmpeg_video_pipe`)
  — pass `-vsync 0` (ffmpeg < 5) or `-fps_mode passthrough` (ffmpeg ≥ 5)
  BEFORE `-i` on the rawvideo pipe so ffmpeg passes through each input's
  exact `nb_read_packets` decoded frames without any CFR duplication.
- `zmbc-encoder/src/streaming.rs:550` (input N drain site) — when input N
  drains (`frame_rx.recv()` returns `Err`), flush any trailing
  `gop_frames` as a sealed trailing GOP so input N+1's first frame is
  always a keyframe (currently a boundary GOP can carry deltas relative
  to input N's last frame, violating the "first frame of any GOP is a
  keyframe" invariant).

**Scope:** ~5-15 lines + 1 unit test asserting
`header.frame_count == sum(nb_read_packets)` for a 2-input
`bash scripts/zmbc-concat.sh --mode 1 --opus-bitrate 160` artifact.

**Cross-ref:** 's `[current]:` Recently Landed audit-trail entry
(the canonical root-cause investigation this fixes); 's
`[current]:` Recently Landed audit-trail entry (the verify-codec-aware
cherry-pick that unblocked "empty Opus at frame N" from being a
verifier-side false-FAIL on the post-fix artifact).

---

### `copy_motion_block` scratch-Vec elimination (GopStreamDecoder hot path)

**Status:** [ ] open — Priority: Low — pure in-repo efficiency win, no
external blockers. Lands cheapest after 's streaming-decoder
scaffolding has consolidated the call pattern (so per-decoder-instance
scratch buffers can be amortised across GOPs).

**Source-of-truth:** Forward-projected; `knowledge.md` §A-tier is the canonical agent-context mirror that named the four audit topics, recoverable verbatim text via `git show 5b294df:GLM.md`. See the `[current]: GLM-audit-promotion` entry below for the canonical narrative.

**Concrete code-areas:**
- `zmbc-core/src/decode.rs:892` (`pub fn copy_motion_block`) — currently
  allocates `src_block: Vec<u8> = vec![0u8; copy_bytes * bh_clipped];`
  (line 928) per-call inside the function body. The allocation is at
  most `copy_bytes × bh_clipped` bytes (peak ~1024 B for XRGB8888, but
  the function is looped over `frame_count / blocks_per_frame` per GOP).
- `zmbc-inspect/src/zmbv.rs:383` — parallel implementation for the legacy
  ZMBV codec in the inspect tool. The two copies should be unified via
  a `zmbc-core` re-export once the refactor lands.

**Scope:** ~15-30 lines (introduce a `copy_scratch: &mut [u8]` parameter,
OR switch to `Box<[u8]>` allocated once per `ZmbzDecoder`, OR
`SmallVec<[u8; 1024]>` allocated inline). The pre-allocated scratch
path is preferred because the per-call size varies with
non-block-aligned dimensions and a `SmallVec` keeps the fast path on
the stack.

**Test:** byte-equality parity against the current implementation using
existing `apply_delta` fixtures + `gop_stream_decoder_byte_parity_*`
matrix from (regression-fenced by the 6-fixture parity matrix).

**Cross-ref:** (`GopStreamDecoder` is the production call site
via `apply_delta` at `decode.rs:465`; already renamed the
post-hot path through this function).

---

### Decoder transient-allocation elimination (post-streaming path)

**Status:** [ ] open — Priority: Medium — pairs with 's per-call
peak accounting. Lowers steady-state RSS during long playback sessions
(the per-frame cost is small individually but compounds over thousands
of frames per second at 30+ FPS).

**Source-of-truth:** Forward-projected; `knowledge.md` §A-tier is the canonical agent-context mirror that named the four audit topics, recoverable verbatim text via `git show 5b294df:GLM.md`. See the `[current]: GLM-audit-promotion` entry below for the canonical narrative.

**Concrete code-area:**
- `zmbc-core/src/decode.rs::GopStreamDecoder::try_next` — replace per-frame
  `to_vec()` / `with_capacity()` with pre-allocated scratch buffers
  owned by the `GopStreamDecoder` instance, threaded through the call
  as mutable scratch parameters.
- `zmbc-core/src/decode.rs::raw_to_rgba` (line 1117) — when called
  from the streaming path, currently allocates a fresh `Vec<u8>` per
  call; should be amortised across the lifetime of `ZmbzDecoder`.

**Scope:** ~60-120 lines — high churn, low risk of correctness
regression (byte-equality parity + peak-RSS fence pin behaviour).

**Test:** existing `gop_stream_decoder_byte_parity_*` matrix (16
fixtures at last audit) plus a peak-RSS regression fence analogous to
`gop_stream_decoder_peak_per_format_is_documented` but
capturing **steady-state** RSS instead of per-call peak transient.
Per-frame savings: ~1-6 KiB across pixel formats (pal8 ~1 KiB,
XRGB8888 ~6 KiB); on a 30-minute playback at 60 FPS that's
~10-65 MiB total allocation pressure avoided.

**Cross-ref:** (peak-memory accounting), §6.31 (memory
estimation), (cheaper relative scope; can be done first).

---

### Server single-frame fetch Uint8Array reuse + memoisation

**Status:** [ ] open — Priority: Low — web-player hot-path nicety. Only
matters when `decode_frame` is invoked ≥30 calls/second from the JS
bridge. For a 30+ FPS web-player pipeline that's 30 fresh allocations
per second, ~1 MiB each at 512×512 RGBA = ~30 MiB/s of GC pressure
across an hour of playback.

**Source-of-truth:** Forward-projected; `knowledge.md` §A-tier is the canonical agent-context mirror that named the four audit topics, recoverable verbatim text via `git show 5b294df:GLM.md`. See the `[current]: GLM-audit-promotion` entry below for the canonical narrative.

**Concrete code-area:**
- `zmbc-server/src/decoder.rs:216` (`pub fn decode_frame(&mut self,
  target: u32) -> Result<Uint8Array, JsValue>`) — each invocation
  constructs a fresh `Uint8Array` on the JS heap wrapped via
  `Uint8Array::new_with_length()`. Memoisation can reuse the same
  array when `(target, gop_id, frame_in_gop)` are unchanged.
- Risk: staleness — if ZMBZ decoder state changes (e.g. GOP boundary
  crossed between identical `target` calls), the cache must
  invalidate. Memoisation key must include the GOP-level decoding
  position, not just `target`.

**Scope:** ~25-50 lines (introduce a `SingleFrameCache` keyed on
`(target, gop_id, frame_in_gop)`; invalidate on `decode_frame_block`
calls) + JS-side `Player` wrapper adjustment to consume the cache hit.
Pure server-side change with the cache behind an internal field; no
public API change.

**Test:** wasm-bindgen-test wrapper asserting two consecutive calls
with the same `(target, gop_id)` return Uint8Arrays with equal
`.buffer()` references (i.e. the JS underlying buffer is shared, not
re-allocated). Cross-check via `decode_frame_block` invalidation.

**Cross-ref:** (the streaming decoder plumbing whose output
`decode_frame` wraps); §6.33 (streaming decode audit, where the
`memory-budget-assert` feature flag would surface this kind of
regression). Lower-priority than / because the player-server
boundary is a less hot path than the player-internal one.

---

### `estimate_peak_memory` documentation gap + worked-example table

**Status:** [ ] open — Priority: Low — 100% documentation, no code
change. Can land as a docs-only PR any time without affecting tests.

**Source-of-truth:** Forward-projected; `knowledge.md` §A-tier is the canonical agent-context mirror that named the four audit topics, recoverable verbatim text via `git show 5b294df:GLM.md`. See the `[current]: GLM-audit-promotion` entry below for the canonical narrative.

**Concrete code-area:**
- `zmbc-encoder/src/estimate.rs:29` (`pub struct MemoryReport`) — 8
  fields (lines 36-78) with terse one-line doc comments per field; no
  worked example tying them to a realistic capture.
- `zmbc-encoder/src/estimate.rs:120` (`pub fn estimate_peak_memory(...)`
  ) — call signature lacks a "when to use this" header + worked example.
- `ARCHITECTURE.md` §4.1 and ROADMAP 's "peak-memory accounting"
  prose currently live in the wrong place (markdown docs, not rustdoc).

**Scope:** ~40-80 lines of rustdoc + 1 worked-example table (e.g.
"640×480 24-bit fixture @ 30-frame GOP yields peak = `frame_rgba +
cache_front + cache_back + audio_ring + decode_scratch` = X MiB, see
for the formula"). Pure documentation; can be a docs-only commit.

**Test:** `cargo doc --no-deps` should render the new rustdoc without
warnings (the existing `#[allow(clippy::doc_lazy_continuation)]` block
silences the style lint, so `cargo doc` is the only real validator here).

**Cross-ref:** (per-call peak formulation `(bppb + 4) / bppb`);
§6.31 (memory estimation closure); `ARCHITECTURE.md` §4.1 (the prose
the rustdoc should mirror).

--

### Integer-scale detector — opt-in `--force-integer-zoom` for local-content 640×400 → 320×200

**Status:** [ ] open — Priority: Low — pure in-repo code feature, zero
external blockers. Defensive: 640×400 IS itself a native DOS resolution
(`DOS_RES` entry in `detect_zoom`), so the post-cecea33 exact-match-first
ordering is correct by default. This entry adds an opt-in flag for
local-content workflows where the user knows that the 640×400 input is
actually a 2× capture of a 320×200 signal — wanting the encoder to
down-code rather than preserve native resolution.

**Source-of-truth:** Local-content workflow note (this ROADMAP entry
itself, 2026-07-20). NOT a GLM.md topic — does NOT use the
forward-projection caveat the -entries share (those are
GLM-audit-derived; this one is a user-facing local-content request).
References cecea33 (§6.18) which closed the analogous detector-zoom
regression test pin — that post-cecea33 default behaviour stays
unchanged, the new flag is strictly opt-in.

**Concrete code-areas:**
- `zmbc-encoder/src/main.rs::detect_zoom` (line 86) — accept a state
  or boolean flag argument that bypasses the exact-match loop, so
  `detect_zoom(640, 400, /*forced=*/true) == Some((320, 200))` while
  `detect_zoom(640, 400, /*forced=*/false) == None` (the existing
  post-cecea33 behaviour).
- `zmbc-encoder/src/cli.rs` — new `--force-integer-zoom` (wording
  subject to review; alternative candidates are `--force-zoom` /
  `--zoom-to-dos-base`) CLI flag in the `pack` /
  `run_encode_dispatch` clap parser; defaults to OFF.
- `zmbc-encoder/src/main.rs::run_encode_dispatch` — plumb the flag
  through to the `detect_zoom` call.
- `zmbc-encoder/src/streaming.rs:196` — the streaming call site
  benefits too: when the flag is set, `spawn_ffmpeg_video_pipe` adds
  `-vf scale=320:200:flags=neighbor` so the 1-pass ffmpeg path
  downcodes at capture time (matches the detect_zoom output).

**Scope:** ~30-50 lines (`cli.rs` flag + `detect_zoom` boolean arg +
plumb through `run_encode_dispatch` + `streaming.rs:196` +
1 ffmpeg-arg conditional + 2 new test cases).

**Test:** new cases in `zmbc-encoder/src/main.rs::detect_zoom_tests`:
- `detect_zoom_force_integer_zoom_640_400_returns_320_200` —
  with the flag on, `detect_zoom(640, 400, /*forced=*/true) ==
  Some((320, 200))`.
- `detect_zoom_force_integer_zoom_default_640_400_is_none` (or just
  reuse the existing `detect_zoom_640_400_is_native_not_2x_of_320_200`
  pinning the default branch).
Plus an e2e regression check gated by `ffmpeg_available()`: build a
synthetic 640×400 ffmpeg source and assert the encoded `.zmbc` header
dims are 320×200 with the flag set and stay at 640×400 with the flag
unset. The existing `xtal_004_long_fixture.mkv` regression at
`tests/e2e_lossless_round_trip.rs:235` is unaffected (it does not
pass the new flag).

**Cross-ref:** §6.18 (`detect_zoom` audit closure / commit `cecea33`
— the exact-match-first ordering that this entry deliberately
optionally bypasses); (also a related integer-zoom-adjacent fix
from the same audit tee).

--

### `ZmbcHeader::flags` — `FLAG_HAS_PER_GOP_VARIANTS` bit for fast-path variant detection

**Status:** [ ] open — Priority: Low — pure in-repo code feature, zero
external blockers. Decoders/inspectors currently walk each GOP block to
discover whether the file uses per-GOP variant resolutions/frame-rates/
audio; a single `HeaderFlags` bit exposes this in O(1) at header read
time so the decoder can hot-path its pre-allocation accordingly.
**Target bit: bit 2 (`0x04`)** — currently documented as intentionally
unallocated at `zmbc-core/src/header.rs:52-57`. Bits 3/4 are already
in use for §6.35 per-GOP framerate/audio gating; this entry introduces
a complementary meta-flag that signals "any per-GOP variant is
present" without needing to OR-check bits 3/4 + the always-on §6.34
per-GOP dims.

**Source-of-truth:** Local-content workflow note (this ROADMAP entry,
2026-07-20). NOT a GLM.md topic — does NOT use the -
forward-projection caveat. References §6.32 / §6.34 / §6.35 which
already implement the underlying per-GOP variant plumbing; this entry
adds the meta-flag so tooling can opt in/out without per-GOP parsing.

**Concrete code-areas:**
- `zmbc-core/src/header.rs:46-68` — define
  `pub const FLAG_HAS_PER_GOP_VARIANTS: u8 = 0x04;` in the same block
  as the existing `FLAG_FOOTER_INDEX_PRESENT` (0x01) /
  `FLAG_METADATA_PRESENT` (0x02) / `FLAG_PER_GOP_FRAMERATE` (0x08) /
  `FLAG_PER_GOP_AUDIO` (0x10). Update the bit-2 unallocated comment to
  note this is the new home.
- `zmbc-core/src/header.rs::HeaderFlags::has_per_gop_variants` — add a
  `pub fn has_per_gop_variants(&self) -> bool` helper. Implementation:
  return `true` if `FLAG_HAS_PER_GOP_VARIANTS` bit is set, OR if any
  of §6.35's per-GOP bits are set (OR `FLAG_PER_GOP_FRAMERATE` OR
  `FLAG_PER_GOP_AUDIO`). The OR-disjunction captures both
  §6.32/§6.35-driven variant files and any future explicit
  variant-encoding mode that opted into the new bit directly.
- `zmbc-core/src/lib.rs:45-46` — add `FLAG_HAS_PER_GOP_VARIANTS` to
  the existing `pub use header::{...}` re-export bundle.
- `zmbc-encoder/src/main.rs` (write path) — when `--multi-res` (or
  any future variant-encoding flow) writes the header, set the new
  bit. Easy to wire on top of the existing §6.32 plumbing.
- `zmbc-encoder/src/verify.rs` (read-time audit) — surface a hard-fail
  when per-GOP variants are observed without the header bit set
  (consistency check — the writer MUST advertise variant mode).

**Scope:** ~10-20 lines (`pub const FLAG_*` + re-export + `has_*`
helper + 1-2 set-calls in the encoder + 1 verify-check + 2-3 unit
tests). No breaking change for v1 readers that ignore the new bit.

**Test:** new unit tests in `zmbc-core::header::tests`:
- `flag_has_per_gop_variants_default_false` — fresh
  `HeaderFlags::default()` returns `false`.
- `flag_has_per_gop_variants_set_after_set` — round-trip
  `HeaderFlags::from_bits(FLAG_HAS_PER_GOP_VARIANTS)` →
  `has_per_gop_variants() == true`.
- `flag_has_per_gop_variants_or_with_per_gop_bits` — when
  `FLAG_PER_GOP_FRAMERATE` OR `FLAG_PER_GOP_AUDIO` is set,
  `has_per_gop_variants` returns `true` (OR-disjunction).
- E2e (gated by `ffmpeg_available()`): encode a 2-input concat via
  `--multi-res`, assert
  `header.flags & FLAG_HAS_PER_GOP_VARIANTS != 0`. Plus a negative case
  (single-input encode → flag NOT set).

**Cross-ref:** §6.32 (the `--multi-res` flag whose output triggers
this meta-flag); §6.34 (`gop_width`/`gop_height` unconditional — already
implies variants whenever header dims differ from any GOP's dims); §6.35
(bits 3/4 OR-checked by `has_per_gop_variants`); (also touches
`detect_zoom`-adjacent variant-resize logic in the encoder).

--

### Optional historical buffer/cache time-series overlay (YouTube "stats for nerds" style)

**Status:** [ ] open — Priority: Low — pure in-repo UI feature, zero
external blockers. The existing F1 debug dashboard
(`zmbc-player/src/ui.rs::render_debug`) shows the **current** state of
GOP cache, decoder scratch, and audio ring buffer; this entry adds an
**optional historical time-series overlay** inspired by YouTube's
right-click "Stats for nerds" panel — sparkline traces showing how
the buffers/caches have evolved over recent playback frames, so
interactive tuning (GOP keyframe interval, audio ring depth, decoder
prefetch sizing) becomes empirically observable in development
without leaving playback.

**Source-of-truth:** Local-content workflow note (this ROADMAP entry,
2026-07-20). NOT a GLM.md topic — does NOT use the -
forward-projection caveat. Extends the F1 dashboard surface landed
in the recent turn (commit landed on `main`); the optional overlay
sits ON TOP of the existing `GOP Cache (DOUBLE-BUFFER)` + `Decoder
Scratch` + `Audio Output` sections, not as a replacement.

**Concrete code-areas:**
- `zmbc-player/src/cache.rs::GopCache` — add a ring buffer
  (`VecDeque<BufferSnapshot>`) holding the last K snapshots (K=120 ≈
  4 seconds at 30 FPS). New accessor methods:
  `pub fn snapshot_history(&self) -> &VecDeque<BufferSnapshot>`
  returning the read-only view, `pub fn push_snapshot(&mut self, snap:
  BufferSnapshot)` to enqueue. Called from `poll_background_decode`
  after every GOP advance (~30×/sec).
- `zmbc-player/src/audio.rs::AudioEngine` — same pattern: a
  `VecDeque<AudioBufferSnapshot>` (last K samples: fill ratio,
  capacity, underrun delta). Push a snapshot at the same cadence as
  GOP cache (cheaper — audio is single-threaded).
- `zmbc-player/src/ui.rs::render_stats_for_nerds` (new fn) — opens an
  optional `egui::Window` anchored bottom-right (mirroring the OSD's
  top-right anchor). Three sparklines via `egui::Painter` primitives:
  GOP cache hit rate (%), audio buffer fill (%), decoder scratch size
  (KiB). Each sparkline ~80×24 px.
- `zmbc-player/src/app.rs::PlayerApp` — new `pub(crate) field
  show_stats_for_nerds: bool` (default `false`); hotkey `Ctrl+D` /
  `Cmd+D` toggles while the F1 dashboard is open. Default OFF
  preserves the existing F1 toggle as the primary debug surface.
- `zmbc-player/src/audio.rs::AudioEngine` — push an
  `AudioBufferSnapshot` per `buffer_fill()` call (already there; just
  one extra Vec push).

**Scope:** ~80-120 lines (ring buffer structs ~30 LOC + egui
sparkline overlay ~40 LOC + hotkey wiring ~10 LOC + push-site plumbing
in `poll_background_decode` + audio push site ~10 LOC + 4 small unit
tests for ring-buffer overflow + reset semantics). Per-frame snapshot
overhead ~200 B (small structs); ring buffer bounded at ~24 KiB total
(120 snapshots × ~200 B).

**Test:** new unit tests in `zmbc_player::tests`:
- `cache_ring_buffer_records_last_K_snapshots` — push K+1 snapshots,
  oldest evicted; `snapshot_history().len() == K`.
- `cache_ring_buffer_publishes_monotonic_timestamps` — K pushes,
  all timestamps strictly increasing.
- `cache_ring_buffer_clear_resets_history` — `GopCache::invalidate()`
  clears `snapshot_history` alongside `front`/`back`/`prefetch_handle`.
- `stats_for_nerds_overlay_does_not_panic_with_empty_history` — empty
  ring buffer, render loop draws zero-length sparklines and `0`
  values, no NaN / divide-by-zero.

**Cross-ref:** the F1 dashboard work (current `render_debug` at
`zmbc-player/src/ui.rs`) — the optional overlay EXTENDS rather than
replaces those sections; (transient allocs — the snapshot ring
buffer is itself a transient alloc, contained by K-bounded design);
(the `estimate_peak_memory` doc-gap should note the new
overlay's per-frame snapshot overhead for completeness).

---

### Multi-resolution per-GOP playback in web players (Decoder.decodeFrameAt contract)

**Status:** [ ] open — Priority: High — web-player correctness defect.
The regression test `Decoder multi-resolution playback (
regression)` in `zmbc-web-player-simple/src/decoder.test.ts`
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
`zmbc-web-player-simple/src/decoder.test.ts::Decoder.decodeFrameAt`,
asserting per-GOP `width × height` for input-A (32×32) GOP 1 and
input-B (16×16) GOP 2.

**(c) Leaky abstraction in the existing API.** Today's
`decodeFrame(index)` returns `Uint8Array` only — the dims are an
implicit invariant of the FILE (header) rather than the FRAME (its
actual GOP). The caller has to know the header to interpret the
buffer, defeating the purpose of per-GOP dims being a property of
the GOP block. The new `decodeFrameAt` makes the dims explicit per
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
- `zmbc-server/src/decoder.rs` — add `last_gop_width: u16` /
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
- `zmbc-web-player-simple/src/player.ts:496` — switch `showFrame`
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
- `zmbc-web-player-simple/tests/fixtures/multi_res_2gops.zmbc`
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
  `zmbc-web-player-simple/`.
- `pnpm build` clean on `zmbc-web-player-simple/`.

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
`zmbc-server`, plus conformance / pal8 round-trip tests) was flagged as too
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
(`zmbc-web-player-simple/` → Cloudflare Pages) is gated on accounts.

Cross-references: (giscus is client-side and works with any static
host; no additional infra needed beyond what §B.2 already provides);
ARCHITECTURE.md §8.6 for the original architectural context.

### §B.3 In-browser wasm encoder website

**Status:** [~] blocked on ffmpeg-in-wasm — neither the project's
encoder nor any public `ffmpeg.wasm` fork can ingest the legacy DOSBox
`zmbv` codec in `wasm32-unknown-unknown` today.

Today the encoder (`zmbc-encoder/src/streaming.rs`,
`run_encode_from_video`) shells out to a host-installed `ffmpeg` binary
for the `libavcodec` `zmbv` codec. Without an in-process
ffmpeg-with-`zmbv`, a wasm-browser encoder cannot be more than a UI
shell wrapping a service-side ffmpeg worker — which we already have via
the CLI (`scripts/zmbc-encode.sh pack`), so the incremental value is
small.

**Two paths to unblock:**

1. **A wasm build of ffmpeg with `zmbv` compiled in** — no existing
   fork ships the legacy `zmbv` codec; they target modern VVC/AV1/Opus.
   The `libavcodec` `zmbv` encoder depends on the decoder's state
   vector (stateful LZ77 + zlib, shared with the decoder). Not on a
   near-term horizon.
2. **A Rust-native re-implementation of `libavcodec/zmbv.c`** — the
   codec is intra-only with a small state vector. Tractable in
   principle. Note that `zmbc-core`'s existing encoder implements a
   different model (`encode_gop_atomic_video` + byte-equality
   `INNER_FLAG_SKIP_FRAME` model from §6.15) versus libavcodec's
   byte-divergent RLE-encoded opaque-bytes opcode stream.
   Byte-incompatible wire formats.

Until unblocked, `zmbc-web-player/` and `zmbc-web-player-simple/`
remain decoder-only — users supply already-packed `.zmbc` files (or
fetch them from R2 once §B.2 ships).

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
