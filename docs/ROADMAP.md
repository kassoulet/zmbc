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
`[ ]` open &nbsp;·&nbsp; `[~]` open but blocked (external) &nbsp;·&nbsp;
`[x]` done (kept here only as a tombstone for context) &nbsp;·&nbsp;
`[x] moot` (tombstone — ask no longer applies; canonical example: §6.4).

*§ IDs are stable across cleanup cycles; numeric gaps reflect completed work — see
[`Recently Landed`](#recently-landed-audit-trail). New contributors: do not renumber.*

---

## Recently Landed (Audit Trail)

*Kept here for historical context previously tracked in TASKS.md.*

- `7e7a41a`: **Historic-comment cleanup:** Removed historic ticket breadcrumbs from doc-comments + prose across 30 files, replaced `pre-O.9b` → `legacy per-frame` naming, and silenced `clippy::doc_lazy_continuation` crate-wide.
- `a321b94` / `5a77b1c`: **Docs & Workspace consolidation:** Dropped deprecated `web/` shell, consolidated the pipeline, deleted `TASKS.md` (making `ROADMAP.md` the sole tracker), and introduced `knowledge.md` for agent contexts.
- **T.8 / T.7:** Added dedicated Display Aspect Ratio (PAR 4:3) byte in the container header and auto-rescale logic for zoomed DOS captures.
- **O.9b:** **GOP-block consolidation:** Wire format collapsed to one `GopBlock` per GOP; audio consolidated into one continuous FLAC stream per GOP. Reader migrated to `read_container_block` dispatch.
- **[current]:** **Default GOP size changed to 500 frames:** Previously the default keyframe interval was `round(10 × fps)` (~600 at 60 fps, ~500 at 50 fps). Now a fixed 500 frames regardless of framerate. Users can still override via `--keyframe-interval N`. Added to `GOP_SIZES` benchmark array so the new default is benchmarked alongside existing values.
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

- `[current]:` **§6.11 web-player dedup landed:** Extracted `AudioPlayer` class → zmbc-web-player-shared/src/audio.ts, `escapeHtml` → zmbc-web-player-shared/src/dom.ts, `gopAudioOffset` (free function taking explicit `HeaderInfo`) → zmbc-web-player-shared/src/audio-sync.ts. Updated shared `package.json` exports map. Dropped inline copies from zmbc-web-player-simple/src/player.ts, zmbc-web-player/src/watch.ts, and zmbc-web-player/src/browse.ts. Confirmed renderer.ts / shaders.ts / decoder.ts were already the single source of truth (no action needed on those). Post-dedup, every previously-duplicated symbol lives in exactly one location. tsc --noEmit clean across all three packages; vitest passes (zmbc-web-player-simple's decoder.test.ts).

## 3. Test gaps — Code-review findings not yet exercised

### 3.3 End-to-end lossless comparison against source video

**Status:** [x] done — all originally deferred §3.3 rows landed
(audio PCM bit-exact 4af90c9 + RGB888 24-bit a1e4839 + K=600 long-GOP
delta-chain 920299d + per-pixel VFR coverage + xtal_004 fixture-extend).

Extended `e2e_lossless_round_trip.rs` to cover 13 scenarios across
5 pixel formats (RGB565 / RGB555 / RGB888 / XRGB8888 / Pal8), 2 compression
modes (zlib / zstd), K=1 all-intra + K=600 long-GOP, and per-frame audio
PCM bit-exact verification via `zmbc_core::cumulative_samples()` lockstep:

| Pixel format    | Mode 0 (zlib) | Mode 1 (zstd) | K=1 | K=600 |
|---|---|---|---|---|
| RGB565le (mandelbrot)  | ✓ | ✓ | — | — |
| RGB565le (testsrc)      | ✓ | ✓ | ✓ | ✓ |
| RGB555le (testsrc)      | ✓ | ✓ | — | — |
| RGB555le (VFR 5012/100) | ✓ | ✓ | — | — |
| RGB888 (bgr24_testsrc CFR 50) | ✓ | ✓ | — | — |
| RGB888 (bgr24_testsrc VFR 5012/100) | ✓ | ✓ | — | — |
| XRGB8888 (dope_003)     | ✓ | ✓ | — | — |
| XRGB8888 (xtal_004)     | ✓ | ✓ | — | — |
| Pal8 (pal8_testsrc CFR) | ✓ | ✓ | — | — |
| Pal8 (VFR 5012/100)     | ✓ | ✓ | — | — |
| RGB565le (vfr-ntsc 30000/1001)    | ✓ | ✓ | — | — |
| RGB565le (vfr-5012 5012/100)     | ✓ | ✓ | — | — |

Audio PCM: source PCM extracted at native bit depth (s16le/s24le/s32le),
decoded claxon `i32` samples serialised at the matching depth, per-frame
byte slice compared via `cumulative_samples(n+1) - cumulative_samples(n)`.
HTML report written to `target/e2e_lossless_report.html`.

All §3.3 originally-deferred rows are now landed:
- ✓ K=600 extreme (920299d) — K=1 covers all-intra edge; K=600 was the
  next interesting long-GOP delta-chain boundary after K=1.
- ✓ Per-pixel VFR coverage — added pal8 / rgb555le / bgr24 VFR rows at
  5012/100 fps; each uses a 0.6 s × 5012/100 fps ≈ 30-frame SHORT-mode
  fixture (well under the §6.0 50 MiB cap).
- ✓ xtal_004 fixture-extend — `scripts/zmbv-gen-fixtures.sh` now
  auto-extends `xtal_004_long_fixture.mkv` in-place via
  `tpad=stop_mode=clone:stop_duration=0.1` re-encode (zmbv is
  intra-only → cloned frames are valid I-frames), so the XRGB8888
  row of the table lights up instead of being gracefully skipped.

## 4. Blocked on hardware — Validation (Phase 1.5)

**§4.2** moved to [x] done — software-verified via §3.3's
`e2e_lossless_round_trip.rs` (13 fixtures × 2 modes × 5+ pixel formats
× per-frame pixel-exact diff against ffmpeg reference dumps). The
original prose grouped §4.1 + §4.2 under "hardware blocked"
pre-§3.3; lifted in audit 2026-07-14 once the round-trip coverage was
confirmed to satisfy the byte-for-byte check in software without
needing manual human-eye inspection.

### 4.1 Zero screen tearing, no interleaving artifacts, no timing drift over 5+ minute playback

**Status:** [~] blocked on physical playback hardware + reference
captures on local disk. R.1, R.8 (lockstep audio math via
`cumulative_samples()`), and R.9 are resolved — re-encode pipeline +
clock math + audio fix remain installed. Only this human-eye +
capture-card visual check remains outstanding.

### 4.2 Compare decoded output against reference files frame-by-frame

**Status:** [x] done (lifted in audit 2026-07-14 to software-verified
via §3.3's `e2e_lossless_round_trip.rs`; see §3.3 entry for the
coverage matrix).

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

### 6.0 Prevent large fixture uploads to remote

**Status:** [x] done — see commit `aeed460` (script + 6-test suite) and `4aa3f80` (test-suite expansion: rename + boundary + dead-code fix)

A `prek` `pre-push` hook was added that rejects any staged push containing
files above a **50 MiB** threshold. Plumbing:

- `scripts/large-fixture-guard.sh` shells out to `git cat-file -e` for
  existence check (handles submodule churn + deleted paths via
  silent-skip), then `git cat-file -s` for size.
- Threshold 50 MiB matches the GitHub LFS recommendation + uses the
  `origin/main` ref so forks still benefit (their `origin` is their own
  fork's push target).
- `--diff-filter=d` (lowercase) excludes pure deletions.
- Fall-back to `git ls-tree -r HEAD` when `origin/main` ref is absent
  (new-branch case).
- Wired in `.pre-commit-config.yaml` after `web-tsc-new` as a `language:
  script` `pre-push` stage.

Test suite (`zmbc-encoder/tests/large_fixture_guard.rs`, 9 integration
tests): pure-deletion pass-through, oversize-add rejection, oversize-add
rejected when paired with a deletion, rename of oversize file rejected,
exactly-at-threshold (50 MiB) passes, one-byte-over-threshold (50 MiB + 1)
rejects, empty diff, and two foundational scaffolding cases.

Original problem statement (kept for context): add a CI check or
pre-commit hook that rejects commits containing files above a size
threshold (e.g. >10 MB) in paths that should only hold test fixtures
(`avi-raw/`, `avi-repack/`, `avi-zmbc/`). The purpose was to prevent
accidental `git push` of multi-gigabyte video captures.

### 6.3 Review `/tmp` usage

**Status:** [x] done — audited `zmbc-encoder` and `zmbc-inspect`
for `std::env::temp_dir()` usage; all production temp files route
through `TempDir`/`TEMP_REGISTRY`; test code has Drop-based cleanup
or is intentionally exercising the sweep machinery. No changes needed.

### 6.10 Code organisation: split large `main.rs` files

**Status:** [x] done

`zmbc-encoder/src/main.rs` is >6,000 lines — the largest single file
in the project.  Clippy already flags a duplicate `#[test]` attribute
and dead code (`reencode_zero_frames_succeeds`) as symptoms of file
bloat.  A future cleanup pass should:
- Split the encoder's CLI handlers, verify logic, and test helpers
  into submodules (`cli.rs`, `verify.rs`, etc.).
- Move the e2e test scaffolding out of `main.rs` into dedicated
  `tests/` files where it belongs, eliminating the `#[allow(dead_code)]`
  on `probe_flac_streaminfo` (line 1740).

### 6.11 Web player code deduplication

**Status:** [ ] open — Priority: Medium

`zmbc-web-player-simple/src/decoder.ts` and
`zmbc-web-player/src/decoder.ts` are near-identical copies (~600 lines
each).  The browse player was scaffolded to reuse the simple player's
decoder but ended up forking it.  The two should share a single
`decoder.ts` via a workspace package or a symlink so fixes (e.g.,
`lastAudio` plumbing in the audio-sync changeset) don't need to be
applied twice.  Also affects `renderer.ts` and `shaders.ts`.


**Resolution (2026-07-16):** Audit confirmed `renderer.ts` / `shaders.ts` / `decoder.ts` are NOT duplicated outside `zmbc-web-player-shared/` — they have been the single source of truth since the monolith split. The actual remaining duplication was a smaller set: the `AudioPlayer` class (defined byte-near-identically in both `zmbc-web-player-simple/src/player.ts` and `zmbc-web-player/src/watch.ts`), the `escapeHtml` helper (in `zmbc-web-player/src/{watch,browse}.ts`), and the `gopAudioOffset` private method (on `Player` and `WatchApp`). Surgical extraction landed in:
- `zmbc-web-player-shared/src/audio.ts` — `export class AudioPlayer` (verbatim from `player.ts`, with §6.11 dedup rustdoc).
- `zmbc-web-player-shared/src/dom.ts` — `export function escapeHtml`.
- `zmbc-web-player-shared/src/audio-sync.ts` — `export function gopAudioOffset(frame, gopStart, header)` as a free function (was previously an instance method using `this.header!`).
- `zmbc-web-player-shared/package.json` `exports` map gained `./audio`, `./dom`, `./audio-sync`.
- `zmbc-web-player-simple/src/player.ts` lost its inline `AudioPlayer` class + `gopAudioOffset` method.
- `zmbc-web-player/src/watch.ts` lost its inline `AudioPlayer` + `gopAudioOffset` + `escapeHtml`.
- `zmbc-web-player/src/browse.ts` lost its inline `escapeHtml`.

Post-dedup, every duplicated symbol lives in exactly one location in `zmbc-web-player-shared/src/`. `tsc --noEmit` clean across all three packages; vitest passes (`zmbc-web-player-simple`'s `decoder.test.ts`). `Player.playLoop()` vs `WatchApp.loop()` are NOT byte-identical (different surrounding UI, different error handling), so the playback loop itself was deliberately left out of scope; a future cleanup could extract a `PlaybackLoop` helper.

### 6.12 AudioEngine doc-comment drift

**Status:** [x] done

The `AudioEngine` struct + `buffer_cap` field doc-comments now read
`~10 seconds of audio` to match the actual code (`buffer_cap =
(final_rate × channels × 10)` from `init_audio_output`, bumped in
commit `4319a66`). Caveat: capacity is derived from the device's
negotiated final rate (post-resampler fallback), so on slow devices
the bound tracks the actual played seconds — not a flat 10 s wallclock
across all hosts.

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

### 6.14 Volume UX polish

**Status:** [x] done

The volume slider (commit `6da0e94`) now has:
- **Keyboard shortcuts** — `Ctrl+↑` / `Ctrl+↓` bump volume by ±10%
  (11 presses cover 0%..100%). Auto-enables audio on the way up so
  the user hears the change; `M` remains the explicit mute toggle,
  semantically distinct from "raise from silence".
- **OSD readout** — the existing `audio=` line now reads
  `audio={codec} vol={NN}% {suffix} {sample_rate}Hz`, where `{suffix}`
  is `(M)` when muted, `(zero)` when audio is on but volume==0,
  empty otherwise. Visible via `O` toggle.
- **Visual feedback at volume==0** — the audio toolbar button now
  uses a 3-state icon (🔇 muted / 🔈 on-but-silent in dim grey /
  🔊 normal) instead of the prior binary (🔇/🔊). The dim grey on
  🔈 telegraphs "audio enabled, output is at 0%" without disabling
  the mute toggle.

### 6.15 Inner-ZMBV chunk header: SKIP bit on redundant deltas

**Status:** [x] done

**Resolution (this revision):** Implemented as
`pub const INNER_FLAG_SKIP_FRAME: u8 = 0x08;` in
`zmbc-core/src/decode.rs` (alongside `SUB_FILTER_FLAG`); encoder
emits a 1-byte `[INNER_FLAG_SKIP_FRAME]` zlib/zstd-wrapped chunk
via [`ZmbzEncoder::encode_skip_frame`] inside the new byte-equality
fork of [`ZmbzEncoder::encode_gop_atomic_video`]; decoder early-
returns from [`ZmbzDecoder::apply_delta`] (now consumes the FULL
inner chunk — leading flags byte + optional palette + per-block
opcode stream — with a forward-compatibility doc comment warning).
Mutually exclusive with KEYFRAME (`UnknownDeltaOpcode(0x09)`) and
HAS_PALETTE (`UnknownDeltaOpcode(0x0A)`). 4 decode + 2 encode
round-trip tests passing (`skip_frame_inner_chunk_…`,
`skip_frame_with_…`, `gop_atomic_skip_frame_…`,
`encode_skip_frame_…`). Workspace `cargo clippy --workspace
--all-targets -- -D warnings` and `cargo fmt --all -- --check`
both pass; `cargo test --workspace` green (70+ tests, 0
failures).

The 8-bit header byte at offset 0 of every decompressed inner
ZMBV chunk (the byte [`FrameType::peek_frame_type`][inner-peek] reads
exactly one byte of to classify Keyframe vs Delta) currently uses
bit 0 (`0x01`, KEYFRAME), bit 1 (`0x02`, HAS_PALETTE — the
per-frame inner-ZMBV flag for an inlined 768-byte palette patch,
documented in `zmbc-core/src/decode.rs`'s module-level `//! bit 1
— HAS_PALETTE (1 = next 768 bytes are a 256xRGB palette patch)`
rustdoc), and bit 2 (`0x04`, [`SUB_FILTER_FLAG`][sub] for PNG-Sub on
planar byte-per-channel keyframe bodies). Bits 3 (`0x08`), 4
(`0x10`), 5 (`0x20`), 6 (`0x40`), 7 (`0x80`) are all unused.

Add a new `INNER_FLAG_SKIP_FRAME` bit (suggested: bit 3 = `0x08`)
on per-delta-frame chunks: chunk has KEYFRAME=0, HAS_PALETTE=0,
SKIP_FRAME=1, and carries **no opaque opcode stream after the
flags byte**. The decoder keeps `prev_frame` unchanged.

The bit applies **only at the per-delta-frame level** (i.e. inside
a GOP body — where each of the K chunks already starts with its
own inner header byte — or in the legacy per-frame `FrameBlock`
shape). It is **not** an outer-container FrameFlags byte. Each
GOP's K chunks already have independent inner header bytes; a
`0x08`-flagged delta inside the GOP body records "no opcode
stream" without disturbing the GOP's outer lead-in layout at
all.

**Wire format (decompressed inner-ZMBV chunk):**

| Offset | Field | Notes |
|--------|-------|-------|
| 0      | Flags byte | bit 3 set on a delta = skip-frame |
| 1..    | Opaque opcode stream | empty when SKIP bit set |

Total inner payload for a skip-frame delta is exactly **1 byte**
(the flags byte itself). The compressed-on-disk cost is the
zlib/zstd wrapper overhead (~few bytes for a tiny payload like
this). The outer GopBlock `keyframe_decompressed` /
`gop_video_uncompressed` accounting in the GOP lead-in is
unaffected: `keyframe_decompressed` still counts the keyframe
body, and the GOP body's stream length still equals
`gop_video_uncompressed` (the decoder just walks the body in
1-byte chunks for skip-deltas instead of N×opcode-block-grid).

Effective compression: a 30 s static interval that currently
encodes as a keyframe + ~900 deltas (each ~50-200 bytes of
filter data on identical input) collapses to a keyframe + ~900
single-byte skip-frame chunks inside the GOP body. The
container-level `gop_video_payload` shrinks by roughly the size
delta of one inner opcode stream minus one byte, so on a
320×200 50 fps sample with a full second of static content the
net saving is on the order of 95%.

**Encoder behaviour (writer-side):**
- Inside `encode_gop_atomic()` in `zmbc-core/src/encode.rs`, after
  the keyframe body, for each subsequent delta `i ∈ [1..K]`:
  - Compare the freshly encoded RGBA buffer against the prior
    `prev_frame` buffer. Equal → emit a 1-byte skip-frame chunk
    containing only `flags = 0x08` (KEYFRAME=0,
    HAS_PALETTE=0, SKIP_FRAME=1).
  - Otherwise → emit the normal delta opcode stream as today.
- The leading keyframe body is unaffected (it carries bit 0 /
  bit 1 / bit 2 as today; never the skip bit, since a
  "skip keyframe" reduces to emitting a degenerate 1-byte body
  which is strictly worse than just emitting a real keyframe
  with sub-filter on).
- For 8 bpp content where the palette never changes between
  frames, the inner palette-patch flag (bit 1) remains off —
  every chunk is either keyframe-with-palette or
  delta-no-palette-no-op.

**Decoder behaviour (reader-side):**
- New `pub const INNER_FLAG_SKIP_FRAME: u8 = 0x08;` in
  `zmbc-core/src/decode.rs`, alongside `SUB_FILTER_FLAG`.
- In `apply_delta()` and the GOP body's delta walker (`apply_delta`
  called from `decode_gop_atomic`): when the leading flags byte
  has bit 3 set, return immediately (after consuming the 1-byte
  flags overhead, before walking the bw×bh block grid). The
  `prev_frame` buffer is left untouched, so the next frame's RGBA
  reads back the same buffer via `raw_to_rgba()`.
- `FrameType::peek_frame_type()` continues to classify the chunk
  as Keyframe vs Delta using bit 0 only; the new SKIP bit is
  orthogonal and does not affect the GopBlock-lead-in keyframe-bit
  threading used by the seekable reader's
  `gop_video_payload`-keyframe-bit classifier.
- **Mutually exclusive with KEYFRAME bit (bit 0):** the encoder
  must never emit `0x01 | 0x08` (a "skip keyframe"). The decoder
  treats the KEYFRAME bit as authoritative for `is_keyframe`
  classification; SKIP semantics only take effect on a delta
  (`flags & 0x01 == 0`).

**Compatibility impact (per [`docs/FORMAT.md`](./FORMAT.md) §Spec Notes E2):**
- Reserving a feature bit is **not** a forward-compatible
  extension. The `decoder` path in this crate currently treats the
  inner-chunk flag byte as `flags & 0x01` (keyframe bit) and
  `flags & 0x02` (HAS_PALETTE) plus `flags & SUB_FILTER_FLAG`
  for sub-filter, but does not hard-reject unknown bits — so the
  SKIP bit is forward-readable (old decoders silently treat a
  skip-frame delta as an empty delta, which is byte-exact,
  because there's no opcode stream after the flag). Adding the
  bit to the writer end while leaving decoders untouched is a
  safe enhancement. Per the project's SPEC §3 / NOTES E2
  reserved-bit policy, a more aggressive SKIP bit that *did*
  change the wire semantics would still require an atomic
  re-cut of archives in lockstep with the new encoder, but the
  forward-readable degenerate case here is a strict subset.
- The `inverse_map_rgba` e2e fixture in
  `zmbc-encoder/tests/e2e_lossless_round_trip.rs` would benefit
  from a new row exercising skip-frame emission: encode a
  synthetic clip with a forced static interval, confirm the
  writer emits `0x08`-flagged deltas and the round-trip is
  byte-exact (trivially it should be — the inner no-op
  preserves `prev_frame`). OSD status-bar text could optionally
  surface `⌗ skips=N` so verbose playback makes the bandwidth
  saving visible without a separate count-trace tool.

**Skip frames within a GOP (not at the GOP level itself):**
- The current wire format is one `GopBlock` per GOP, with K
  per-frame inner chunks inside a single zlib/zstd-compressed
  video payload. Under the new flag, a GOP whose frames 1..K-1
  are all byte-identical to frame 0 would emit a keyframe body
  + (K−1) single-byte skip-frame chunks. The GOP's
  `keyframe_decompressed` field still counts only the keyframe
  body bytes; `gop_video_uncompressed` counts the full
  decompressed body, including the skip bytes. The
  `encode_gop_atomic_video()` path in `zmbc-core/src/encode.rs`
  needs to fork on the byte-equality check before dispatching
  to the existing delta encoder; no `GopBlock`-lead-in change
  required.

[inner-peek]: ./zmbc-core/src/decode.rs#frametypepeek_frame_type
[sub]: ./zmbc-core/src/decode.rs#sub_filter_flag

### 6.16 Encode report V2 — 10 captures + per-GOP chart + all-GOPs detail

**Status:** [x] done (commit `1afe8fd`)

**Design rationale:**

- **Algorithm choice (count-based 10 picks over time-based
  @30 s cap-20).** The previous picker produced variable
  frame counts — 3 for short clips (via a "first/middle/
  last" fallback), 20 for long clips — and the `--report`
  docstring inaccurately said "first, middle, and last".
  The new picker is deterministic: `MAX_CAPTURE_POINTS = 10`
  evenly-spaced indices across `[0, total_frames)`, with
  frame 0 and the final frame always included, and sources
  with `total_frames ≤ 10` simply emit every frame.
  `MAX_CAPTURE_POINTS` is module-level `pub const` so the
  tests pin against a single source of truth. Caption
  computation uses source `framerate_num / framerate_den`
  (primary) → `total_frames / duration_secs` (fallback) →
  all `"0:00"` if neither is known, rather than silently
  emitting junk timestamps.

- **Why drop the 50-row per-GOP detail cap.** Each row is
  ~70 bytes of HTML; even a 1000-GOP capture fits in
  ~70 KiB — well inside the report's self-contained-HTML
  contract. Modern browsers render a thousand-row table
  natively without needing pagination. The previous cap
  also produced silent data loss: any capture with > 50
  GOPs lost 90% of its per-GOP distribution, defeating the
  corresponding chart's x-axis integrity.

- **Why SVG (not Canvas or a JS bar-chart library).** The
  report's contract is "fully self-contained; opening it
  offline renders identically" (per the module-level `//!`
  in `zmbc-encoder/src/report.rs`). Inline SVG is
  declarative — no script execution needed for the chart,
  no external font or image fetch past the existing base64
  PNG embeds. Per-bar `<title>` tooltips expose exact byte
  counts on hover without JS. The single
  `viewBox="0 0 1000 240"` scales the chart to whatever
  container the user pastes it into. The dashed mean-line
  overlay is one `<line>` (no animation loop), and the
  X-axis tick labels carry a `last_label_idx` dedup so
  `n ≤ 4` still emits distinct labels.

**Implementation:**

- `build_capture_points(total_frames, duration_secs,
  framerate_num, framerate_den) -> Vec<(u32, String)>` —
  pure leaf helper; module-level
  `pub const MAX_CAPTURE_POINTS: usize = 10`.
- `render_per_gop_section` — 50-row cap removed; new
  `render_per_gop_chart_svg` helper rendered above the
  detail table; new `format_bytes_short` (B/KiB/MiB/GiB)
  helper for axis labels + tooltips.
- CLI `--report` docstring updated from "first, middle,
  and last" to "up to 10 evenly-spaced frames" so help
  text matches implementation.
- CSS additions in the report's `STYLE` const:
  `.gop-chart` (responsive `width: 100%; max-width:
  1000px`), `.chart-label`, `.chart-bar` (with hover
  transition), `.chart-mean`, `.chart-mean-label`.
  Dark-mode variants under
  `@media (prefers-color-scheme: dark)`.
- Tests: 4 new (`render_per_gop_section_shows_all_gops_with_chart`,
  `render_per_gop_chart_svg_renders_*`, `format_bytes_short_*`),
  6 existing capture-picker tests updated to the new
  count-based model.

### 6.18 Audit `detect_zoom` x2 detection against xtal_004

**Status:** [x] closed — audit gap closed by commit `d930d37`

The `detect_zoom(width, height)` helper in
`zmbc-encoder/src/main.rs` recognises integer zoom factors on
classic DOS resolutions (e.g. a 640×400 source that was recorded
zoomed from native 320×200 should rescale back to 320×200 for the
on-disk framebuffer). The function was previously falsely
rescaling 640×400 → 320×200 because it matched 320×200 as a 2×
zoom before checking that 640×400 is itself a native DOS
resolution. The bug silently corrupted the xtal_004 e2e fixture
(XRGB8888 / 640×400 DOS capture) — the encoder downscaled to
320×200, then the round-trip test compared against the source's
640×400 reference and failed on every frame.

**Fix landed in commit `cecea33`** (`zmbc-encoder/src/main.rs`):
two-pass lookup — exact-match native check first, then integer
zoom scan in descending resolution order. The XRGB8888 (xtal_004)
row of §3.3's `e2e_lossless_round_trip.rs` matrix now lights up
correctly.

**Audit gap closed in commit `d930d37`** (`zmbc-encoder/src/main.rs`):
new dedicated `#[cfg(test)] mod detect_zoom_tests` block placed
immediately before the catch-all `mod tests` block, containing the
five cases from the §6.18 audit spec verbatim:

- `detect_zoom_320_200_is_native` → `(320, 200)` ⇒ `None`
- `detect_zoom_640_400_is_native_not_2x_of_320_200` → `(640, 400)` ⇒ `None` (the regression case)
- `detect_zoom_640_480_is_native` → `(640, 480)` ⇒ `None`
- `detect_zoom_320_400_is_native` → `(320, 400)` ⇒ `None` (native DOS double-height mode)
- `detect_zoom_synthetic_1280_800_is_2x_of_640_400` → `(1280, 800)` ⇒ `Some((640, 400))` (positive-path 2×)

The synthetic 2× case covers the integer-zooming branch's forward
direction (no real fixture exists that exercises 2× zoom); the integration suite continues to provide end-to-end
validation alongside the new unit tests. Each of the
first four tests would FAIL if a future refactor reverted to the
pre-cecea33 integer-zoom-first ordering (returning `Some((320,
200))`); the fifth pins the descending-resolution scan order (an
ascending scan would also return `Some((320, 200))` for the
1280×800 input and fail). The pre-existing
`detect_zoom_two_pass_lookup` test inside the broader `mod tests`
block continues to cover additional synthetic cases (3× zoom,
non-DOS resolution).

The xtal_004 round-trip itself is covered by
`zmbc-encoder/tests/e2e_lossless_round_trip.rs` via the
`(XRGB8888 (xtal_004), Mode 0, Mode 1)` row — the fixture-extend
logic (auto-`tpad=stop_mode=clone` for <30 frames) keeps it under
the §6.0 50 MiB pre-push guard.

*Section-numbering note: this entry was originally drafted as §6.16 ("Audit `detect_zoom` x2 detection against xtal_004"); commit `1afe8fd` (encode-report V2 + wasm-encoder additions) renumbered it to §6.18. Future greps for the older label "§6.16 detect_zoom" land here.*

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
- §6.11 (web player code dedup) is orthogonal — both minimal and
  ffmpeg-backed desktop players share the egui codebase; the web
  players are separate.

**Scope note:** This is a substantial new crate, not a small refactor.
Estimated at 50-100 person-hours for a pipe-based first cut,
significantly more for libav* integration.

### 6.20 Add open source license file

**Status:** [x] done — dual MIT / Apache 2.0 chosen and committed

`LICENSE-MIT` and `LICENSE-APACHE` files created. README.md updated
with license badge, license section, and contributing section.

### 6.21 Add CONTRIBUTING.md and CODE_OF_CONDUCT.md

**Status:** [ ] open — Priority: Medium — strongly recommended for
public release. The project has no `CONTRIBUTING.md` or
`CODE_OF_CONDUCT.md`. These are standard for GitHub open source
projects and are expected by potential contributors.

**CONTRIBUTING.md should cover:**
- How to set up a development environment (Rust toolchain 1.97.0,
  ffmpeg dependency, Node.js for web players)
- How to run tests (`cargo test --workspace`, npm test)
- How to run lints (`cargo clippy --workspace --all-targets -- -D warnings`,
  `cargo fmt --all -- --check`)
- How to build the WASM decoder (`wasm-pack build zmbc-server`)
- Pre-commit setup (`prek install`)
- Pull request workflow and review expectations
- The § ID convention used in ROADMAP.md (do not renumber)
- Link to [`docs/ARCHITECTURE.md`](./ARCHITECTURE.md) and
  [`docs/FORMAT.md`](./FORMAT.md)

**CODE_OF_CONDUCT.md:**
- Adopt the [Contributor Covenant](https://www.contributor-covenant.org/)
  v2.1 (most widely used standard).

### 6.22 Add CHANGELOG.md and define versioning policy

**Status:** [ ] open — Priority: Medium

The project has no `CHANGELOG.md` and all crates are at version
`0.1.0`. Before public release:

**Action:**
- Create `CHANGELOG.md` documenting notable changes per version,
  following [Keep a Changelog](https://keepachangelog.com/) format.
- Define a versioning strategy (e.g., Semantic Versioning 2.0).
  Since the `.zmbc` container format is WIP (Version 1, redefined
  in place per SPEC.md), consider marking the initial crates as
  `0.2.0` or `1.0.0-dev` to signal pre-1.0 stability.
- Bump all workspace crate versions in lockstep for initial release.
- Add a `RELEASE.md` or release section in CONTRIBUTING.md explaining
  the release process.

### 6.23 Add .gitattributes and SECURITY.md

**Status:** [x] done

`.gitattributes` created with standard Rust project settings
(text=auto, shell eol=lf, batch eol=crlf, linguist-generated for
Cargo.lock + .wasm). `SECURITY.md` created with vulnerability
reporting policy and response timeline.

### 6.24 CI hardening: dependency vulnerability scanning

**Status:** [x] done

`cargo-audit` and `cargo-deny` steps added to the CI workflow
(run after test suite completes, for CI output readability).
The `dtolnay/rust-toolchain` pin was also simplified to `@master`
(auto-reads `rust-toolchain.toml`).

**Note:** The dependabot.yml already covers Cargo + npm + GitHub
Actions weekly updates (was already present before this entry).

### 6.25 Split monolithic zmbc-player/src/main.rs (3,406 lines)

**Status:** [x] done — cache extracted to `cache.rs`, tests moved to `src/tests.rs`, `main.rs` reduced from 980→223 lines

The `zmbc-player/src/main.rs` file is 3,406 lines — the second-largest
file in the project. It contains the egui app, audio engine, test
helpers, and several cache-benchmark tests all in one file. This was
identified in the REFACTOR.md audit but is not yet tracked as an
open item.

**Action:**
- Move audio logic into `src/audio.rs` (already partially there —
  extract remaining inline audio helpers).
- Move large test blocks (GOP cache profile, slow-decode fallback,
  real-thread swap test) into `tests/` files.
- Extract cache management helpers from `PlayerApp` into a separate
  `cache.rs` module.
- Move screenshot/write_png logic into `src/ui.rs`.

### 6.26 Refactor zmbc-server/src/lib.rs (WASM bindings monolith)

**Status:** [ ] open — Priority: Medium

The `zmbc-server/src/lib.rs` file is 1,767 lines mixing wasm-bindgen
bindings, the stateful `ZmbcWasmDecoder` struct, streaming decode
logic, range-request handling, and extensive test modules. This
makes it hard to reason about the public API surface and harder to
add new features.

**Action:**
- Split into modules: `bindings.rs` (wasm exports),
  `decoder.rs` (ZmbcWasmDecoder state machine), `stream.rs`
  (range-request / GOP walking), and a `tests/` directory.
- Consider renaming the crate to `zmbc-wasm` for clarity now that
  it's consumed as a wasm-pack target (not a server).

### 6.27 Audit and reduce panicking code paths in production

**Status:** [x] done

- `streaming.rs:290` — `unreachable!()` converted to `return Err(...)`
- `main.rs:1336` — `unreachable!()` converted to `return Err(...)`
- `audio.rs` — all 4 `Mutex::lock().unwrap()` →
  `Mutex::lock().expect("poisoned")` for better diagnostics
- `app.rs` — both `.expect("GOP decode returned zero frames")` →
  `.ok_or_else(|| ...)?` (proper error propagation in Result context)

**Remaining (acceptable for production):**
- `temp.rs`: `TempDir::path() called after drop` — infallible assertion
- `footer_tracker.rs`: slice indexing — statically bounded
- `streaming.rs`: `worker mutex poisoned` — mutex poison = hard crash
- Test code `unreachable!()` in `main.rs` (lines 3502, 4236) — test-only,
  acceptable
  or malformed files.
- Keep `.expect()` only where the failure is a programmer error
  (e.g., corrupted in-memory data structures, impossible enum variants
  that would indicate a bug in a different part of the codebase).
- Remove dead code or add `#[allow(dead_code)]` justification comments.

### 6.28 README.md polish for open-source audience

**Status:** [x] done

- Added license badge (MIT/Apache 2.0) + `License` section
- Added `Contributing` section referencing CONTRIBUTING.md
- Added `Security` section referencing SECURITY.md
- Updated Rust badge to show `MSRV` instead of hardcoded version
- Added OpenSSF Scorecard badge
- Added early-development warning banner
- Trimmed the "Known issues" list to concise bullet points
- Future: a screenshot/GIF of the desktop player would still be
  welcome but is not blocking

### 6.29 Define MSRV policy and simplify rust-toolchain.toml

**Status:** [x] done

- `rust-toolchain.toml` simplified to just the `[toolchain]` table
  (long rationale moved off; MSRV is documented in README badge)
- CI pin changed from `dtolnay/rust-toolchain@1.97.0` to
  `dtolnay/rust-toolchain@master` (auto-reads `rust-toolchain.toml`)
- `rust-version = "1.97.0"` added to all 5 workspace crate
  `Cargo.toml` files (zmbc-core, zmbc-encoder, zmbc-player,
  zmbc-server, zmbc-inspect)

### 6.5 Explore multiple audio tracks — usage?

**Status:** [x] moot — single-audio is a deliberate design constraint
(R.8 lockstep A/V math). Lifting it would require rearchitecting the
GOP audio layout.

### 6.6 Explore metadata tags

**Status:** [ ] open

Decide whether a small tags block (title, author, capture date) is worth 
the extra bytes. Storage is zstd json before footer.

### 6.7 Store the number of the keyframe to use as screenshot.

**Status:** [ ] open

### 6.9 YouTube-like video index / player (separate crate)
Create a new crate/package `zmbc-web-player` (or similar) that provides a
browse-and-watch web experience around `.zmbc` captures. A landing page
lists available captures as cards (thumbnail, title, runtime, pixel
format), clicking a card opens the player, and the URL carries the
selected file so shares/deep-links work. The existing minimal player is
renamed to `zmbc-web-player-simple` (see §6.8); the new player is a
separate crate that may reuse the simple player's decoder components. Main
new work: manifest format (e.g., a JSON index of `.zmbc` assets),
thumbnail extraction/generation, routing, and a richer UI. Could be hosted
on Cloudflare Pages with the asset manifest pointing at R2-hosted `.zmbc`
files.

**Status:** [x] scaffold created — `zmbc-web-player/` Vite + TypeScript shell
with `manifest.json`-driven browse grid, hash-router, deep-linkable
`#/watch?url=...` URLs, and a watch view reusing the decoder/renderer from
`zmbc-web-player-simple`. Remaining: real thumbnails, streaming/range-request
adoption, and Cloudflare Pages deployment.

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

### 6.31 Add memory estimation to encoding report

**Status:** [ ] open — Priority: Low — Nice-to-have. **Depends on §6.34 + §6.35** for accurate per-GOP memory estimation when those flags are set; falls back to header-only estimate for v1 files.

The `pack --report` output currently shows file-space breakdown
(container/video/audio bytes + %) but does not estimate the memory
needed to decode and play the file. A user considering a file for
browser playback on a low-end device or embedded system needs to
know whether the decoder will fit in available RAM.

**Action:**
- Estimate the peak memory usage for decompression + playback based
  on the file's header parameters and GOP structure.
- For v1 files (no bits 2/3/4 set): single estimate from header.
- For v2+ files (any of bits 2/3/4 set): piecewise max-over-GOPs,
  consuming per-GOP fields emitted by §6.34 (`gop_width`,
  `gop_height`, `gop_par`) and §6.35 (`gop_framerate_*`,
  `gop_audio_*`).

**Components to account for:**

| Component | Formula | Notes |
|---|---|---|
| **Decoder state** | `ZmbzDecoder` struct size + internal scratch buffers | Small (~few KB); can derive from the pixel-format / dimensions. |
| **Keyframe decompress buffer** | `max(keyframe_decompressed)` across GOPs | Explicit field in the GOP lead-in. |
| **GOP video payload** | max `gop_video_compressed` across all GOPs | Compressed stream held in memory during decode. |
| **Decoded frame RGBA** | `max(gop_w × gop_h × 4)` across GOPs, OR `header.w × header.h × 4` for v1 | One full-resolution frame in the front buffer (always resident). |
| **GOP cache front** | `max(gop_w × gop_h × 4 × gop_frame_count)` across GOPs | The front buffer caches one GOP's worth of decoded RGBA frames for O(1) advance. K = `keyframe_interval` or actual max frame_count across GOPs. |
| **GOP cache back** | same as front | Back buffer for double-buffered background decode. Only allocated when a background decode is in flight. |
| **Audio ring buffer** | per-GOP `gop_audio_sample_rate × gop_audio_channels × gop_audio_bits_per_sample / 8 × 10` (10 s cap), max across GOPs | Bounded by `cpal`'s negotiated output rate. For v1: single value from header. |
| **Footer index** | `num_gops × 4` bytes | Small; loaded eagerly by the seekable reader. |

**Output format (add to the report's summary section):**

```
Estimated peak decode memory:
  Per GOP (max-over-GOPs):
    Frame RGBA:          N.N MiB  (gop_w × gop_h × 4)
    GOP cache front:     N.N MiB  (gop_w × gop_h × 4 × gop_frame_count)
    GOP cache back:      N.N MiB  (same, if double-buffer enabled)
    Audio ring buffer:   N.N MiB  (gop_sr × gop_ch × bps × 10s)
    Decoder scratch:     N.N MiB  (keyframe buffer + intermediate)
    ─────────────────────────────
    Worst-GOP total:     N.N MiB  (at gop_idx=N, driver={gop_w×h | gop_frame_count | gop_audio_sr})
  Footer index:          N.N MiB  (num_gops × 4)
  Wasm binary overhead:  ~1-2 MiB (note only, for web player)
  ─────────────────────────────
  Peak:                  N.N MiB
```

For v1 files, replace "Per GOP (max-over-GOPs):" with a single "(v1 uniform — header × keyframe_interval):" line so the format stays valid across both file kinds.

**Implementation notes:**
- The encoder already has access to `keyframe_interval`, GOP counts,
  and all header fields at report-generation time.
- The GOP cache front/back sizes depend on whether the player's
  double-buffer prefetch is enabled. The report should note both
  scenarios (with and without background decode).
- For the web player, the Wasm heap must hold the WASM binary itself
  (~1–2 MiB for `zmbc-core` compiled to wasm) plus the decoder
  state. This is harder to estimate statically and may warrant a
  separate note.- §3.3's existing e2e fixtures with VFR rows at 5012/100 fps
  exercise the read path's per-GOP framerate (i.e. validate that
  `gop_pcm_offsets` resolves to a closed-form under a uniform
  capture). An explicit unit test on `report::build_memory_estimate`
  pins the per-GOP max-over-GOPs selection (the worst-GOP choice
  is stable across `kfi_override` permutations and §3.3's 13
  fixture rows).

**Cross-references:** §6.34 (per-GOP dimensions required for accurate GOP-cache-front term) · §6.35 (per-GOP framerate + audio params required for accurate audio-ring + GOP-cache terms) · §6.33 (decoder-side memory formula in §4.1 ARCHITECTURE.md should agree with encoder-side report) · §4.1 (peak-decoding-memory formula in ARCHITECTURE.md updates piecewise-max).

### 6.32 Produce one-file videos from multi-file captures (`--concat`)

**Status:** [ ] open — Priority: Medium — **Project goal** (stated in
README, SPEC §1, ARCHITECTURE §1)

Some captures span multiple files (e.g., a multi-part demo recorded
across several `.avi` segments, or a CD-ROM era game split across
discs). The current pipeline treats each file as an independent
`.zmbc` archive — there's no concept of "these three files are
one logical video."

**Committed direction: approach A — encode-time concatenation.**
An earlier revision of this entry recommended approach B (playlist
manifest) because concatenation was blocked on all frames sharing
the header-global `width`/`height`. That blocker was removed by
**§6.34 per-GOP dimensions** (commit `9a772b2`): each GOPBlock now
carries its own `gop_width`/`gop_height`/`gop_par`, so N inputs of
differing resolution can legally coexist in one file. Encode-time
concat solves the problem at the root — one `.zmbc` per logical
video — for every player (desktop, wasm, web) with **zero playback
changes**: no cross-file gapless prefetch, no service-worker
preloading, no playlist chaining.

**Design:**

- CLI: `zmbc-encoder pack --concat a.avi b.avi c.avi -o out.zmbc`
  (or equivalently a repeatable `--from-video`). Inputs are decoded
  and fed sequentially into one GOP stream.
- Each input starts a **new GOP with a forced keyframe** — already
  mandatory at resolution-switch points per §6.34, and it makes
  segment joins seekable for free.
- The footer index and whole-stream CRC-32C are computed over the
  concatenated stream exactly as today; nothing in the wire format
  changes.
- Audio continuity is inherent: the per-GOP FLAC/Opus stream is
  self-contained, so a join at a GOP boundary is gapless, and the
  header's exact rational framerate keeps frame timing drift-free
  across segments.

**Hard validation (fail fast, no silent coercion):** framerate and
audio parameters remain **header-global**, so the encoder MUST probe
every input up front and reject the batch on any mismatch, naming
the offending file and parameter:

- Framerate: exact rational match on `num/den` — NOT float-equal
  (`5012/100` ≠ `50/1`).
- Audio: codec, sample rate, channel count, bit depth must all match.
- Pixel format must match (it is header-global too).

Resampling / format-normalizing mismatched inputs is an explicit
**non-goal for the first cut** — the ffmpeg ingest stage makes it a
possible follow-up if real captures need it.

**Documented alternatives — not planned unless concrete demand:**

- **B. Playlist manifest for the web player** — extend
  `manifest.json` with a `"sequence"` key of ordered `.zmbc` URLs.
  Now positioned as a curation/gallery feature (§6.9 territory),
  not a continuity mechanism.
- **C. Container-level chaining** — a footer pointer to the next
  file's path/URL. Rejected for now: embedded paths/URLs go stale,
  add a parser attack surface, and external playlists (B) cover the
  same need at the right layer.

**Cross-references:** §6.34 (per-GOP dimensions — the format change
that unblocked this; landed `9a772b2`) · §5 (Cloudflare deployment —
playlist manifests, if ever needed, are static JSON served alongside
`.zmbc` files) · §6.9 (web player browse-and-watch — where a
sequence/playlist UI would live) · §6.11 (web player code dedup —
any playlist feature belongs in the shared decoder, not duplicated).

### 6.33 Audit streaming decode path: verify frame-by-frame, not bulk-GOP decompress into memory

**Status:** [~] open — Priority: High — Audio fix landed; video audit + wasm + cache remain

The current player (both desktop `zmbc-player/` and wasm
`zmbc-server/`) reads one `ContainerBlock` at a time and decodes its
video payload through the `ZmbzDecoder`.  The GOP-atomic spec (O.9b)
stores one continuous zlib/zstd-compressed video payload per GOP —
the decoder MUST decompress the entire GOP into memory before it can
walk the K per-frame inner chunks.  This means peak memory is bounded
by the largest GOP, not by a single frame.

**What's been fixed (2026-07-16):**
- Audio double-allocation in `new_flac` and `new_opus`: `to_vec()`
  clones replaced with `Vec::split_off()` reverse-extraction.
  Peak memory halved (~2× → ~1× GOP PCM).

**What remains:**

**What to audit:**

| Area | File(s) | Check |
|---|---|---|
| **Video decode** | `zmbc-core/src/decode.rs` (`decode_gop_atomic`) | Confirm the decompressed GOP body is walked frame-by-frame inside `decode_gop_atomic` — each frame's RGBA is produced from the same shared `prev_frame` buffer and the caller picks which frame to cache. No duplicate `Vec<u8>` for every frame in the GOP simultaneously. |
| **Audio decode (FLAC)** | `zmbc-player/src/audio.rs` (`new_flac`) | ✅ **Fixed** — `new_flac` no longer uses `to_vec()` per-frame clones. Instead, per-frame offsets are pre-computed and frames are extracted in reverse order via `Vec::split_off(start)` (O(1) pointer move per frame, no copy). Frame 0 uses `std::mem::take` for a zero-cost swap. Peak memory during GOP audio init drops from ~2× GOP PCM (full buffer + K per-frame copies) to ~1× GOP PCM (the full buffer shrinks as frames are split off). Verbose logging preserved. |
| **Audio decode (Opus)** | `zmbc-player/src/audio.rs` (`new_opus`) | ✅ **Fixed** — same `split_off`-based extraction as FLAC. Per-frame start offsets pre-computed, frames extracted in reverse via `Vec::split_off(start)`, frame 0 via `std::mem::take`. `end_samples` computation removed entirely (split_off naturally terminates at the next frame boundary). Peak memory drops from ~2× to ~1× GOP PCM. |
| **Audio decode (PCM)** | `zmbc-player/src/audio.rs` (`new_pcm`) | PCM payloads are already per-frame (or per-GOP but uncompressed) — the code already walks payload slices directly without building a second full-GOP buffer. This path is fine. |
| **GOP cache** | `zmbc-player/src/cache.rs` | The cache stores `K × width × height × 4` bytes of RGBA frames per GOP (double-buffered: front + back). This is bounded by the largest GOP size × frame size. For 500-frame GOPs at 640×400 this is ~500 MB for the cache alone — confirm this is acceptable and documented. |
| **Wasm decoder** | `zmbc-server/src/lib.rs` (`ZmbcWasmDecoder`) | The wasm decoder runs in a browser with a limited heap (typically 128–256 MiB). Verify that the streaming decode path doesn't hold multiple GOPs in memory simultaneously; each `decode_gop` request should produce one frame at a time and release the decompressed GOP body before the next request. |
| **Seekable reader** | `zmbc-core/src/seekable.rs` | `read_gop_block` reads one GOP at a time — the reader does not cache previous GOPs. Verify the `gop_stats()` method (which scans all GOP lead-ins eagerly) doesn't hold all lead-in data past its use. |

**Specific risks identified:**

1. **Audio double-allocation** — ✅ **Resolved.**  `new_flac` and `new_opus`
   now use `Vec::split_off()` instead of `to_vec()` for per-frame
   extraction.  For a 500-frame GOP at 48 kHz stereo (960 samples/frame),
   peak memory dropped from ~3.8 MiB (GOP buffer + K per-frame copies) to
   ~1.9 MiB (GOP buffer only, which shrinks as frames are split off).
   The `split_off` pattern processes frames in reverse order (K−1 down to
   0) so each call only moves the current tail; total cost is O(N) one
   move per sample across all frames.  Frame 0 uses `std::mem::take` for
   a zero-cost pointer swap.  Verbose logging in `new_flac` is preserved
   (still computes `start`/`end` for the `eprintln!` before extraction).

2. **GOP cache for ultra-long GOPs** — `K=500` at 640×400×4 = ~512 MiB
   for the front buffer alone.  This is the elephant in the room for
   high-resolution captures.  Confirm the cache correctly evicts old
   GOPs and that the double-buffer (front + back) doesn't silently
   allocate twice this amount.

3. **Wasm heap pressure** — the wasm decoder relies on the browser's
   `WebAssembly.Memory` which grows in 64 KiB pages.  A single
   500-frame GOP at 640×400 might need ~512 MiB for the frame cache
   alone, plus the decompressed GOP body (~few MiB for video, ~few
   MiB for audio).  This may exceed typical wasm heap limits.

**Acceptance criteria:**
- [x] ~~Verify that no code path allocates a full-GOP buffer AND
  per-frame copies simultaneously for longer than the decode of
  a single GOP~~ — Audio path fixed (FLAC + Opus now use `split_off`;
  PCM was already fine). Video decode path (`decode_gop_atomic`) was
  already frame-by-frame — each frame's RGBA is produced from the
  shared `prev_frame` buffer and the caller picks which frame to cache.
  No remaining double-allocation in the decode path.
- [x] Document the peak memory formula in `docs/ARCHITECTURE.md`
  or `docs/FORMAT.md` so users can estimate memory needs from
  header fields. — Added to `docs/ARCHITECTURE.md` §4.1 (per-goal
  of the 2026-07-14 audit).
- [ ] Add a memory-budget assertion (optional, gated behind a
  feature flag or `debug_assertions`) that warns when a GOP's
  decoded size exceeds a configurable threshold.
- [ ] Test with a deliberately large GOP (e.g. K=1000 at
  640×400) and confirm no OOM on a machine with 2 GiB RAM.

**Cross-references:** §6.31 (memory estimation for encoding reports —
complementary: the report estimates from the encoder side; this audit
verifies the decoder side) · §6.19 (ffmpeg-backed general player —
would need the same audit for its decode path) · §6.26 (wasm decoder
refactor — the wasm path is the most memory-constrained target).

### 6.34 Per-GOP resolution changes: support DOSBox captures with mid-stream mode switches

**Status:** [ ] open — Priority: High — Container-breaking format change

DOSBox captures (and some real-hardware recordings) switch video modes
mid-stream — e.g. a demo starts in 320×200 Mode 13h for the intro,
switches to 640×480 VGA for a 3D sequence, then back to 320×200 for
the credits.  Today the `.zmbc` container stores exactly one `width`
and `height` in the 40-byte header, so these captures must either be
cropped/padded to a single resolution (losing pixels) or split across
multiple files (losing the continuous-playback experience).

**Design — per-GOP dimensions with container-level maxima:**

| Field | Location | Size | Purpose |
|---|---|---|---|
| `max_width` | Header (replaces `width`) | `u16 LE` | Viewport width — all GOPs are scaled to fit this canvas. |
| `max_height` | Header (replaces `height`) | `u16 LE` | Viewport height. |
| `gop_width` | GOP lead-in (new field) | `u16 LE` | Actual width of THIS GOP's frames. ≤ `max_width`. |
| `gop_height` | GOP lead-in (new field) | `u16 LE` | Actual height of THIS GOP's frames. ≤ `max_height`. |
| `gop_par` | GOP lead-in (new field) | `u8` | Pixel aspect ratio for THIS GOP (same encoding as the header's `par` byte). `0` = square (1:1), `1` = 4:3, `2` = 16:9, `3` = 16:10, `4` = 5:4, `5` = 3:2, `6` = 2:1, `7` = 1:2. `255` = inherit from header. |

**Rationale:**
- The container header advertises the **largest** resolution across all
  GOPs.  The player allocates one viewport / texture at `max_width ×
  max_height` and reuses it for the entire file — no reallocation on
  mode switches.
- Each GOP declares its **actual** dimensions and **pixel aspect ratio**.
  A 320×200 GOP inside a 640×480 container is decoded at 320×200 and
  then **nearest-neighbor stretched** to fill the 640×480 viewport
  (centered, no interpolation — pixel-preservation is the whole point).
  The per-GOP PAR tells the player how to scale non-square pixels —
  e.g. a 320×200 Mode 13h GOP has square pixels (PAR 0), but a
  720×400 text-mode GOP uses 4:3 PAR to compensate for the 80×25
  character-cell grid.
- The GOP lead-in grows by 5 bytes (27 → 32 bytes) for `gop_width` +
  `gop_height` + `gop_par`.  No existing reserved space — this is a
  genuine layout extension.  The footer index and trailer are unaffected.
- **Backward compatibility:** a v1 decoder that doesn't know about
  per-GOP dimensions would read `max_width`/`max_height` from the header
  and decode every frame at that size — producing garbage for the
  smaller GOPs (wrong stride, misaligned pixels).  This MUST be a
  **Version 2** bump or a new `HeaderFlags` bit so old decoders
  hard-reject the file rather than silently corrupting playback.

**Encoder changes:**
- Accept **multiple input files** on the command line (e.g.
  `zmbc-encoder pack --from-video part1.avi part2.avi part3.avi -o demo.zmbc`).
  Each input corresponds to one resolution; the encoder concatenates
  them into a single `.zmbc` with per-GOP dimensions.
- Auto-detect `max_width` / `max_height` as the maximum across all inputs.
- For single-input encodes (the common case), `gop_width == max_width`
  and `gop_height == max_height` for every GOP — zero overhead, same
  behaviour as today.
- GOP boundaries at resolution-switch points are **mandatory** (a new
  resolution always starts a new GOP, since a GOP's frames must share
  the same dimensions).  This may force a keyframe at the switch point
  even if the normal keyframe interval hasn't elapsed.

**Player changes:**
- On header read: allocate the viewport / texture at `max_width ×
  max_height`.
- On each GOP: read `gop_width` / `gop_height` / `gop_par` from the
  lead-in.  Decode frames at the GOP's native resolution, then blit
  (nearest-neighbor stretch) into the viewport using the GOP's PAR.
  Frames from a GOP smaller than `max_width × max_height` are centered;
  the background is black (or the previous frame's pixels, depending
  on preference).  When `gop_par == 255`, fall back to the header's
  `par` byte (so single-resolution files don't pay the per-GOP byte).
- The GOP cache (`zmbc-player/src/cache.rs`) must key on
  `(gop_width, gop_height)` in addition to the GOP index — a 320×200
  GOP's decoded RGBA frames are 320×200×4 bytes, not 640×480×4.  The
  cache capacity tracking must use per-GOP byte sizes, not a uniform
  `max_width × max_height × 4 × K` multiplier.
- `seek_to()` and `retreat()` currently create the decoder once at the
  keyframe block's dimensions and walk forward across potentially
  multiple GOPs. In a multi-resolution file this would produce garbled
  output when the walk crosses a dimension change — the decoder must
  be recreated at each GOP boundary encountered during the forward
  decode walk.
- The scrubber / frame counter / OSD continue to work unchanged —
  they index frames, not pixels.

**Wasm / web player changes:**
- The WebGL texture is allocated once at `max_width × max_height`.
  GOPs smaller than the max are uploaded as a sub-texture (gl.texSubImage2D)
  at the appropriate offset.
- The wasm decoder (`zmbc-server`) must expose `gop_width` /
  `gop_height` / `gop_par` to the JavaScript layer so the renderer
  knows the upload dimensions and aspect ratio.

**Format versioning:**
- This is a **container-breaking** change — old decoders cannot parse
  per-GOP dimensions.  Bump the header version byte to `Version 2` OR
  adda new `HeaderFlags::PER_GOP_DIMENSIONS` bit (bit 2, currently reserved; bit 0 is `FLAG_FOOTER_INDEX_PRESENT`, bit 1 is `FLAG_METADATA_PRESENT` per `zmbc-core/src/header.rs` lines 247-280).  The flag approach is preferred: a v1 decoder sees the
  unknown flag bit and hard-rejects per `docs/FORMAT.md` §Spec Notes E2
  (reserved bits are not forward-compatible), which is the correct
  behaviour — better a clean error than silently corrupted playback.
- The on-disk magic (`b"ZMBC"`) stays unchanged.

**Open design questions:**

- **Per-GOP pixel format?** DOSBox captures switch not just resolution
  but pixel format — Mode 13h is pal8 (256-color palette) while VGA
  modes are direct-color (RGB555/RGB888).  If `pixel_format` stays in
  the header, a 320×200 pal8 → 640×480 RGB555 switch forces the entire
  container to be one format, requiring either palette-remapping of the
  8-bit frames or lossy conversion of the direct-color frames.  The
  cleanest solution is to make `pixel_format` per-GOP alongside
  `gop_width`/`gop_height`/`gop_par`, but this adds another byte to the
  lead-in and complicates the decoder's RGBA output pipeline (which
  currently assumes a uniform pixel format for the whole file).  Start
  with uniform `pixel_format` and document the limitation; add per-GOP
  `pixel_format` in a follow-up if real captures demand it.
- **Audio at resolution-switch boundaries.** If two input files have
  different audio sample rates or channel counts, the single
  `audio_sample_rate` / `audio_channels` in the header can't represent
  both.  The encoder should resample all inputs to a common rate
  (the maximum across inputs, or 48000 Hz as a fixed target) so the
  output has uniform audio parameters.  Per-GOP audio params would be
  a larger format change (affects R.8 floor math, the decoder's cpal
  stream setup, and the wasm decoder's audio path) — defer until a
  real capture requires it.

**Memory impact:**
- The viewport is allocated at `max_width × max_height` regardless of
  the current GOP's actual size.  For a capture that is 90% 320×200
  with one 640×480 section, the player pays 640×480×4 = ~1.2 MiB for
  the viewport instead of ~0.25 MiB — acceptable.
- **Non-integer scaling caveat:** nearest-neighbor stretch from (e.g.)
  320×200 → 640×480 gives 2× horizontal but 2.4× vertical — pixel rows
  will be uneven (alternating 2- and 3-pixel-tall rows).  For DOS captures
  where the same content was originally displayed with non-square PAR on
  a CRT, this is visually correct (it reproduces the original pixel
  aspect ratio).  For pixel-perfect archival, the player should also
  support a **letterboxed** mode where small GOPs are displayed at 1:1
  pixel size centered in the viewport without stretching.
- The GOP cache benefit: 320×200 GOPs use ~0.25 MiB × K per cache slot
  instead of ~1.2 MiB × K.  The cache can hold more frames from the
  low-res sections, improving scrubber responsiveness where it matters
  most (the majority of the capture).
- See §4.1 of ARCHITECTURE.md for the peak memory formula; per-GOP
  dimensions change the frame-RGBA term from `max_width × max_height × 4`
  (always) to `max_width × max_height × 4` (viewport) + per-GOP decode
  buffer at `gop_width × gop_height × bppb` (transient, dropped after
  decode).

**Cross-references:** §6.32 (one-file videos from multi-file captures
— the design discussion that motivated this entry; per-GOP dimensions
in turn unblocked its `--concat` direction) · §6.33
(streaming-memory audit — per-GOP dimensions affect the cache size
calculation) · `docs/FORMAT.md` (GOP lead-in layout — the new fields
must be added to the byte-level spec) · `docs/ARCHITECTURE.md` §4
(container layout at the architecture level — the Mermaid diagram
must be updated).

---

### 6.35 Per-GOP framerate + audio params: support VFR + writer-side uniformity auditing

**Status:** [ ] open — Priority: High — Container-breaking format change. **Companion to §6.34 (per-GOP dimensions).** Required prereq for accurate §6.31 (memory estimation) and §3.3 piecewise-floor audio PCM verification.

A v1 `.zmbc` header holds `framerate`, `audio_codec`, `audio_channels`,
`audio_sample_rate`, `audio_bits_per_sample` once for the whole file.
R.8 lockstep audio math (`cumulative_samples(n+1) − cumulative_samples(n)`)
is derived from header-level fields, so a VFR capture silently
mis-attributes audio frames to video frames — every per-frame PCM
boundary loses precision. Mixed-input stitching (§6.32 `--concat` path)
needs per-GOP audio params as an audit field to verify the writer's
resample-to-common-rate contract; without them, a writer bug that lets
a non-conforming GOP slip through is invisible to `verify`.

**Wire format change — extended GOP lead-in:**

The 27-byte GOP lead-in extends via §6.34's 5-byte dimensions block
(when `PER_GOP_DIMENSIONS` is set) and a 15-byte §6.35 block (when
`PER_GOP_FRAMERATE` or `PER_GOP_AUDIO` is set). No sentinels — every
field carries a real value, allowing uniform files to repeat the
header's value verbatim across every GOP.

| Field | Location | Size | Notes |
|---|---|---|---|
| `gop_framerate_num` | GOP lead-in (§6.35 block) | u32 LE | Per-GOP framerate numerator. Uniform: copy of `header.framerate.num`. |
| `gop_framerate_den` | GOP lead-in (§6.35 block) | u32 LE | Per-GOP framerate denominator. Uniform: copy of `header.framerate.den`. |
| `gop_audio_codec` | GOP lead-in (§6.35 block) | u8 | Per-GOP `AudioCodec` enum. Uniform: copy of `header.audio_codec`. |
| `gop_audio_channels` | GOP lead-in (§6.35 block) | u8 | Per-GOP channel count. Uniform: copy of `header.audio_channels`. |
| `gop_audio_sample_rate` | GOP lead-in (§6.35 block) | u32 LE | Per-GOP sample rate (Hz). Uniform: copy of `header.audio_sample_rate`. |
| `gop_audio_bits_per_sample` | GOP lead-in (§6.35 block) | u8 | Per-GOP bit depth (8/16/24/32). Uniform: copy of `header.audio_bits_per_sample`. |

**HeaderFlags bit assignments** (verified against `zmbc-core/src/header.rs` line 247-280):

| Bit | Constant | Status |
|---|---|---|
| 0 | `FLAG_FOOTER_INDEX_PRESENT` (`0x01`) | taken |
| 1 | `FLAG_METADATA_PRESENT` (`0x02`) | taken |
| 2 | `FLAG_PER_GOP_DIMENSIONS` (`0x04`) | **new — §6.34** (corrects §6.34's stale "bit 1" claim; bit 1 is `FLAG_METADATA_PRESENT`). Module-level `pub const u8 = 0x04` in `zmbc-core/src/header.rs` beside the existing `FLAG_FOOTER_INDEX_PRESENT` / `FLAG_METADATA_PRESENT`. The `HeaderFlags` struct gains a `PER_GOP_DIMENSIONS: Self` instance const (mirroring the existing `FOOTER_PRESENT` / `METADATA_PRESENT` style — the `_PRESENT` suffix lives on the module-level `FLAG_*` constant, NOT duplicated on the struct const) plus `has_per_gop_dimensions` / `with_per_gop_dimensions` helpers. |
| 3 | `FLAG_PER_GOP_FRAMERATE` (`0x08`) | **new — §6.35**. Same naming pattern: module `pub const FLAG_PER_GOP_FRAMERATE: u8 = 0x08`; `HeaderFlags::PER_GOP_FRAMERATE` instance const + `has_per_gop_framerate` / `with_per_gop_framerate` helpers (matches the existing `has_footer_index` / `with_footer_index` style — verb-then-noun). |
| 4 | `FLAG_PER_GOP_AUDIO` (`0x10`) | **new — §6.35**. Same naming pattern: module `pub const FLAG_PER_GOP_AUDIO: u8 = 0x10`; `HeaderFlags::PER_GOP_AUDIO` instance const + `has_per_gop_audio` / `with_per_gop_audio` helpers. |
| 5-7 | — | reserved for future |

> **Bit-3 disambiguation (§6.15 vs §6.35):** §6.15's `INNER_FLAG_SKIP_FRAME`
> (`0x08`) lives in the **decompressed inner-ZMBV chunk header byte**
> (per-delta-frame; `pub const` in `zmbc-core/src/decode.rs:INNER_FLAG_SKIP_FRAME`),
> *distinct* from §6.35's `FLAG_PER_GOP_FRAMERATE` (`0x08`) which lives in
> the **outer `.zmbc` header flag byte** (`zmbc-core/src/header.rs`). Both
> share the `0x08` value but occupy different positions in the wire format
> — no collision.

**Lead-in byte sizes (interpretation (A)):**

| Active flags | Lead-in bytes |
|---|---|
| v1 — none of bits 2/3/4 | 27 |
| §6.34 only (bit 2) | 32 |
| §6.35 only (bit 3 or bit 4) | 42 |
| §6.34 + §6.35 (any combination) | 47 |

**Interpretation (A) lock-in:** When ANY of bits 3/4 is set, the FULL
15-byte §6.35 block is emitted on every GOP — bits 3 and 4 do not
individually gate sub-blocks. The bits are advisory metadata about
writer capability (verified by `verify`); the layout is uniform
whenever §6.35 is active. This matches interpretation (A) of the
user's design choice ("always-present, no sentinels, real values") at
the §6.35-block level. §6.34 retains its own bit-conditional 5-byte
block separately.

**R.8 lockstep A/V math migration:**

`SeekableZmbcReader::gop_pcm_offsets: Vec<u64>` materialised during
the existing eager `gop_stats()` scan (§6.33, audio split_off fixed
2026-07):

```
gop_pcm_offsets[0] = 0
gop_pcm_offsets[i+1] = gop_pcm_offsets[i]
    + (gop[i].frame_count × gop[i].sample_rate × gop[i].den) / gop[i].num
```

`cumulative_samples(n)`: binary-search `gop_pcm_offsets` (log₂ num_gops)
for GOP i, then within-GOP linear:

```
cumulative_samples(n) = gop_pcm_offsets[i]
    + ((n - frame_idx_of_gop_i_start + 1)
       × gop[i].sample_rate × gop[i].den) / gop[i].num
```

Cost: 8 bytes per GOP × num_gops (≤ 5 KiB on a 600-GOP capture).
Re-uses §6.33's `gop_stats()` scan path; no double-parse.
§3.3 audio-PCM-bit-exact tests (`4af90c9`) already pin the closed-form
path; new tests pin piecewise behaviour under VFR rows.

**`verify` subcommand invariant (audit, default-on):**

```
For each GOP:
  if bit 3 (FRAMERATE) unset AND any GOP's framerate differs from header:
    WARN: "Per-GOP framerate present without flag"
  if bit 4 (AUDIO) unset AND any GOP's audio differs from header:
    WARN: "Per-GOP audio present without flag"
For each GOP (bit-set or not):
  audit per-GOP audio fields for equality against header
  mismatch → WARN
```

Mismatches are batched per-file: **one summary `eprintln!`
line** always, plus a per-GOP `details` table printed **only when
`verify --verbose` is set** — keeps a 1000-GOP capture's CI log
readable. Exit code `1` on any mismatch (audit failure; matches
`scripts/zmbc-encode.sh verify --dir`'s exit-0-on-pass +
exit-1-on-any-fail semantic — POSIX reserves `2` for shell misuse
which is not what's intended here). Default-on since the writer is
contract-bound by the resample-to-common-rate rule.

**Encoder-side contract:**

The ffmpeg pipe in `zmbc-encoder/src/audio.rs` (or `streaming.rs`
`run_encode_from_video`) resamples all input audio to a single common
rate before any GOP is written. Per-GOP audio fields are emitted as
verbatim copies of `header.audio_*` on every GOP. VFR inputs (e.g.
ffmpeg `-vf fps=N` per-segment) pass through verbatim per GOP;
`header.framerate` is the first GOP's value (writer-side convention).

**Cross-references:** §3.3 (e2e fixtures must exercise bit 3 VFR +
bit 4 audit + uniform + mixed combinations) · §6.34 (per-GOP
dimensions — shared bit pattern, conditional 5-byte block) · §6.32
(one-file videos via `--concat` — audit invariant applies across
stitched inputs) · §6.33 (streaming-memory audit — `gop_pcm_offsets` reuses
`gop_stats()` scan) · §4.1 / ARCHITECTURE.md (peak-decoding-memory
formula becomes piecewise-max over GOPs) · docs/FORMAT.md GOP Block
Layout (lead-in sizes 27/32/42/47) · `knowledge.md` (per-GOP
timing/audio contract) · zmbc-core/src/header.rs `HeaderFlags` enum
(lines 247-280) · zmbc-core/src/seekable.rs `gop_stats` (precompute
hook) · zmbc-core/src/decode.rs `cumulative_samples` (rewrite to
piecewise).

**Doc-sync required in the §6.35 step-1 `docs:` commit:**
- `docs/ARCHITECTURE.md` §4.1 peak-decoding-memory formula updates
  from closed-form `header × K` to piecewise-max over GOPs;
- `docs/FORMAT.md` GOP Block Layout table grows to show the
  per-flag-combination lead-in sizes (27/32/42/47 bytes);
- `docs/FORMAT.md` Spec Notes grows to describe bits 2/3/4 (DIMS /
  TIME / AUDIO) in the `HeaderFlags` byte;
- These land in `scripts/check-doc-drift.sh` as **new** drift-check
  entries; the 42 existing v1 checks remain untouched and no v1
  entry is removed. v2 constants are added on top of the v1 set.
  The v2 constants guard the wire-format against silent regressions
  in the per-flag lead-in size math:
  `GOP_LEAD_IN_BASE = 27` (no per-GOP bits set),
  `GOP_LEAD_IN_WITH_DIMS = 32` (§6.34 only — adds 5-byte block),
  `GOP_LEAD_IN_WITH_FR_OR_AUDIO = 42` (§6.35 only — adds 15-byte
  block; `WITH_TIME` and `WITH_AUDIO` reduce to the SAME byte count
  because both append the full 15-byte §6.35 block under
  interpretation (A) and never individually gate sub-blocks),
  `GOP_LEAD_IN_FULL = 47` (§6.34 + §6.35).
  **Each constant is the TOTAL lead-in bytes for ONE flag
  combination; they are NOT additive** — adding `WITH_DIMS` (32)
  and `WITH_FR_OR_AUDIO` (42) does not give `FULL` (47); the
  47-byte total is a distinct field-layout counted separately
  (`27 + 5 + 15` literally).
- `knowledge.md` updates the per-GOP timing/audio contract line
  to point at `/docs/ROADMAP.md#635`.

#### Optimisation V1 — `SETTINGS_INHERIT_PREV` per-GOP flag for carry-forward from previous GOP

**Design rationale.** A uniform file (e.g. 320×200 / 50 fps /
48 kHz stereo FLAC) currently repeats the per-GOP fields verbatim
across thousands of GOPs. A single flag-bit in the GOP lead-in's
flags byte lets a GOP indicate "use the previous GOP's resolved
per-GOP fields", saving on-disk block bytes for homogeneous streams
without changing the reader's effective model. Note: this is an
**OPTIMISATION** on top of interpretation A — the *effective*
per-GOP state is unchanged (a reader that ignores the flag sees
identical values either way); only the on-disk bytecode
representation is shorter when the flag is set.

**Bit assignment.** **Bit 1 (`0x02`)** of the GOP lead-in's existing
flags byte at offset `0x00`. The GOP lead-in flags byte currently
uses bit 0 (`FRAME_FLAG_KEYFRAME = 0x01`) and bit 2
(`FRAME_FLAG_GOP_BLOCK = 0x04`); bits 1, 3, 4, 5, 6, 7 are all free
today, and **bit 1 is the lowest free bit** — chosen over bit 5
(an earlier-drafted candidate) to follow the "lowest-free-bit-first"
convention used by §6.34 / §6.35. Bit 1 lives on a *different byte*
than §6.15's `INNER_FLAG_SKIP_FRAME = 0x08` (which sits on the
inner-ZMBV per-delta-frame chunk header byte at
[`zmbc-core/src/decode.rs`](../zmbc-core/src/decode.rs), where it
also occupies bit 3 of *that* byte — the same numeric bit, a
different byte, no conflict); and must NOT be confused with §6.15's
inner-chunk bit 1 (`HAS_PALETTE = 0x02` — the 768-byte palette patch
flag for 8-bit content).

**Inheritance semantics.** When `SETTINGS_INHERIT_PREV` (bit 1,
`0x02`) is set on GOP `i`, the reader treats GOP `i`'s effective
per-GOP fields (whichever sub-blocks §6.34 / §6.35 opt in to) as
byte-identical to GOP `i - 1`'s resolved values. When clear, the
reader parses the per-GOP fields normally. **Forced clear on GOP 0**
(no previous GOP to inherit from — readers reject S_I_P SET on GOP 0
with [`ZmbzError::GopTruncatedLeadIn`] extended or a new variant
`ZmbzError::GopInheritPrevOnFirstGop`).

**Distinction from `gop_par = 0xFF` sentinel.** The *existing*
`gop_par = 0xFF` sentinel in §6.34 means "this *individual* `gop_par`
field inherits from the **header**"; `SETTINGS_INHERIT_PREV` means
"this *entire* per-GOP block (DIMS + FR + AUDIO as opted in) inherits
from the **previous GOP**". They're orthogonal mechanisms: a GOP can
have `gop_par = 0xFF` AND `S_I_P = clear` (carries the
header-inherited `gop_par`), or `gop_par = real_value` AND
`S_I_P = set` (skips ALL per-GOP fields including `gop_par`,
its real value included).

**Compatibility with §6.34 / §6.35 "interpretation A".** §6.34 /
§6.35 describe per-GOP fields under "interpretation A: always-present
real values". The S_I_P optimisation is an **optional encode-time
optimisation**, NOT a contradiction: S_I_P *clear* ≡ the §6.34/§6.35
literal "always present" wording holds outright; S_I_P *set* ≡ the
§6.34/§6.35 *effective* state still holds (the reader resolves it
on the fly), but the on-disk byte count is reduced. Documentation
of the per-GOP fields under "interpretation A" applies to the
EFFECTIVE state, not the on-disk bytecode representation.

**Lead-in size table extension.** Extends the §6.35 table:

| HeaderFlags bits  | S_I_P CLEAR | S_I_P SET |
|-------------------|-------------|-----------|
| none              | 27          | 27        |
| DIMS only         | 32          | 27        |
| AUDIO only        | 34          | 27        |
| FR only           | 35          | 27        |
| DIMS + AUDIO      | 39          | 27        |
| DIMS + FR         | 40          | 27        |
| AUDIO + FR        | 42          | 27        |
| DIMS + FR + AUDIO | 47          | 27        |

The 27-column also represents the GOP 0 case where S_I_P is forced
clear but no per-GOP fields are gated. S_I_P SET on a file with no
HeaderFlags bits set is meaningless (nothing to inherit from); see
pitfall #5.

**Reader state machine.** `SeekableZmbcReader` gains a private field
holding `Option<ResolvedPerGopFields>`. In implementation it must
be shared with the audio thread (which needs the current GOP's
resolved audio params for A/V lockstep); the implementation PR
picks between `Arc<Mutex<...>>` and `Arc<RwLock<...>>` — under no
circumstances use `RefCell` (`RefCell` is `!Sync` and cannot be
shared across threads; this was an early-draft error caught in
design review). On `read_container_block` for the `Gop` variant,
after the lead-in flags byte is read:
- If `flags & 0x02 != 0` AND `last_resolved_per_gop.is_some()`:
  copy the resolved fields; do NOT consume per-GOP block bytes
  from the lead-in.
- If `flags & 0x02 != 0` AND `last_resolved_per_gop.is_none()`:
  ERROR (GOP 0 case — S_I_P must clear).
- If `flags & 0x02 == 0`: parse per-GOP fields normally (5 bytes
  for DIMS, 8 bytes for FR, 7 bytes for AUDIO, depending on the
  file's HeaderFlags), update `last_resolved_per_gop`.

**Seek-into-middle semantics.** When
`SeekableZmbcReader::seek_to_frame(N)` lands on GOP `i` with
S_I_P SET, and the reader just opened the file (no in-memory
state):
- If `ZmbzIndex::index.is_some()`: walk backwards through
  `gop_block_sizes` until a non-inherit GOP is found; use its
  resolved per-GOP fields as the seed for the forward walk from
  GOP 0 to GOP `i` (reusing §6.33's `gop_pcm_offsets` machinery
  is part of why this is worth landing).
- If `ZmbzIndex::index.is_none()` (no footer): fall back to
  streaming linear scan from GOP 0, accumulating
  `last_resolved_per_gop` along the way.

**Encoder rule.** Inside `encode_one_gop` / `write_zmbc_reencode` /
streaming paths, after computing GOP `i`'s per-GOP field values,
compare verbatim against GOP `i - 1`'s resolved values:
- If all fields match → set `SETTINGS_INHERIT_PREV`, skip the
  per-GOP block bytes for this GOP.
- Otherwise → clear `SETTINGS_INHERIT_PREV`, write the per-GOP
  block bytes normally.
- GOP 0 unconditionally clears `SETTINGS_INHERIT_PREV`.
- Files with no per-GOP fields gated (no HeaderFlags bit set):
  `SETTINGS_INHERIT_PREV` is **reserved must-clear** — readers
  treat it as graceful no-op, but the encoder should clear it
  preemptively (pitfall #5).

**Verify invariant composition.** The verify subcommand audit
("WARN + eprintln! line per GOP + exit 1 on any per-GOP audio /
dims / framerate mismatch with header") composes cleanly because
verify operates on the **parsed `GopBlock` structs** — the
EFFECTIVE state after carry-forward resolution, NOT the on-disk
raw bytes. A uniform file with S_I_P SET on every GOP after GOP 0
reads back identically to a uniform file with S_I_P CLEAR on every
GOP. A future code change that moves verify to on-disk byte walks
would need to be guarded against S_I_P false positives — call out
explicitly in the verify PR.

**Pitfalls.**
1. **GOP 0 must clear.** A write bug that emits S_I_P SET on GOP 0
   is a parser-safety reject.
2. **Mid-stream audio codec switch.** GOP `i` has `gop_audio_codec =
   FLAC` 48 kHz stereo; GOP `i + 1` has `gop_audio_codec = Opus` 48
   kHz stereo. A/V fields other than codec match — encoder MUST
   clear S_I_P at GOP `i + 1`, and the player's audio resampler MUST
   flush its internal state at the GOP boundary to handle the
   codec switch correctly. (Per §6.35's "encoder-resample contract
   strict", the encoder always resamples to a single common rate
   anyway — the mid-stream codec switch is a different concern.)
3. **DIMS-block absent but other blocks present.** A file with
   HeaderFlags bit 3 (FR) set but bit 2 (DIMS) clear should have
   the encoder skip the DIMS-equality check entirely (no DIMS
   block to carry or inherit). The encoder must branch on which
   HeaderFlags bits are set.
4. **Player A/V thread safety.** The resolved per-GOP fields must
   be shareable with the audio thread. Under no circumstances use
   `RefCell` (which is `!Sync`); use `Arc<Mutex<...>>` or
   `Arc<RwLock<...>>` instead. Implementation PR picks between
   the two depending on read/write frequency.
5. **Reserved must-clear on non-opt-in files.** A v1 file with no
   per-GOP HeaderFlags bits set has no per-GOP block to inherit
   from. Readers accept S_I_P SET in this case (graceful no-op) so
   a buggy encoder doesn't corrupt the file; but the encoder
   should clear it preemptively.

**Byte savings.** A 30 min / 60 fps / 500-frame GOPs capture yields
`108,000 / 500 = 216` GOPs. With S_I_P SET on every GOP after GOP 0
(a fully-uniform file): savings = `215` GOPs × variable bytes per
skipped block. For the 20-byte-uniform case (DIMS + FR + AUDIO all
set): `215 × 20 = 4,300` bytes per file ≈ 4.3 KiB saved. Note: the
prior conversation draft claimed `~3,600` GOPs and `~70` KiB savings
which was a ~17 × scaling error (the prose below is the corrected
math) — the byte savings are modest; worth landing primarily because
the reader's seek-back-to-non-inherit logic can reuse §6.33's
`gop_pcm_offsets` machinery and because the simplified mid-stream
seek removes a real-world pathological case: a player slider-drag
on a long capture seeks once-per-N GOPs and the previous version
linearly scanned from frame 0 when no footer index is present; with
S_I_P the seekable reader does NOT need that scan and reuses the
already-walked gop_pcm_offsets table. The on-disk byte savings are
a secondary benefit.

**Doc-sync required.** When this lands:
- `docs/ARCHITECTURE.md` §4.1: diagrams the new
  `last_resolved_per_gop` reader-state field and the optional
  carry-forward flag.
- `docs/FORMAT.md` GOP Block Layout: documents bit 1 alongside
  bits 0 / 2 with a callout that "inherit previous GOP" is
  distinct from the existing `gop_par = 0xFF` "inherit header"
  sentinel.
- `scripts/check-doc-drift.sh`: new pub const entry
  `LEAD_IN_BASE_V2_INHERIT_PREV = 27`.
- `knowledge.md`: short paragraph documenting the optim + reader
  state.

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
max dimension 8192 pixels, 32-byte GOP lead-in, 16-byte trailer.
