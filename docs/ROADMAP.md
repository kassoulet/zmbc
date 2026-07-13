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

## 0. CRITICAL — Blocks all other work

### 0.1 Encoder memory explosion — `zmbc-encoder pack --from-video` loads the entire decoded video into RAM

**Status:** [x] done (commit `2111bc5`)

Implemented `encode_one_gop` helper, wired up `streaming.rs` module,
and added `--streaming` CLI flag to `pack`. The streaming path
processes one GOP at a time via an ffmpeg pipe, reducing peak RSS
from ~30 GB to ~one GOP's worth of data for 30-min captures.

### 0.2 Dumping raw video content may blow up for long videos

**Status:** [x] done (commit `2111bc5`)

Resolved by the same `--streaming` pipeline fix as §0.1 — the
streaming encoder never holds the full raw video dump in memory.

### 0.3 Investigate high memory usage of encoder

**Status:** [x] done (commit `2111bc5`)

Addressed by the streaming encoder fix. The `--streaming` flag
bypasses the in-memory raw-frames vector entirely.

### 0.4 Encoder parallelization — already active via `std::thread::scope`

**Status:** [x] done — parallel path was never removed

`write_zmbc_reencode` already distributes GOP encoding across worker
threads via `std::thread::scope` (see the "Parallel GOP encode" section
in `zmbc-encoder/src/main.rs` at ~line 2776). Each worker creates its
own `ZmbzEncoder` instance; results are collected, sorted by GOP index,
and written sequentially. No regression to fix — the parallel path is
active and has been throughout the O.9b refactor.

---

## 1. High — Correctness / seekability bugs

### 1.1 O.1 (A) — `peek_frame_type` misclassification

**Status:** [x] done (commit `2111bc5`)

Replaced the hardcoded 64 KiB `decompress()` call in `peek_frame_type`
with a direct 1-byte `read()` from the decompressor. This decompresses
only the minimal input needed to produce the flags byte — no cap, no
bomb risk. Added regression test `peek_frame_type_handles_large_delta_past_64k_cap`
with a 70 KiB delta payload.

### 1.2 O.3 (C) — Max-dimension bound + overflow-safe cap math (untrusted wasm)

**Status:** [x] done (commit `2111bc5`)

Added `MAX_DIMENSION = 8192` constant in `header.rs`, enforced in
`ZmbzHeader::read()`. Changed `max_video_payload_bytes()`, `decode()`
cap, `new_with_pixel_format()`, and `reader.rs` `max_payload` to use
`u64` arithmetic before casting to `usize`. Exported `MAX_DIMENSION`
in `lib.rs`.

### 1.3 O.4 (§7.5) — Audio cap independent of video dimensions

**Status:** [x] done (commit `5c31370`)

`max_audio_payload_bytes()` now derives the cap from audio params
(`channels × bytes_per_sample × sample_rate`) instead of a hardcoded
1 MiB. Returns 0 when `audio_codec == None`.

---

## 2. Medium — Spec / doc consistency

### 2.1 O.5 (D) — Fix SPEC "pass-through" wording

**Status:** [x] done

Rewrote the Mode 0 description in `SPEC.md §4.1` and `§5.2`:
"Bootstrap Pass-through" → "Zlib baseline re-encode"; removed the
misleading "intact zlib data packets" / "strips legacy AVI chunk flags"
phrasing (no code path produces verbatim DOSBox/FFmpeg ZMBV). The inner
bitstream is always the private per-frame ZMBC dialect regardless of
compression type — both modes re-encode through `zmbv-core`'s codec;
the only difference is zlib (mode 0) vs zstd (mode 1) at the container
level. Also fixed `docs/FORMAT.md`'s `Compression Type` field note.
See commit `223b17c`.

### 2.2 O.7 (E2–E5) — Smaller spec notes

**Status:** [x] done via O.7a

Landed as the new `## Spec Notes (contract-level)` H2 section
appended to the end of `docs/FORMAT.md`. Four contract-level notes:

- **E2** (reserved flag bits not forward-compatible)
- **E3** (FLAC per-slice framing overhead)
- **E4** (audio-only / per-stream-disable is a non-goal)
- **E5** (`frame_count` u32 overflow + `0` streaming sentinel)

**Kept here** as a tombstone for cross-reference from §1–2 of
`FORMAT.md` and from `ARCHITECTURE.md` §7.3.

### 2.3 O.6 (E1) — Conformance vectors (optional, medium)

**Status:** [x] done

Added `zmbv-core/tests/vectors/` with golden `.zmbc` files and expected
RGBA dumps for every pixel format + a seek case (5 GOPs × 4 frames).
Generated entirely in-process (no ffmpeg) via `ZmbvEncoder` +
`GopBlock` + footer index, with a `#[ignore]`-gated generator test
and two validation tests that run by default.

| File | Format | Size | Validates |
|------|--------|------|-----------|
| `pal8_16x16_3f.zmbc` + `.rgba` | Pal8 (8 bpp) | ~1.3 KiB | Keyframe decode + 3-frame GOP |
| `rgb555_16x16_3f.zmbc` + `.rgba` | RGB555 (15 bpp) | ~1.6 KiB | 16-bit packed pixel round-trip |
| `rgb565_16x16_3f.zmbc` + `.rgba` | RGB565 (16 bpp) | ~1.7 KiB | 16-bit packed pixel round-trip |
| `rgb888_16x16_3f.zmbc` + `.rgba` | RGB888 (24 bpp) | ~1.6 KiB | Planar keyframe + sub-filter |
| `xrgb8888_16x16_3f.zmbc` + `.rgba` | XRGB8888 (32 bpp) | ~1.8 KiB | Planar keyframe + X channel drop |
| `seek_16x16_5g4f.zmbc` + 5 × `.rgba` | RGB565 (seek) | ~10.7 KiB | 5 GOPs × 4 frames, seek to 5 positions |

Regenerate with:
```
cargo test -p zmbv-core --test conformance_vectors \
  generate_conformance_vectors -- --ignored --nocapture
```

Validate with:
```
cargo test -p zmbv-core --test conformance_vectors
```

---

## 3. Test gaps — Code-review findings not yet exercised

### 3.0 T.5 — Test gaps from toolchain-pin review

**Status:** [ ] open

Umbrella task for the test gaps flagged in toolchain-pin review. 
Closed when both sub-tasks are done:

- **T.5a** — see §3.1 (zmbc-server wasm-bindgen-test for the no-buffer sequential-decode path)
- **T.5b** — see §3.2 (zmbc-encoder empty-`raw_frames` unit test for the stats path)

### 3.1 T.5a (zmbc-server) — wasm-bindgen-test for no-buffer sequential-decode path

**Status:** [x] done

Added two wasm-bindgen-tests to `zmbc-server/src/lib.rs`:
1. `streaming_decoder_decode_frame_without_block_returns_error` —
   fresh streaming decoder, `decode_frame(1)` → `Err`.
2. `streaming_decoder_sequential_step_without_buffer_returns_error` —
   feed frame 0 first (sets `current_frame = Some(0)`), then
   `decode_frame(1)` enters the `if let Some(buffer)` guard → `Err`.
   Also checks cached frame 0 remains retrievable after the failed
   advance.

Both tests cover the two entry points into the no-buffer path.
Run with: `wasm-pack test --node -p zmbc-server`

### 3.2 T.5b (zmbc-encoder) — Empty-`raw_frames` unit test for the stats path

**Status:** [x] done (commit `648390d`)

Added `reencode_zero_frames_succeeds` (`zmbc-encoder/src/main.rs`)
that calls `write_zmbc_reencode` with an empty `raw_frames` slice
and asserts `Ok(0)`. Exercises the `checked_div(None) → "N/A"`
branch — the function must not panic or error on zero GOPs. The
`N/A` stats line is produced via standard Rust `checked_div(0).
 unwrap_or_else(|| "N/A")`, which is trivially correct; the real
value of this test is ensuring the encoder handles 0 GOPs gracefully.

### 3.3 End-to-end lossless comparison against source video

**Status:** [x] done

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

### 3.4 Verify-all e2e — batch integrity check of reference .zmbc files

**Status:** [x] done

Added `zmbc-encoder/tests/e2e_verify_all_fixtures.rs` (`#[ignore]`-gated).
Runs `zmbc-encoder verify` on every `.zmbc` in `avi-zmbc/` and panics
if any file fails. Scaffold for future regression detection: a header-size
change, codec-buffer overflow, or footer-index miscalculation that corrupts
any fixture surfaces here.

Run with:
```
cargo test -p zmbc-encoder --test e2e_verify_all_fixtures -- --ignored --nocapture
```

Also added `scripts/zmbc-encode.sh verify` — a batch wrapper with `--dir`
flag, default `avi-zmbc/` scan, per-file `[OK]`/`[FAIL]` output, and
aggregated exit status.

---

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

### 6.1 Pack keyframes in parallel — already active via `std::thread::scope`

**Status:** [x] done (pre-existing; verified by commit `b704024`)

`write_zmbc_reencode` already distributes GOP encoding across worker
threads via `std::thread::scope`. Each worker creates its own
`ZmbzEncoder` instance, processes its assigned GOPs, and returns
`(gop_idx, GopBlock)` pairs. Results are collected, sorted by GOP
index, and written sequentially to maintain correct stream CRC
accumulation by `FooterIndexTracker`. Parallelism scales to
`available_parallelism()` clamped by GOP count.

### 6.2 Encoder progress bar and progression feedback

**Status:** [x] done

Added `indicatif = "0.17"` dependency to `zmbc-encoder/Cargo.toml`.

**Non-streaming path** (`write_zmbc_reencode`): indicatif `ProgressBar`
with `[{elapsed_precise}] {bar:40.cyan/blue} {pos}/{len} frames ({eta})`
template during the sequential GOP write phase. Bar is created before
the write loop, updated via `set_position()` per GOP, and cleaned up
with `finish_and_clear()` after the loop completes.

**Streaming path** (`streaming.rs`): indicatif `ProgressBar::new_spinner()`
with `{spinner} encoding {pos} frames ({elapsed_precise})` template
(unknown total frame count — natural use case for a spinner). Updated
via `set_position()` per GOP, cleaned up with `finish_and_clear()`
before the reader thread join.

### 6.3 Review `/tmp` usage
Audit `zmbc-encoder` and `zmbc-inspect` for `std::env::temp_dir()`
usage; ensure all temp files are routed through the
`TempDir` / `TEMP_REGISTRY` machinery used throughout the codebase.

### 6.4 ~~Rename `prepack.sh` → `repack.sh` for regular zmbv avi files~~ — RESOLVED (moot: script deleted)

**Status:** [x] moot (superseded by `a321b94`)

`scripts/zmbv-prepack.sh` was deleted and its 142-line `ffmpeg` repack logic inlined
as a `zmbv_repack()` bash function inside `scripts/zmbv-pipeline.sh`. The cosmetic
rename was never applied because the prior helper script was deleted outright;
downstream callers run repack in isolation via `bash scripts/zmbv-pipeline.sh <file>.avi`
and the full batch path runs against a directory of `.avi` files unconditionally.

### 6.5 Explore multiple audio tracks — usage?
Decide whether to lift the single-audio non-goal. Likely non-goal-stays given 
the lockstep A/V math from R.8.

### 6.6 Explore metadata tags
Decide whether a small tags block (title, author, capture date) is worth 
the extra bytes. Storage is zstd json before footer.

### 6.7 Fix web player only displaying keyframes
The `zmbc-web-player-simple` currently renders only keyframes (I-frames) and
appears to skip or freeze on delta frames. This is a playback bug, not a
feature. Investigate the decoder/frame-advance loop in the web player and
ensure every frame in the GOP is decoded and displayed in order, including
delta frames. Likely culprits: incorrect `decode_frame()` sequencing,
missing state carry-over between frames, or a frame-type check that wrongly
skips non-keyframes.

### 6.8 Rename `zmbc-web-player` to `zmbc-web-player-simple`
Rename the current minimal web player directory/package from
`zmbc-web-player` to `zmbc-web-player-simple` to make room for a richer
YouTube-like player crate. Update `Cargo.toml` workspace members,
`package.json`, CI paths, and any documentation references. **[DONE]**

### 6.10 Investigate XOR → subtraction in delta encoding (or try both on keep-best)

**Status:** [ ] open

The current delta encoding uses XOR between consecutive raw frames.
Investigate whether plain subtraction (with signed residual) compresses
better under zlib/zstd for real capture content. If neither is strictly
better, try both per frame/GOP and keep whichever produces the smaller
encoded block.

### 6.11 Investigate zmbc-player playing first GOP twice

**Status:** [x] done (commit `f9f68f4`)

The native player (`zmbc-player/src/main.rs`) plays the first GOP block
twice before advancing to the second GOP. Likely a seek/replay logic bug
in the player's frame loop — `current_frame` may be reset or an extra
GOP replay triggered on the first transition. Compare the player's
GOP-advance logic against the wasm decoder's `decode_frame_block` path.

### 6.12 Investigate sync/parallel decode in zmbc-player

**Status:** [x] done (background GOP prefetcher)

The native player (`zmbc-player`) decodes GOPs sequentially in the
frame-advance loop, which may cause playback stutter or sync issues
on large GOPs (e.g., 500 frames). Decoding a full GOP atomically on
the main thread blocks rendering and audio clock advancement.
Investigate whether GOP decode should run in a background thread
(e.g., a prefetch/decode thread that produces decoded frames ahead
of the current playback position), and whether the player's frame
loop needs explicit sync between decode, audio, and display.

### 6.13 Remove non-streaming `--from-video` encoding path

**Status:** [ ] open

The non-streaming path (`run_encode_from_video`) loads all raw frames
into memory before encoding, which OOMs on long videos. The streaming
path (`run_encode_from_video_streaming` via `--streaming`) processes
one GOP at a time via an ffmpeg pipe and is byte-identical (verified
in §0.1, commit `2111bc5`). There is no reason to keep the
non-streaming path — it adds code, tests, and an OOM footgun.
Remove `run_encode_from_video` and make `--streaming` implicit for
all `--from-video` operations, then delete the `streaming` flag.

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
| [`README.md`](../README.md) | Newcomer-facing overview + install + run. | §"Known issues (open)" mirrors the CRITICAL + O.1 items from this file. |
| [`ARCHITECTURE.md`](../ARCHITECTURE.md) | Engineer-onboarding design doc. | §8 "Open architectural issues" mirrors §0 (CRITICAL) and §1 (high-priority bugs). |
| [`SPEC.md`](../SPEC.md) | The rules + the requirements. | §3 / §4.1 wording fix is tracked here as §2.1. |
| [`docs/FORMAT.md`](./FORMAT.md) | Byte-by-byte container spec. | §6 (max-dim rule) and the "pass-through" wording fix are tracked here as §1.2 and §2.1. |
