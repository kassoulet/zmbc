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
- **[current]:** **Batch verify + e2e verify-all test:** Added `scripts/zmbc-encode.sh verify` with `--dir` flag, default `avi-zmbc/` scan, and aggregated summary. Created `e2e_verify_all_fixtures.rs` (`#[ignore]`-gated) — runs `verify` on every `.zmbc` in `avi-zmbc/` and panics if any fails. Removed `scratch_pal8/` (development detritus with corrupt headers from a pal8 encoder bug).

---

## 3. Test gaps — Code-review findings not yet exercised

### 3.3 End-to-end lossless comparison against source video

**Status:** [ ] partial — covers 8 fixture×mode×KF rows; remaining audio / VFR / RGB555-888 / K=600 rows are deferred (see body)

Extended `e2e_lossless_round_trip.rs` to cover 8 scenarios across
3 pixel formats, 2 compression modes, and K=1 all-intra:

| Pixel format | Mode 0 (zlib) | Mode 1 (zstd) | K=1 |
|---|---|---|---|
| RGB565le (mandelbrot) | ✓ | ✓ | — |
| RGB565le (testsrc)     | ✓ | ✓ | ✓ |
| XRGB8888 (xtal_004)    | —† | —† | — |
| Pal8 (pal8_testsrc)    | ✓ | ✓ | — |

48 frames matched byte-exact across 8 fixture×mode×KF rows.
HTML report written to `target/e2e_lossless_report.html`.

**Remaining from original scope (deferred for separate PRs):**
- Audio PCM comparison (FLAC decode → PCM → bit-exact vs source)
- Variable framerate sources (NTSC 30000/1001, 50.12 Hz, 60/1)
- RGB555le / RGB888 formats (no fixture generated yet)
- K=600 extreme (K=1 covers the all-intra edge case)

† xtal_004 fixture has <30 frames so it was gracefully skipped.
   See `scripts/zmbv-gen-fixtures.sh` to regenerate with longer duration.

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

**Status:** [ ] open

Add a CI check or pre-commit hook that rejects commits containing files
above a size threshold (e.g. >10 MB) in paths that should only hold test
fixtures (`avi-raw/`, `avi-repack/`, `avi-zmbc/`). The
purpose is to prevent accidental `git push` of multi-gigabyte video
captures — the repo should stay lean and only hold small golden fixtures.

Approach options:
- Add a `pre-push` hook (via `prek`) that runs `git diff --stat --cached`
  and fails on oversized staged files.
- Or add a CI step that checks the diff for binary blobs above a limit.
- Or use `git-lfs` for the fixture directories (requires org-wide setup).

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
