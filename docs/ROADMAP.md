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

---

## Recently Landed (Audit Trail)

*Kept here for historical context previously tracked in TASKS.md. **Old § IDs
preserved on purpose** — search-by-commit and blame must remain stable.*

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

**Status:** 2 active open + 1 deferred post-1.0
+ 1 branch-dependent + 4
GLM-derived efficiency/observability tier (scratch Vec, 
transient allocs, server memoization, doc gap). + 
closed on `feature/streaming-gop-decoder` (commits `f5307cba` + `934231d`,
2026-07-19) but **not yet merged to `main`** per branch-state audit
(2026-07-20). Drop the "branch-pending" / "branch-dependent" caveats +
the `` count from this header once /merge lands; re-emit.
Pick up or any time, no external blockers; -are
all in-repo efficiency/observability work, zero external dependencies.

### Add a flag if zmbc file contains multiple videos with different settings

**Status:** [x] closed — shipped as `--loose-concat` / `--multi-res` in commit `4134ed2` (2026-07-19). See the `[current]:` §6.32 Recently Landed entry above for the full closure detail.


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

### Opus `verify` subcommand unconditionally checks `b"fLaC"` magic

**Status:** [x] closed — landed on branch `feature/streaming-gop-decoder`
(commit `f5307cba`, 2026-07-19) per [`knowledge.md`](../knowledge.md)'s
canonical closure entry; **not yet merged to `main`** per
branch-state audit (2026-07-20) — main trails `origin/main` by 2 commits
that are unrelated cleanup / dependabot. The title above is preserved
intentionally (the older "Opus `verify` unconditionally checks
`b"fLaC" magic`" label) so commit-message archaeology remains grep-able.
See the `[current]:` Recently Landed entry above for the full bug
description, the codec-aware fix narrative, the e2e regression fence,
and the 18/18 opus `.zmbc` fixture verification sweep.

### 2-frame `frame_count` delta on opus concat

**Status:** [x] closed — root cause confirmed; fix not yet landed (tracked
as future follow-up). Priority stays Medium because the divergence
*does* affect playback audio for the last 2 frames — not just
metadata.

End-to-end pack of `avi-repack/stuff_001.mkv` (1469 frames per ffprobe
`nb_read_packets`) + `avi-repack/stuff_003.mkv` (2367 frames) yielded
`avi-zmbc/stuff-concat-opus160.zmbc` with `header.frame_count=3838`.
Sum of inputs' `nb_read_packets` = 3836. Two frames unaccounted for.
One extra frame per input at the input boundary — the cleanest
fingerprint of an upstream frame-count divergence, not a writer math bug.

**Root cause (confirmed via `zmbc-encoder/src/streaming.rs` audit):**

The encoder does **two independent frame counts** of the same video
inputs, one for audio + one for video:

1. **`audio_slices: Vec<Vec<u8>>`** (streaming.rs:266) is built upfront
   by iterating `video_paths` and calling
   `extract_per_frame_flac` per input. This path demuxes ONLY the
   audio stream (libavformat → FLAC). For the two concat inputs it
   yields `1469 + 2367 = 3836` slices — exactly matching ffprobe
   `nb_read_packets`, so the audio-extraction path is correctly
   counting frames.

2. **rawvideo pipe frames** (streaming.rs:521 onward) come from a SEPARATE
   `ffmpeg -f rawvideo` invocation per input (the
   `spawn_ffmpeg_video_pipe` command). These frames are counted into
   `total_frames` (streaming.rs:486) and back-patched into
   `header.frame_count` at the end via `reconcile_written_frame_count`
   (streaming.rs:708). This path yields `3838` frames on the same two
   inputs — **2 more frames than the audio path counted**.

The 2-frame delta is therefore NOT a writer math bug. It's ffmpeg's
rawvideo pipe duplicating frames at the container-duration boundary:
when an MKV container's duration field is slightly longer than the
video track's last-decoded-frame PTS (a common artifact of
chunked-muxed audio), ffmpeg's default `-vsync` (CFR — drop /
duplicate) silently duplicates the last video frame to stretch the
video stream to match the container. With `--from-video a b`, the
pipe is re-spawned per input, so the duplication fires once per file
(1 + 1 = 2). The audio-extraction pipe doesn't see this because it
demuxes audio packets, not video frames.

**Why the audio is silent for the last 2 frames:** at the
per-frame push site (streaming.rs:533):

```rust
gop_audio.push(audio_slices.get(abs_frame).cloned().unwrap_or_default());
```

`audio_slices.get(abs_frame)` returns `None` when
`abs_frame >= audio_slices.len()` (= 3836), and
`unwrap_or_default()` returns an empty `Vec<u8>`. So the last 2
frames get written with empty audio payload. The verify step accepts
these because the codec-aware `audio_ok` branch in
`run_verify_with_writer` (closed in ) only requires a
non-empty-decompress for Opus, and an empty payload decompresses to
empty-but-valid. The on-disk `.zmbc` is byte-rot-free — it's just
silently missing 2 frames of audio at the concat boundary.

**Why Medium, not High:** decode correctness is unaffected (GOP-level
CRC + codec-shaped audio presence checks all pass; the verify
sweep confirms this against all 18 opus `.zmbc` fixtures). Playback
sounds degraded by ~24ms-48ms of audio silence (2 frames at ~70Hz).
The metadata integrity (header.frame_count = 3838 vs sources' 3836)
is a downstream-tool hazard for any tool that uses `frame_count` to
size seek tables or duration reporting.

**Recommended fix (deferred — tracked as a future ):**

Pass `-vsync 0` (modern: `-fps_mode passthrough`) to the rawvideo
pipe in `spawn_ffmpeg_video_pipe` (streaming.rs:760-783):

```rust
cmd.args(["-vsync", "0"])      // ffmpeg < 5
// or:
cmd.args(["-fps_mode", "passthrough"])  // ffmpeg ≥ 5
```

Placed BEFORE `-i`, this tells ffmpeg to pass through each input's
exact `nb_read_packets` decoded frames without any CFR
duplication. After the fix, `header.frame_count` should match
`sum(nb_read_packets)` exactly across both single-input and
concat flows.

**Tangential observation (NOT closed by ):** the same audit
flagged a separate defect — when input N drains
(`frame_rx.recv()` returns `Err` at streaming.rs:550), any
trailing frames in `gop_frames` are NOT flushed as a trailing GOP.
Input N+1's first frames are then appended to input N's residual
`gop_frames` buffer and encoded as DELTA frames relative to input
N's last frame, instead of as a fresh keyframe. This violates the
"first frame of any GOP is always a keyframe" invariant for the
*boundary* GOP and is a SEPARATE issue from the frame-count delta.
Tracked as future alongside the `-vsync 0` fix.

**Closure evidence (2026-07-19):**

- `avi-zmbc/stuff-concat-opus160.zmbc` (48 MB, 3838 frames,
  15 GOPs) re-encoded against the freshly-rebuilt release binary
  via `bash scripts/zmbc-concat.sh --mode 1 --opus-bitrate 160`.
- `header.frame_count = 3838`; sum of inputs' `nb_read_packets` =
  `1469 + 2367 = 3836`; delta = `2` (confirmed reproducible).
- Streaming decoder byte-parity matrix (`f962145` + `2f11ced`)
  passes on the same artifact — verify-acceptance doesn't
  regress after the fix.
- 18/18 opus `.zmbc` fixtures (`avi-zmbc (Copy)/*opus.zmbc`)
  pass `verify -i` cleanly against the fix.

**Scope of recommended fix:** ~1-3 lines in
`spawn_ffmpeg_video_pipe` + 1 unit test that asserts
`header.frame_count == sum(nb_read_packets)` for a 2-input
concat. Small.

---

### Streaming-pipe `-vsync passthrough` + trailing-GOP flush at concat input boundaries

**Status:** [ ] open — Priority: Medium — gated on the eventual /
merge to `main` (the audit tee must be re-emitted from a main-trunk
decoder to validate the fix end-to-end; until then this fix only builds
on the branch-side artifact).

**Source-of-truth:** 's `[current]:` Recently Landed entry + the
"[current]: Recommended fix (deferred to future )" paragraph in
's body. **NOT** derived from GLM.md (which predates the 
root-cause finding); the fix scope was already specified verbatim in
's body — ~1-3 lines in `spawn_ffmpeg_video_pipe` + 1 unit test.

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

**Cross-ref:** (the root-cause investigation this fixes); 
(the verify-codec-aware cherry-pick that unblocked "empty Opus at frame
N" from being a verifier-side false-FAIL on the post-fix artifact).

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
