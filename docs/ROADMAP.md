# Roadmap — zmbv.tv

This is the single authoritative file for the project's forward-looking
work, reorganised by **priority** (impact × dependency). The single source
of truth for both open items and the historical audit trail (the
`## Recently Landed` section below).

**Priority tiers** (top = blocks everything below):

0. **CRITICAL** — Blocks other work or makes a feature unusable.
1. **High** — Correctness/seekability bug; affects real captures.
2. **Medium** — Spec/doc consistency; conformance; quality-of-life.
3. **Test gaps** — Code-review findings not yet exercised.
4. **Blocked on hardware** — needs physical playback + fixtures.
5. **Blocked on accounts** — needs Cloudflare / domain / R2 setup.
6. **Nice-to-have** — Ungated background work.

**Status legend**
`[ ]` open &nbsp;·&nbsp; `[~]` open but blocked (external)

*§ IDs are stable across cleanup cycles; numeric gaps reflect completed work — see
[`Recently Landed`](#recently-landed-audit-trail). New contributors: do not renumber.*

---

## Recently Landed (Audit Trail)

*Kept here for historical context previously tracked in TASKS.md.*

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
- `[current]:` **§6.36 QOI experiment removed (2026-07-17):** Marked `[x] moot`
  per owner direction — QOI is a bad fit; the existing ZMBZ codec with
  zlib/Zstd backing is the right architecture for this project's capture content.
- `[current]:` **docs/DEPS.md created (2026-07-17):** Comprehensive external
  dependency reference covering all 18 Rust runtime deps, 6 dev/build deps,
  ffmpeg/ffprobe runtime requirement, NPM deps, platform-specific Linux
  packages, CI-only tools, and feature flags.
- `[current]:` **§6.21 CONTRIBUTING.md + CODE_OF_CONDUCT.md reviewed and gaps filled (2026-07-17):**
  Both files already existed; CONTRIBUTING.md was missing 5 items from the
  ROADMAP checklist — added WASM decoder build, prek pre-commit hooks, PR
  workflow, § ID convention, and doc links. CODE_OF_CONDUCT.md already
  adopted Contributor Covenant v2.1 correctly.
- `[current]:` **§6.22 CHANGELOG.md + VERSIONING.md confirmed done (2026-07-17):**
  Both files already existed. CHANGELOG.md provides a chronological log;
  VERSIONING.md defines SemVer 2.0, crate vs. wire-format versioning,
  workspace lockstep, pre-1.0 milestones, and release process.

- `7e7a41a`: **Historic-comment cleanup:** Removed historic ticket breadcrumbs from doc-comments + prose across 30 files, replaced `pre-O.9b` → `legacy per-frame` naming, and silenced `clippy::doc_lazy_continuation` crate-wide.
- `a321b94` / `5a77b1c`: **Docs & Workspace consolidation:** Dropped deprecated `web/` shell, consolidated the pipeline, deleted `TASKS.md` (making `ROADMAP.md` the sole tracker), and introduced `knowledge.md` for agent contexts.
- **T.8 / T.7:** Added dedicated Display Aspect Ratio (PAR 4:3) byte in the container header and auto-rescale logic for zoomed DOS captures.
- **O.9b:** **GOP-block consolidation:** Wire format collapsed to one `GopBlock` per GOP; audio consolidated into one continuous FLAC stream per GOP. Reader migrated to `read_container_block` dispatch.
- **[current]:** **Default GOP size changed to 256 frames:** Previously the default keyframe interval was `round(10 × fps)` (~600 at 60 fps, ~500 at 50 fps). Now a fixed 256 frames regardless of framerate. Users can still override via `--keyframe-interval N`.
- `[current]`: **zlib_level plumbing + dead-encoder fix + batch-script parallelism + --kf50 GOP variants + Opus audio:**
  - Plumbed `--zlib-level` CLI flag through `run_encode_dispatch` to all three encode paths (streaming, flat mode 0, flat mode 1) — was previously hardcoded to `0` (ignored).
  - Fixed dead encoder in `encode_one_gop`: a shadowed first `ZmbzEncoder` (with `set_zlib_level`) was immediately overwritten by a second encoder (without it); now a single encoder with both `set_zstd_level` + `set_zlib_level`.
  - Added `enc.set_zlib_level(w_zlib)` to `write_zmbc_reencode` worker threads — previously only `set_zstd_level` was called.
  - Fixed `max_jobs=1` → `$(nproc)` in `scripts/zmbc-encode.sh` — 4 jobs (2 inputs × 2 modes) were serialized to 8 min wall-clock; now run in parallel.
  - Added `--kf50` opt-in flag for 50-frame GOP variants (`stem-m0-kf50.zmbc` / `stem-m1-kf50.zmbc`), with `kfi_override` arg on `encode_job` for per-job keyframe interval override.
  - Added `--opus` / `--opus-bitrate` / `--audio-codec` flags for Opus audio encoding (WAV intermediate → ffmpeg libopus @ configurable bitrate).
  - Added `--zstd-level` / `--zlib-level` flags to `scripts/zmbc-encode.sh` (pass-through to the encoder binary).
  - Added `GopStat::audio_compressed_bytes` field for per-GOP audio size in reports.
  - Fixed `info_row` stem parsing regex to handle `-m0-kf50` and `-m1-opus` naming patterns.
  - Fixed 2 pre-existing clippy warnings (`too_many_arguments` on `splice_gop_atomic_audio`, `saturating_sub` in report.rs).

- `[current]:` **Batch verify + e2e verify-all test:** Added `scripts/zmbc-encode.sh verify` with `--dir` flag, default `avi-zmbc/` scan, and aggregated summary. Created `e2e_verify_all_fixtures.rs` (`#[ignore]`-gated) — runs `verify` on every `.zmbc` in `avi-zmbc/` and panics if any fails. Removed `scratch_pal8/` (development detritus with corrupt headers from a pal8 encoder bug).
- `aeed460`: **§6.0 large-fixture pre-push guard:** Added `scripts/large-fixture-guard.sh` (50 MiB hard threshold via `git cat-file -e + cat-file -s`, scoped to `origin/main` with `--diff-filter=d`) + `zmbc-encoder/tests/large_fixture_guard.rs` (6-case integration suite covering pure-deletion, oversize-add, rename, exactly-at-threshold, one-byte-over-threshold, and empty-diff). Wired into `.pre-commit-config.yaml` as a `pre-push` hook.
- `4aa3f80`: **§6.0 large-fixture guard test-suite expansion:** Renamed and split the deletion test for test-name honesty + added 3 edge-case tests (`rename_of_oversize_file_is_rejected`, `exactly_at_threshold_passes`, `one_byte_over_threshold_rejected`) + fixed a regression where `empty_diff_passes_cleanly` had lost its `#[test]` attribute (latent dead code).
- `4af90c9`: **§3.3 audio PCM bit-exact-per-frame verification:** Extended `e2e_lossless_round_trip.rs` so the audio PCM comparator now extracts source PCM at the source's native bit depth (s16le/s24le/s32le via ffmpeg `pcm_s{depth}le`), decode-side claxon `i32` samples are serialised at the matching depth, and the per-frame byte slice is computed via `cumulative_samples(n+1) - cumulative_samples(n)` lockstep. Closes §3.3's audio row.
- `a1e4839`: **§3.3 RGB888 24-bit codec coverage:** Added a `bgr24_testsrc_long_fixture.mkv` FixtureSpec row (`pix_fmt: "bgr24"`, `PixelFormat::Rgb888`, modes 0/1) to `e2e_lossless_round_trip.rs` + a `rgba_to_bgr24` inverse-map helper (byte-symmetric with `planarize_pixels` / `deplanarize_pixels`) + made `inverse_map_rgba` exhaustive over the closed `PixelFormat` enum. `scripts/zmbv-gen-fixtures.sh` gained a `pix_fmt == "bgr24"` branch (rawvideo in matroska with `-allow_raw_vfw 1`, 0.6 s duration to stay under the §6.0 50 MiB pre-push guard; the libavcodec zmbv encoder only supports 8/15/16/32 bpp and silently pads 24-bit to 32-bit). The test's `clip_first_n_frames` also gained `-allow_raw_vfw 1` so the rawvideo-in-mkv stream-copy of the fixture into the test's intermediate `clipped_…mkv` succeeds. Closes §3.3's RGB888 row.
- `[current]`: **§3.3 per-pixel VFR coverage + xtal_004 fixture-extend (closes §3.3):** Added 3 new `E2E_FIXTURES` rows (`pal8_vfr_testsrc` / `rgb555_vfr_testsrc` / `rgb888_vfr_testsrc` at 5012/100 fps) plus an `xtal_004_long_fixture.mkv` row (XRGB8888 / bgr0). `scripts/zmbv-gen-fixtures.sh` gained a 6th `mode_flag` field on `CUSTOM_SOURCES` (`""` = standard 60+60 s zmbv pass-through, `"short"` = 0.6 s flat ~30-frame SHORT-mode for per-pixel VFR fixtures) with a `generate_short_vfr_fixture` branch pattern that routes bgr24 → `rawvideo + -allow_raw_vfw 1` and pal8 / rgb555le → intra-only zmbv SHORT; the script also auto-extends xtal_004 in-place via `tpad=stop_mode=clone:stop_duration=0.1` re-encode whenever the fixture has fewer than 30 frames (zmbv is intra-only so cloned tail frames are valid I-frames). Doc-matrix table in `e2e_lossless_round_trip.rs` updated so the prose strictly matches the literal `E2E_FIXTURES` rows (the prior `EU 17369/249, 23549/336` aspirational mentions are removed); ROADMAP §3.3 status moved from `[ ] partial` → `[x] done`.
- `[current]`: **Audit 2026-07-14 (volume pass 2) — closes §4.2, §6.12, §6.14; §6.13 deferred:** §4.2 was originally grouped under "hardware-blocked" pre-§3.3 — lifted to `[x] done` (software-verified via the existing `e2e_lossless_round_trip.rs` byte-for-byte fixture-matrix — 13 scenarios across 5 pixel formats, 2 modes, K=1 + K=600, per-frame audio PCM lockstep). §6.12 doc-drift fixed: `AudioEngine` ring-buffer cap noted as `~10 s` in the struct and `buffer_cap` field doc-comments (matches `buffer_cap = final_rate × channels × 10` from `init_audio_output`, bumped in `4319a66`). §6.14 landed end-to-end: `Ctrl+↑/↓` (±10%, auto-enables audio) wired through a new `PlayerApp::adjust_volume(delta)` helper; OSD `audio=` line now reads `audio={codec} vol={NN}% {suffix} {sample_rate}Hz` with `(M)` / `(zero)` / empty suffix; audio toolbar button promoted to a 3-state icon (🔇 muted / 🔈 on-but-silent in dim grey / 🔊 normal) via `egui::RichText` color, replacing the prior binary mute-only state. §6.13 reviewed and explicitly deferred (211 `eprintln!` sites × 5 crates — scope-of-migration decision deferred until the player gains a proper release workflow).

---

- `d930d37` / `f7d2532`: **§6.18 detect_zoom audit closure:** The `detect_zoom(width, height)` helper in `zmbc-encoder/src/main.rs` was previously rescaling 640×400 → 320×200 because it matched (640, 400) as a 2× zoom of (320, 200) before checking that (640, 400) is itself a native DOS resolution — silently corrupting the XRGB8888 (xtal_004) e2e fixture on every frame. The fix landed in `cecea33`; the audit gap is now closed by a dedicated `#[cfg(test)] mod detect_zoom_tests` block with 7 named cases (5 audit-spec + 2 added for the (320, 240) / (360, 240) DOS_RES gaps), each pinning the exact-match-first ordering so the regression can't return. ROADMAP §6.18 status flipped `[ ] open` → `[x] closed` with a one-line footnote citing `d930d37` so future greps for the older "§6.16 detect_zoom" label land there; the bullet renumbering landed in `1afe8fd` (encode-report V2 + wasm-encoder additions inserted above it). The `docs:` commit was force-amended through `f1e06ae` → `d5f6543` → `4ad5390` — prek `check-doc-drift` ✓ on every amend.

- `[current]:` **§6.35 Optimisation V1 (`SETTINGS_INHERIT_PREV` carry-forward) — removed entirely (2026-07-16):**
  User-directed removal of the `SETTINGS_INHERIT_PREV` carry-forward
  optimisation from `docs/ROADMAP.md` §6.35. Rationale: reader-side
  carry-forward forces tracking `last_resolved_per_gop` across prior
  GOPs, requiring a linear walk GOP 0 → i before any S_I_P-emitting
  GOP can be decoded — which breaks random-access seek. Bit-flag
  rejected wholesale: no flag on the GOP lead-in flags byte, no
  encoder mode that emits S_I_P, no reader carry-forward state. The
  32-byte GOP lead-in keeps `gop_width(2) + gop_height(2) +
  gop_par(1)` inline always. Bit 1 (`0x02`) of the GOP lead-in flags
  byte remains FREE. No code change today (the prior draft
  reader-side implementation had already been reverted to HEAD in
  the previous audit pass).
- `[current]:` **§6.11 web-player dedup landed:** Extracted `AudioPlayer` class → zmbc-web-player-shared/src/audio.ts, `escapeHtml` → zmbc-web-player-shared/src/dom.ts, `gopAudioOffset` (free function taking explicit `HeaderInfo`) → zmbc-web-player-shared/src/audio-sync.ts. Updated shared `package.json` exports map. Dropped inline copies from zmbc-web-player-simple/src/player.ts, zmbc-web-player/src/watch.ts, and zmbc-web-player/src/browse.ts. Confirmed renderer.ts / shaders.ts / decoder.ts were already the single source of truth (no action needed on those). Post-dedup, every previously-duplicated symbol lives in exactly one location. tsc --noEmit clean across all three packages; vitest passes (zmbc-web-player-simple's decoder.test.ts).
- `[current]:` **Format audit — header reorder (2026-07-16, `563ef95` / `4eace21`):**
  Moved `AudioBitsPerSample` from `0x1F` to `0x0E` (right after `AudioChannels`),
  grouping all four audio fields contiguously at `0x0C`–`0x0F`. `AudioSampleRate`
  shifted to `0x0F`, framerate fields to `0x13`/`0x17`, `FrameCount` to `0x1B`,
  `Flags` to `0x1F`. `DisplayAspectRatio` and `MetadataSize` unchanged at
  `0x20`/`0x21`; header still 40 bytes. Hardcoded offsets updated in
  `footer_tracker.rs` (`0x1A`→`0x1B`, `0x1E`→`0x1F`), `streaming.rs`,
  `zmbc-server/src/lib.rs`. Stale "27-byte"/"29-byte" lead-in comments corrected
  to "32-byte" across `footer.rs`, `reader.rs`, `seekable.rs`, `frame.rs`.
  `FORMAT.md` Mermaid diagram + field table updated; reserved bytes corrected
  7→3. Conformance vectors regenerated. 24 test suites pass, clippy clean.

## 3. Test gaps — Code-review findings not yet exercised

## 4. Blocked on hardware — Validation (Phase 1.5)


### 4.1 Zero screen tearing, no interleaving artifacts, no timing drift over 5+ minute playback

**Status:** [~] blocked on physical playback hardware + reference
captures on local disk. R.1, R.8 (lockstep audio math via
`cumulative_samples()`), and R.9 are resolved — re-encode pipeline +
clock math + audio fix remain installed. Only this human-eye +
capture-card visual check remains outstanding.

---

## 5. Blocked on accounts — Cloudflare deployment (Phase 3.3)

**Status:** [~] blocked on Cloudflare accounts + domain + R2 bucket

### 5.1 Configure Cloudflare Pages for static site hosting
### 5.2 Set up Cloudflare R2 bucket for `.zmbc` assets
### 5.3 Wire range-request support (CORS, `Range` headers) on R2
### 5.4 Deploy and validate end-to-end — load `.zmbc` from R2 → Wasm decode → WebGL render

The web-player pipeline is shipped but the live deployment
(`zmbc-web-player-simple/` → Cloudflare Pages) is gated on accounts.
Cross-referenced in [`ARCHITECTURE.md` §8.6](../ARCHITECTURE.md#86-cloudflare-deployment-phase-33).

---

## 6. Nice-to-have

**Status:** [ ] open
Gated on no external resources; pick up as time permits.


### 6.13 Structured logging

**Status:** [ ] open — Priority: Low — reviewed in audit 2026-07-14,
explicitly deferred per user direction. The migration scope (211
`eprintln!` sites across `zmbc-player`, `zmbc-encoder`,
`zmbc-encoder/tests`, `zmbc-core/tests`, `zmbc-inspect`,
`zmbc-server`, plus conformance / pal8 round-trip tests) was
flagged as too wide for the current release; the call remains in the
ROADMAP until the player gains a proper release workflow.

The project uses raw `eprintln!` for all diagnostics.  This is fine
for a CLI tool but makes it hard to filter by severity or redirect
to a file.  When this lands, add a lightweight logging facade
(`log` + `env_logger` or `tracing`).

### 6.17 In-browser wasm encoder website

**Status:** [ ] open — Priority: Low — explicitly deferred per user
direction in 2026-07 audit. **Blocked on ffmpeg-in-wasm** — neither
the project's encoder nor any public `ffmpeg.wasm` fork can ingest the
legacy DOSBox `zmbv` codec in `wasm32-unknown-unknown` today.

Today the encoder (`zmbc-encoder/src/streaming.rs`,
`run_encode_from_video`) shells out to a host-installed `ffmpeg`
binary for the `libavcodec` `zmbv` codec. Without an in-process
ffmpeg-with-`zmbv`, a wasm-browser encoder cannot be more than a
UI shell wrapping a service-side ffmpeg worker — which we already
have via the CLI (`scripts/zmbc-encode.sh pack`), so the incremental
value is small.

**Two paths to unblock:**

1. **A wasm build of ffmpeg with `zmbv` compiled in** — no existing
   fork (`ffmpeg.wasm`, `@ffmpeg/ffmpeg`) ships the legacy `zmbv`
   codec; they target the modern VVC/AV1/Opus surface. The
   `libavcodec` `zmbv` encoder depends on its decoder's state vector
   (stateful LZ77 + zlib, shared with the decoder), so the wasm
   build would need both. Not on a near-term horizon.
2. **A Rust-native re-implementation of `libavcodec/zmbv.c`** — the
   codec is intra-only with a small state vector (~100 bytes for a
   320×200 frame), so it is in principle tractable. `zmbc-core`'s
   `encode_gop_atomic_video` + `ZmbzEncoder` already implement the
   same adaptive LZ77 + block-grid layout that libavcodec emits
   (and are byte-divergent from it, which is documented in
   `zmbc-encoder/src/ffmpeg.rs`); what is MISSING from the
   Rust path is the per-frame opaque-bytes opcode stream that
   libavcodec emits (RLE-encoded block deltas vs. our flat
   byte-equality + INNER_FLAG_SKIP_FRAME §6.15 model — these
   are *not* byte-compatible wire formats). A standalone-Rust
   path would unlock the website without ffmpeg, but is also
   not prioritised.

While this entry stays open, `zmbc-web-player/` and
`zmbc-web-player-simple/` remain decoder-only — users supply
already-packed `.zmbc` files (or fetch them from R2 once §5
ships). The deploy surface (§5 — Cloudflare Pages) is the same
regardless.

**Scope when this eventually un-deferrs:**
- **UI** — file-picker for the source video, progress bar,
  download-deliverable for the resulting `.zmbc` (modelled on
  `zmbc-web-player/`'s existing manifest-driven browse grid).
- **wasm binary** — re-target `zmbc-encoder` for
  `wasm32-unknown-unknown`. Currently host-only:
  `zmbc-encoder/Cargo.toml` lacks the `wasm` feature gating
  and `src/ffmpeg.rs` shells out to a host `ffmpeg` process.
- **Audio path** — per-GOP FLAC byte stream is already
  wasm-portable (`flac = "1.x"` is `wasm-bindgen`-compatible;
  see `zmbc-core`'s existing `wasm` feature gate on `zstd` for
  the same pattern).
- **Container layout** — output `.zmbc` is byte-identical to
  CLI's output, so existing decoder + player paths work
  unchanged for browser-encoded files.

**Cross-references:** §5 (Cloudflare deploy surfaces in
parallel) · §6.9 (`zmbc-web-player` scaffold — decoder-only
companion to this entry) · §6.15 (the
`INNER_FLAG_SKIP_FRAME` bit, which the Rust-native re-encoder
candidate could emit natively; irrelevant if the entry stays on
the ffmpeg-shellout path) · `zmbc-encoder/src/ffmpeg.rs`
(documented byte-level divergence between the Rust encoder and
libavcodec/zmbv.c).

### 6.19 Desktop player: preserve minimal `.zmbc`-only player, build ffmpeg-backed general player

**Status:** [ ] open — Priority: Medium

**Two-phase plan:**

1. **Rename current `zmbc-player/` → `zmbc-player-minimal/`** — the
existing egui/eframe desktop player that only decodes `.zmbc` files via
the Rust-native codec (`zmbc-core`). This serves as a reference
implementation and a minimal testbed for the `.zmbc` format. Its
dependency surface is small: `eframe`/`egui` for UI, `cpal` for audio
output, `claxon` for FLAC decoding, and `zmbc-core` for container
parsing. The workspace `Cargo.toml` and CI scripts need updating to
reflect the rename.

2. **Create a new `zmbc-player/` (or `zmbv-player/`) that uses ffmpeg as
a decoding backend** to support playing any video format — not just
`.zmbc` files, but also MP4, MKV, AVI, MOV, etc. This would make the
desktop player a general-purpose retro-video viewer.

**Two architectural approaches for ffmpeg integration:**

- **Pipe-based (shells out to `ffmpeg` process):** Mirrors how
  `zmbc-encoder` already works (`zmbc-encoder/src/ffmpeg.rs`) — spawn
  `ffmpeg -f rawvideo -pix_fmt rgba ...` as a subprocess and read
  decoded frames from stdout. Simple, reliable, same ffmpeg-bin
  dependency the project already requires. Latency is higher per-frame
  but adequate for VOD playback. Seeking requires restarting the
  ffmpeg process at a new `-ss` position.

- **Library-based (Rust bindings to `libav*`):** Use a crate like
  `ffmpeg-next` (Rust-safe bindings to `libavformat`/`libavcodec`/`libswscale`)
  for in-process decoding without subprocess overhead. Supports frame-accurate
  seeking, direct buffer access, and is a more professional architecture.
  Increases build complexity (needs system `libav*` development headers)
  and may not compile in CI without extra dependencies.

The pipe-based approach is faster to ship and reuses existing
project patterns. The library-based approach is the eventual
desired state.

**What would be reused from the current player:**
- The egui/eframe `PlayerApp` UI shell (toolbar, scrubber, OSD,
  keyboard shortcuts, theme toggle, PNG export, A/B compare)
- The cpal audio output pipeline (replace `claxon` FLAC decode
  with ffmpeg-provided PCM audio)
- The `ui.rs` helpers (PNG writing, layout math)

**What needs new code:**
- An `ffmpeg_decoder.rs` module (or `ffmpeg_pipe.rs`) that wraps
  frame + audio extraction from a generic video file
- A format-agnostic clock/sync layer that works with any
  container's PTS/DTS instead of `.zmbc`'s fixed rational framerate
- Seek support via ffmpeg's `-ss` + `-noaccurate_seek` (pipe) or
  `av_seek_frame` (libav*)

**Interaction with other roadmap items:**
- §6.13 (structured logging) becomes more relevant once the player
  handles arbitrary input formats — diagnostic output from ffmpeg
  should go through a logging facade rather than raw `eprintln!`.
- This entry is independent of §6.17 (wasm encoder) — the decoder
  player targets desktop only, though a future wasm player could
  reuse the same ffmpeg-backed pattern via `ffmpeg.wasm`.


**Scope note:** This is a substantial new crate, not a small refactor.
Estimated at 50-100 person-hours for a pipe-based first cut,
significantly more for libav* integration.

### 6.21 Add CONTRIBUTING.md and CODE_OF_CONDUCT.md

**Status:** [x] — Priority: Medium

Both files already exist and are substantive. CONTRIBUTING.md covers setup,
lints, tests, guard scripts, doc-drift culture, licensing, and the § ID
convention. CODE_OF_CONDUCT.md adopts Contributor Covenant v2.1.

**Gaps filled 2026-07-17:** Added WASM decoder build instructions
(`wasm-pack build zmbc-server`), pre-commit hook setup (`prek install`),
pull request workflow (issue-before-PR, one review, squash-merge), § ID
convention (do not renumber), and links to ARCHITECTURE.md / FORMAT.md /
ROADMAP.md / DEPS.md.

### 6.22 Add CHANGELOG.md and define versioning policy

**Status:** [x] — Priority: Medium

Both files already exist:

- `CHANGELOG.md` — chronological log of notable changes, at project root.
- `VERSIONING.md` — comprehensive versioning policy covering SemVer 2.0,
  crate vs. wire-format version independence, workspace lockstep versioning,
  pre-1.0 milestone track, release process (bump → changelog → tag → publish),
  and pinned external tooling.

### 6.26 Refactor zmbc-server/src/lib.rs (WASM bindings monolith)

**Status:** [x] — Priority: Medium

**Done 2026-07-17:** Split the 1,775-line `lib.rs` into two files:

- **`src/decoder.rs`** (~640 lines) — `ZmbcWasmDecoder` state machine,
  `HeaderInfo`, all `#[wasm_bindgen]` impl blocks, internal helpers
  (`gop_offset`, `parse_index_entries`, `parse_index_entries_from_js`,
  `parse_metadata_json`, `json_escape`).
- **`src/lib.rs`** (~550 lines) — re-exports via `pub use decoder::*`,
  four standalone legacy wasm exports (`init`, `parse_footer_index`,
  `decode_range`, `decode_frame`), and both test modules (native
  `mod tests` + wasm `mod wasm_tests`).

The `#[wasm_bindgen]` proc-macro works correctly across module
boundaries — no test or binding changes needed.

**Not done (deferred):** crate rename to `zmbc-wasm`. The existing
crate name is stable and renaming would break every downstream
reference (`wasm-pack build`, web-player imports, CI scripts).
Deferred to a future crate-wide naming audit.

**Not done (deferred):** separate `tests/` directory. Test helpers are
shared between native and wasm test modules via `pub(super)` in
lib.rs's `mod tests`; extracting them to a `tests/` dir would require
a test-only lib target or duplication. Deferred as follow-up if test
suite grows significantly.

### 6.6 Explore metadata tags

**Status:** [ ] open

Decide whether a small tags block (title, author, capture date) is worth 
the extra bytes. Storage is zstd json before footer.

### 6.7 Store the number of the keyframe to use as screenshot.

**Status:** [ ] open

### 6.30 Add giscus comments to web video gallery

**Status:** [ ] open — Priority: Medium — gated on §5 (Cloudflare
deployment) + §6.9 (browse-and-watch UI being live).

Integrate [giscus](https://giscus.app/) — a comments widget powered by
[GitHub Discussions](https://github.com/features/discussions) — into the
`zmbc-web-player/` watch view so visitors can leave comments on individual
captures without a dedicated backend or database.

**How giscus works:**
- Visitors sign in with GitHub to post comments; replies and reactions use
  the GitHub Discussions API.
- Each capture page maps to a GitHub Discussion via the page pathname (e.g.
  `/watch?url=demo.zmbc` → discussion titled with the capture filename).
- Comments are created automatically by the giscus bot on first interaction.
- No database, no moderation UI — everything lives in the repo's Discussions
  tab.

**Setup requirements:**
1. The GitHub repository must be **public** and have **Discussions enabled**.
2. Install the [giscus GitHub App](https://github.com/apps/giscus) and grant
   it access to the repository.
3. The site must be served over **HTTPS** — GitHub's OAuth flow requires it.
   Cloudflare Pages (§5) provides this out of the box. Local development on
   `localhost` works without HTTPS; remote dev servers may need a tunnel.
4. Configure via [giscus.app](https://giscus.app/) to get the `data-repo-id`,
   `data-category-id`, and mapping parameters.

**Integration steps (`zmbc-web-player/`):**
- Add a `<div id="giscus-comments">` container below the player in the watch
  view template.
- Insert the giscus `<script>` tag (with `data-repo`, `data-repo-id`,
  `data-category-id`, `data-mapping="pathname"`, `data-strict="1"`,
  `data-loading="lazy"`).
- Add CSS styling to match the site's theme (`.giscus`, `.giscus-frame`).
- For the browse-grid landing page, optionally add a per-card comment count
  via the GitHub Discussions search API (informative, not blocking).
- Document the giscus environment variables in a `.env.example` or similar
  so self-hosters can configure their own repo.

**Deliverables:**
- A rendered comment thread under each capture in the watch view.
- Reactions (👍 ❤️ 🎉 etc.) work without page reload.
- No server-side component — purely client-side JS.
- Documented setup in CONTRIBUTING.md for self-hosted deployments.

**Cross-references:** §5 (Cloudflare deploy — giscus is client-side and works
with any static host; no additional infra needed beyond what §5 already
provides) · §6.9 (browse-and-watch web player — the watch view is where the
comment section lives).

### 6.37 Benchmark archive and historical trend tracking

**Status:** [x] — Priority: Low — Nice-to-have

The existing `scripts/zmbv-benchmark.sh` and `scripts/zmbv-benchmark-avi-repack.sh`
produce one-shot snapshot reports. There is no mechanism to track performance
over time, compare against previous runs, or spot regressions.

**What already exists:**
- `scripts/zmbv-benchmark.sh` — packs all fixtures through M0 (zlib) and M1
  (zstd), measures compressed size + encode time, outputs a Markdown table.
- `scripts/zmbv-benchmark-avi-repack.sh` — same but for AVI repack sources.
- `benchmark-report.md` — single snapshot (from 2026-07-09).
- `reports/` — empty directory, intended for archived runs.
- `zmbc-core/tests/gop_cache_benchmark.rs` — #[ignore]-gated GOP cache decode
  benchmark.

**Implemented 2026-07-17:**
- Added `--archive`/`--no-archive` flags to both scripts (default: archive on).
- Each run is archived to `reports/benchmark-<timestamp>-<githash>/` with
  `meta.json` (timestamp, git hash, encoder version, host), the full
  `benchmark-report.md`, and raw row data (`report-rows.txt`) for delta
  computation.
- After archiving, the script finds the latest previous archive and appends
  a **"Changes vs Previous Run"** section with per-fixture size and time
  deltas (`%+.1f%%`), written to both stdout and the report file.
- Updates `reports/trend.md` with a historical aggregate table (Date | Commit
  | Fixtures | M0 avg/src | M1 avg/src | M0 avg time | M1 avg time), appended
  each run so the file grows as a running log.

**Not done (deferred):**
- Web-based trend visualization (chart over time). The trend.md is plain
  Markdown, suitable for viewing on GitHub or converting with external tools.
- Automated CI benchmark runs. The scripts are manual today.

**Acceptance criteria:**
- [x] `--archive` flag saves run to `reports/benchmark-<ts>-<hash>/`.
- [x] `--no-archive` flag suppresses archival.
- [x] `meta.json` written with timestamp, git hash, encoder version, host.
- [x] Per-fixture delta table comparing against the previous archive.
- [x] `reports/trend.md` updated with running historical log.
- [x] Decode-speed and memory-usage measurements (via `zmbc-inspect --bench`
      + `/usr/bin/time -v`, wired into report table, delta, and trend).

### 6.38 Streaming GOP video decoder — decode frames one at a time without buffering the entire GOP

**Status:** [ ] open — Priority: Medium — Reduces peak decode memory
by 500× for default GOP size.

**Scope note:** This item covers video decode only. Audio in the ZMBC
format is already streaming (one continuous FLAC stream per GOP,
decoded frame-by-frame in the audio pipeline via claxon). Audio is
NOT the memory bottleneck and is out of scope here.

The current `ZmbzDecoder::decode_gop_atomic()` decodes ALL frames in a
GOP at once and returns `Vec<DecodedFrame>` (length K). Each
`DecodedFrame` holds a full RGBA framebuffer (`width × height × 4`
bytes). For the default keyframe interval of 256 frames:

| Resolution | Per-frame | 256-frame GOP |
|------------|-----------|---------------|
| 320×200    | 256 KB    | 64 MB         |
| 640×400    | 1.0 MB    | 256 MB        |
| 640×480    | 1.2 MB    | 307 MB        |
| 1280×720   | 3.7 MB    | 947 MB        |

This doesn't just waste memory — it reallocates the entire decoded
output vector for every GOP decode. The OS overhead (TLB misses,
page faults for 256+ pages on contact with every decoded frame)
adds non-trivial latency.

**The fix:** Add a streaming GOP decoder as a method on `ZmbzDecoder`
that yields frames one at a time, reusing the decoder's internal
`prev_frame` buffer (which the delta decoder already needs). The result
is a single pass over the deltas without allocating K framebuffers:

```rust
// `begin_gop` is a method on `ZmbzDecoder`, borrowing its inflater
// state + prev_frame buffer:
let mut stream = decoder.begin_gop(
    &payload, compression,
    uncompressed_size, keyframe_size, n_minus_1,
)?;
while let Some(frame) = stream.try_next()? {
    process(frame);  // one RGBA framebuffer, not K of them
}
```

Peak memory drops from K× framebuffer to just **2× framebuffer**
(one in the decoder's inflight `prev_frame`, one returned to the
caller). For 640×480: 614 MB → 2.4 MB.

**Why this works:** The ZMBZ codec is already a keyframe + K-1 delta
frames. The decoder decodes them sequentially inside
`decode_gop_atomic`. We're simply exposing that sequential decode
instead of buffering all results. The `begin_gop` method is anchored
on `ZmbzDecoder` because it needs access to the inflater state and
`prev_frame` buffer — it's not a standalone free function.

**Key consumers that benefit:**
- `zmbc-inspect --bench` (decode benchmark — avoids allocating K
  framebuffers just to measure decode time)
- `zmbc-player` desktop player (per-frame rendering — only needs
  one frame at a time)
- `zmbc-server` WASM decoder (range-requests only target one frame
  within a GOP, but `decode_gop_atomic` still decodes all K frames
  to get it)
- `SeekableZmbcReader::seek_to_frame` (O.9b path — already decodes
  all K-1 deltas to reach the target frame; the streaming decoder
  doesn't reduce decode WORK but eliminates the K× allocation
  overhead, which is the goal here. The decode latency is unchanged.)

**CPU vs memory distinction:** The streaming decoder does NOT reduce
the number of decompressions — it still has to decode all K-1 delta
frames to step through the GOP. What it saves is:
- K framebuffer allocations (one per frame → reused buffer)
- K RGBA pixel copies (clone from decoder → reuse in-place)
- The `Vec::push` reallocations as the vector grows

The time savings are proportional to the allocation/memcpy overhead,
not the decode work itself. The primary benefit is peak memory
reduction.

**WASM note:** `DecodedFrame` is what gets serialised across the
wasm-bindgen boundary. The streaming decoder would still produce
individual `DecodedFrame` values the same way — just one at a time
instead of a `Vec`. The wasm decoder already processes frames
sequentially for the sequential playback path; only the range-request
path (which seeks within a GOP) would need a streaming seek helper.

**Implementation sketch:**

1. Add `GopStreamDecoder` struct in `zmbc-core/src/decode.rs` with
   a pre-decompressed keyframe pixel buffer + the delta payload
   slices + cursor.
2. `ZmbzDecoder::begin_gop()` — decompresses the keyframe (mutates
   decoder's inflater + `prev_frame`), returns `GopStreamDecoder`
   that borrows the remaining delta payloads.
3. `GopStreamDecoder::try_next()` — if cursor is 0, clone `prev_frame`
   and return. If cursor < N-1, decode the next delta frame (mutating
   decoder state), clone `prev_frame`, return. If cursor == N-1,
   return None.
4. Retrofit `decode_gop_atomic` to use `GopStreamDecoder` internally
   with a `collect::<Vec<_>>()` call (or keep the existing function as
   a convenience wrapper).
5. Update `zmbc-inspect`, `zmbc-player`, `zmbc-server` to use the
   streaming API where appropriate.

**Acceptance criteria:**
- [ ] `GopStreamDecoder` added to `zmbc-core` with `begin_gop` + `try_next` API.
- [ ] Every frame produced by the streaming decoder is byte-identical
      to the corresponding element of `decode_gop_atomic`'s returned `Vec`.
- [ ] Peak memory measured via `/usr/bin/time -v` drops to ~2× framebuffer
      for any GOP size.
- [ ] Existing callers updated where appropriate (inspect bench, player, server).
- [ ] `decode_gop_atomic` either uses `GopStreamDecoder` internally or is marked
      as a convenience wrapper (not deprecated — the `Vec<DecodedFrame>` return
      is sometimes useful for batch processing).

### 6.39 Deprecate Mode 0 (zlib) — M1 (zstd) is better in every way

**Status:** [ ] open — Priority: Medium

Mode 0 (`CompressionType::Zlib`, backed by `flate2`) is strictly
inferior to Mode 1 (`CompressionType::Zstd`, backed by `zstd-sys`) on
every axis measurable from benchmark data:

| Metric | M0 (zlib) | M1 (zstd) |
|--------|-----------|-----------|
| Compression ratio | Baseline | ~20-40% smaller at default level 19 |
| Encode speed
| Decode speed
| Wasm support | No (`flate2` is native only) | Yes (`zstd` has `wasm` feature) |
| Rust ecosystem | Stable | Active, maintained by Facebook |

The encoder already defaults to `--mode 1` for the streaming path
(`run_encode_from_video` → `mode: 1`), but the CLI still accepts
`--mode 0` and the benchmark scripts exercise both modes. Keeping
the zlib codec path adds maintenance surface (testing, clippy,
fixes) with no compensating benefit.

**Why keep zlib in the decoder:** Archives encoded with M0 already
exist in the wild (the `avi-zmbc/` test fixtures, early developer
builds). The decoder MUST keep `CompressionType::Zlib` for the
foreseeable future to read these files. Deprecation is encoder-only:
the `--mode 0` flag becomes a no-op with a warning, but the decoder
side stays forever.

**Phase 1 — Warn (current):**
- [ ] Emit a deprecation warning on stderr when `--mode 0` or
      `--zlib-level` is passed to the encoder CLI.
- [ ] Update `zmbc-encoder --help` to mark `--mode 0` as deprecated.
- [ ] Update `scripts/zmbc-encode.sh --help` to steer users toward
      `--mode 1` / default.
- [ ] Default the benchmark scripts to M1-only (add a `--include-m0`
      flag for users who want to compare against the deprecated path).
- [ ] Update `docs/DEPS.md` to note that `flate2` is for decoder-side
      legacy compatibility only.

**Phase 2 — Remove (future, post-1.0):**
- [ ] Remove `CompressionType::Zlib` from the encoder's
      `ZmbzEncoder::new()` (the encoder no longer writes zlib).
- [ ] Remove `--mode 0`, `--zlib-level` CLI flags.
- [ ] Remove the encoder's zlib write path (`ZmbzEncoder::compress`
      with `CompressionType::Zlib`). The decoder's zlib decompression
      (`zlib_decompress` in `decode.rs`, which uses `flate2`) is
      KEPT for reading legacy M0 files — don't remove `flate2` from
      `zmbc-core`'s dependencies unless the decoder is refactored to
      use `zlib-rs` instead.
- [ ] Keep `CompressionType::Zlib` in `ZmbzDecoder` (decoder side)
      for legacy file reading. This variant stays in the wire format
      enum forever.
- [ ] Remove M0 columns from benchmark report tables, trend, and
      delta sections.

**Phase 3 — Audit (after removal):**
- [ ] Verify all `avi-zmbc/` test fixtures still decode correctly
      with the zlib decoder path.
- [ ] Confirm clippy-clean without `flate2` dependency.
- [ ] Update `CHANGELOG.md` with the removal.

---

## 7. Cross-references — How this file relates to the rest

| Doc | What it covers | Where to look for open items |
|---|---|---|
| **This file (`ROADMAP.md`)** | Forward-looking work and point-in-time task history — priority-ordered for triage. | You are here. |
| [`README.md`](../README.md) | Newcomer-facing overview + install + run. | No mirrored issue list — the README's Status section links here for open/blocked items and to `CHANGELOG.md` for landed work. |
| [`ARCHITECTURE.md`](../ARCHITECTURE.md) | Engineer-onboarding design doc. | §8 "Open architectural issues" — see [`Recently Landed`](#recently-landed-audit-trail) for the resolved-and-removed §0/§1 entries. |
| [`SPEC.md`](../SPEC.md) | The rules + the requirements. | §3 / §4.1 wording fix landed in commit `223b17c`. |
| [`docs/FORMAT.md`](./FORMAT.md) | Byte-by-byte container spec. | §6 (max-dim rule, commit `2111bc5`) + the "pass-through" wording fix (commit `223b17c`; git log 223b17c --oneline). |

## Format Constants Reference

The `.zmbc` container (Version 1) uses: 40-byte header with ZMBC magic,
max dimension 8192 pixels, 32-byte GOP lead-in (47-byte with §6.35 `GopTimeAudio`),
16-byte trailer.
