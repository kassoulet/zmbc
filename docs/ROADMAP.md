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
- `aeed460`: **§6.0 large-fixture pre-push guard:** Added `scripts/large-fixture-guard.sh` (50 MiB hard threshold via `git cat-file -e + cat-file -s`, scoped to `origin/main` with `--diff-filter=d`) + `zmbc-encoder/tests/large_fixture_guard.rs` (6-case integration suite covering pure-deletion, oversize-add, rename, exactly-at-threshold, one-byte-over-threshold, and empty-diff). Wired into `.pre-commit-config.yaml` as a `pre-push` hook.
- `4aa3f80`: **§6.0 large-fixture guard test-suite expansion:** Renamed and split the deletion test for test-name honesty + added 3 edge-case tests (`rename_of_oversize_file_is_rejected`, `exactly_at_threshold_passes`, `one_byte_over_threshold_rejected`) + fixed a regression where `empty_diff_passes_cleanly` had lost its `#[test]` attribute (latent dead code).
- `4af90c9`: **§3.3 audio PCM bit-exact-per-frame verification:** Extended `e2e_lossless_round_trip.rs` so the audio PCM comparator now extracts source PCM at the source's native bit depth (s16le/s24le/s32le via ffmpeg `pcm_s{depth}le`), decode-side claxon `i32` samples are serialised at the matching depth, and the per-frame byte slice is computed via `cumulative_samples(n+1) - cumulative_samples(n)` lockstep. Closes §3.3's audio row.

---

## 3. Test gaps — Code-review findings not yet exercised

### 3.3 End-to-end lossless comparison against source video

**Status:** [ ] partial — audio PCM bit-exact landed (commit `4af90c9`); remaining VFR / RGB888 / K=600 rows + xtal_004 fixture-extend are deferred (see body)

Extended `e2e_lossless_round_trip.rs` to cover 8 scenarios across
4 pixel formats (RGB565 / RGB555 / XRGB8888 / Pal8), 2 compression modes
(zlib / zstd), K=1 all-intra, and per-frame audio PCM bit-exact
verification via `zmbv_core::cumulative_samples()` lockstep:

| Pixel format    | Mode 0 (zlib) | Mode 1 (zstd) | K=1 |
|---|---|---|---|
| RGB565le (mandelbrot) | ✓ | ✓ | — |
| RGB565le (testsrc)     | ✓ | ✓ | ✓ |
| RGB555le (testsrc)     | ✓ | ✓ | — |
| XRGB8888 (xtal_004)    | —† | —† | — |
| Pal8 (pal8_testsrc)    | ✓ | ✓ | — |
| VFR (30000/1001, 5012/100, EU 17369/249, 23549/336) | audio-only‡ | audio-only‡ | — |

Audio PCM: source PCM extracted at native bit depth (s16le/s24le/s32le),
decoded claxon `i32` samples serialised at the matching depth, per-frame
byte slice compared via `cumulative_samples(n+1) - cumulative_samples(n)`.
HTML report written to `target/e2e_lossless_report.html`.

**Remaining from original scope (deferred for separate PRs):**
- Per-pixel VFR coverage for the 6 VFR fixtures (audio lockstep already
  exercises VFR MCP paths through the audio round-trip, but the per-pixel
  e2e table only asserts CFR rows; add 6 VFR rows to the matrix).
- RGB888 format (24-bit) — RGB555le fixtures are now in the matrix;
  RGB888 still has no fixture generated.
- K=600 extreme (K=1 covers the all-intra edge case; K=600 is the next
  interesting boundary).
- xtal_004 fixture-extend to ≥30 frames so the XRGB8888 row of the table
  lights up (currently gracefully skipped at <30 frames).

† xtal_004 fixture has <30 frames so it was gracefully skipped.
   See `scripts/zmbv-gen-fixtures.sh` to regenerate with longer duration.
‡ Audio lockstep already covers VFR fixtures across the audio axis; only
   per-pixel VFR coverage is missing in the visual e2e table.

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
(`zmbc-web-player-simple/` → Cloudflare Pages`) is gated on accounts.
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
Audit `zmbc-encoder` and `zmbc-inspect` for `std::env::temp_dir()`
usage; ensure all temp files are routed through the
`TempDir` / `TEMP_REGISTRY` machinery used throughout the codebase.

### 6.5 Explore multiple audio tracks — usage?
Decide whether to lift the single-audio non-goal. Likely non-goal-stays given 
the lockstep A/V math from R.8.

### 6.6 Explore metadata tags
Decide whether a small tags block (title, author, capture date) is worth 
the extra bytes. Storage is zstd json before footer.

### 6.10 Investigate XOR → subtraction in delta encoding (or try both on keep-best)

**Status:** [ ] open

The current delta encoding uses XOR between consecutive raw frames.
Investigate whether plain subtraction (with signed residual) compresses
better under zlib/zstd for real capture content. If neither is strictly
better, try both per frame/GOP and keep whichever produces the smaller
encoded block.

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
