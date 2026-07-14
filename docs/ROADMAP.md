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
- `[current]:` **Batch verify + e2e verify-all test:** Added `scripts/zmbc-encode.sh verify` with `--dir` flag, default `avi-zmbc/` scan, and aggregated summary. Created `e2e_verify_all_fixtures.rs` (`#[ignore]`-gated) — runs `verify` on every `.zmbc` in `avi-zmbc/` and panics if any fails. Removed `scratch_pal8/` (development detritus with corrupt headers from a pal8 encoder bug).
- `aeed460`: **§6.0 large-fixture pre-push guard:** Added `scripts/large-fixture-guard.sh` (50 MiB hard threshold via `git cat-file -e + cat-file -s`, scoped to `origin/main` with `--diff-filter=d`) + `zmbc-encoder/tests/large_fixture_guard.rs` (6-case integration suite covering pure-deletion, oversize-add, rename, exactly-at-threshold, one-byte-over-threshold, and empty-diff). Wired into `.pre-commit-config.yaml` as a `pre-push` hook.
- `4aa3f80`: **§6.0 large-fixture guard test-suite expansion:** Renamed and split the deletion test for test-name honesty + added 3 edge-case tests (`rename_of_oversize_file_is_rejected`, `exactly_at_threshold_passes`, `one_byte_over_threshold_rejected`) + fixed a regression where `empty_diff_passes_cleanly` had lost its `#[test]` attribute (latent dead code).
- `4af90c9`: **§3.3 audio PCM bit-exact-per-frame verification:** Extended `e2e_lossless_round_trip.rs` so the audio PCM comparator now extracts source PCM at the source's native bit depth (s16le/s24le/s32le via ffmpeg `pcm_s{depth}le`), decode-side claxon `i32` samples are serialised at the matching depth, and the per-frame byte slice is computed via `cumulative_samples(n+1) - cumulative_samples(n)` lockstep. Closes §3.3's audio row.
- `a1e4839`: **§3.3 RGB888 24-bit codec coverage:** Added a `bgr24_testsrc_long_fixture.mkv` FixtureSpec row (`pix_fmt: "bgr24"`, `PixelFormat::Rgb888`, modes 0/1) to `e2e_lossless_round_trip.rs` + a `rgba_to_bgr24` inverse-map helper (byte-symmetric with `planarize_pixels` / `deplanarize_pixels`) + made `inverse_map_rgba` exhaustive over the closed `PixelFormat` enum. `scripts/zmbv-gen-fixtures.sh` gained a `pix_fmt == "bgr24"` branch (rawvideo in matroska with `-allow_raw_vfw 1`, 0.6 s duration to stay under the §6.0 50 MiB pre-push guard; the libavcodec zmbv encoder only supports 8/15/16/32 bpp and silently pads 24-bit to 32-bit). The test's `clip_first_n_frames` also gained `-allow_raw_vfw 1` so the rawvideo-in-mkv stream-copy of the fixture into the test's intermediate `clipped_…mkv` succeeds. Closes §3.3's RGB888 row.
- `[current]`: **§3.3 per-pixel VFR coverage + xtal_004 fixture-extend (closes §3.3):** Added 3 new `E2E_FIXTURES` rows (`pal8_vfr_testsrc` / `rgb555_vfr_testsrc` / `rgb888_vfr_testsrc` at 5012/100 fps) plus an `xtal_004_long_fixture.mkv` row (XRGB8888 / bgr0). `scripts/zmbv-gen-fixtures.sh` gained a 6th `mode_flag` field on `CUSTOM_SOURCES` (`""` = standard 60+60 s zmbv pass-through, `"short"` = 0.6 s flat ~30-frame SHORT-mode for per-pixel VFR fixtures) with a `generate_short_vfr_fixture` branch pattern that routes bgr24 → `rawvideo + -allow_raw_vfw 1` and pal8 / rgb555le → intra-only zmbv SHORT; the script also auto-extends xtal_004 in-place via `tpad=stop_mode=clone:stop_duration=0.1` re-encode whenever the fixture has fewer than 30 frames (zmbv is intra-only so cloned tail frames are valid I-frames). Doc-matrix table in `e2e_lossless_round_trip.rs` updated so the prose strictly matches the literal `E2E_FIXTURES` rows (the prior `EU 17369/249, 23549/336` aspirational mentions are removed); ROADMAP §3.3 status moved from `[ ] partial` → `[x] done`.

---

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

**Status:** [~] blocked on physical playback hardware + reference
captures on local disk

> ✅ R.1, R.8 (lockstep audio math via `cumulative_samples()`), and R.9 are resolved
> — re-encode pipeline + clock math + audio fix. These two remaining checks
> need physical playback hardware.

### 4.1 Zero screen tearing, no interleaving artifacts, no timing drift over 5+ minute playback

### 4.2 Compare decoded output against reference files frame-by-frame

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

**Status:** [ ] open — Priority: Medium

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

### 6.12 AudioEngine doc-comment drift

**Status:** [ ] open — Priority: Low

The `AudioEngine` struct doc-comment says the ring buffer is bounded
to "~2 seconds of audio" but the actual code computes
`buffer_cap = (final_rate as usize) * (channels as usize) * 10`
(~10 seconds, bumped in commit `4319a66`).  Update the doc comment.

### 6.13 Structured logging

**Status:** [ ] open — Priority: Low

The project uses raw `eprintln!` for all diagnostics (211 call sites
across the workspace).  This is fine for a CLI tool but makes it
hard to filter by severity or redirect to a file.  Consider adding
a lightweight logging facade (`log` + `env_logger` or `tracing`)
when the player gains a proper release workflow.

### 6.14 Volume UX polish

**Status:** [ ] open — Priority: Low

The volume slider (commit `6da0e94`) works but lacks:
- Keyboard shortcuts (e.g. Ctrl+↑/↓ for ±10% volume).
- Current volume readout in the OSD overlay (the `O` key panel
  shows `audio=FLAC 48000Hz` but not the volume level).
- Visual feedback when volume hits 0% (dim the 🔊 icon).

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



---

## 7. Cross-references — How this file relates to the rest

| Doc | What it covers | Where to look for open items |
|---|---|---|
| **This file (`ROADMAP.md`)** | Forward-looking work and point-in-time task history — priority-ordered for triage. | You are here. |
| [`README.md`](../README.md) | Newcomer-facing overview + install + run. | §"Known issues (open)" mirrors historical critical-tier fixes (commit `2111bc5`; git log 2111bc5 --oneline); current open items at top of §3+. |
| [`ARCHITECTURE.md`](../ARCHITECTURE.md) | Engineer-onboarding design doc. | §8 "Open architectural issues" — see [`Recently Landed`](#recently-landed-audit-trail) for the resolved-and-removed §0/§1 entries. |
| [`SPEC.md`](../SPEC.md) | The rules + the requirements. | §3 / §4.1 wording fix landed in commit `223b17c`. |
| [`docs/FORMAT.md`](./FORMAT.md) | Byte-by-byte container spec. | §6 (max-dim rule, commit `2111bc5`) + the "pass-through" wording fix (commit `223b17c`; git log 223b17c --oneline). |

## Format Constants Reference

The `.zmbc` container (Version 1) uses: 40-byte header with ZMBZ magic,
max dimension 8192 pixels, 27-byte GOP lead-in, 16-byte trailer.
