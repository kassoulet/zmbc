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

---

## 0. CRITICAL — Blocks all other work

### 0.1 Encoder memory explosion — `zmbc-encoder pack --from-video` loads the entire decoded video into RAM

**Status:** [ ] open

`zmbc-encoder pack --from-video` currently loads the **entire decoded
video** into RAM before writing a single frame. A 30-minute capture
needs ~30 GB RSS. This is the **#1 memory issue** in the project, called
out in [`README.md`](../README.md) §"Known issues (open)" and
[`ARCHITECTURE.md`](../ARCHITECTURE.md) §8.1.

**Fix direction:** mmap, streaming encode, or a frame-at-a-time
forward-iterator pipeline so a 30-minute capture doesn'\''t require
30+ GB RSS.

**Audit trail** :
- Probed second-pass via `pal8_384x272_ffmpeg_rawvideo_layout_end_to_end_round_trips`
 (partial end-to-end pal8 correctness on synthetic 384×272 data);
- **Action #2** (faithful `avi-zmbc/1337-m{0,1}.zmbc` re-encode) is
 **gated on the §0.1 fix landing**.

### 0.2 Dumping raw video content may blow up for long videos

**Status:** [ ] open

The raw video dump (before encode) is held entirely in memory. **Lower
priority than 0.1**, but when fixing the streaming pipeline, make sure
the intermediate dump is also streaming / temp-file-backed.

### 0.3 Investigate high memory usage of encoder

**Status:** [ ] open

Profile `zmbc-encoder pack --from-video` for excessive RSS growth;
check arena / reuse of frame buffers, temp files held in memory, and
FLAC encoder allocations. Overlaps with 0.1 / 0.2.

### 0.4 Investigate encoder parallelization regression

**Status:** [ ] open

The encoder was previously parallelized (per-GOP keyframe encoding via
`std::thread::scope` or similar) but the parallel path is no longer
active — the entire encode pipeline runs serially. This is a significant
performance regression for long captures.

Investigate:
- When and why was the parallel path removed or disabled?
- Was it lost during the O.9b GOP-atomic refactor?
- Was it incompatible with the streaming encoder direction?
- Can it be restored without conflicting with the §0.1 streaming fix?

The GOP-atomic encoder writes one `GopBlock` per GOP, so per-GOP
keyframe parallelism is still applicable. If the serial path is
intentional (e.g. the zstd compressor is already CPU-bound), document
the decision; if it was accidental collateral damage, restore it.

---

## 1. High — Correctness / seekability bugs

### 1.1 O.1 (A) — `peek_frame_type` misclassification

**Status:** [ ] open

**Bug, affects `seek_to_frame` correctness.** `zmbv-core/src/decode.rs:99-115`
caps decompression at a hardcoded `64 * 1024`; a large delta frame
inflating past that returns `Err`, and
`zmbc-encoder/src/main.rs:2166-2174` turns `Err(_)` into "keyframe",
corrupting the container keyframe flag + footer index →
`seek_to_frame` then hits `NoKeyframeYet`.

**Fix:** read only the first decompressed byte (stream one byte), or
size the cap to the true keyframe bound (`w·h·bppb·4 + 769`, matching
the `decode()` cap at `decode.rs:212-215`) instead of a hard-coded
64 KiB.

**Test gap to close:** add a regression test with a delta frame whose
RAW blocks inflate past 64 KiB (the existing 1–2 pixel tests never
exceed the cap, which is why CI misses it).

**README cross-ref:** called out in [README.md §Known issues (open)](../README.md#known-issues-open)
as **[Critical — affects `seek_to_frame` correctness]**.

### 1.2 O.3 (C) — Max-dimension bound + overflow-safe cap math (untrusted wasm)

**Status:** [ ] open

Header validation rejects only `0` dimensions
(`zmbv-core/src/header.rs:348`); `width`/`height` are `u16`, so a
header may declare up to 65535×65535. On `wasm32` (`usize` = 32-bit)
the `decode()` cap `(w as usize * h as usize * bppb).max(1) * 4 + 1 + 768`
(`decode.rs:212-215`) overflows → debug panic or a wrapped too-small
cap that defeats the decompression-bomb guard.

**Fix:** add a normative maximum-dimension rule to FORMAT §6 (e.g.
≤ 8192) and enforce it in `header.rs`; convert the cap arithmetic to
`u64` / `saturating_mul`.

### 1.3 O.4 (§7.5) — Audio cap independent of video dimensions

**Status:** [ ] open

`FrameBlock::read` (`zmbv-core/src/frame.rs:169-208`) takes a single
shared `max_payload_bytes` checked against both `video_size` and
`audio_size`; `reader.rs`/`seekable.rs` pass `w·h·bppb·4`, so a
standalone FLAC slice on a small frame trips `BlockSizeExceedsFile`.

**Fix:** give `FrameBlock::read` independent video/audio caps and
derive the audio cap from audio params, not video dims.
(`header.rs::max_audio_payload_bytes()` is a stub hardcoded to 1 MiB;
the server already computes an unused `_audio_cap` — wire real caps
through.)

---

## 2. Medium — Spec / doc consistency

### 2.1 O.5 (D) — Fix SPEC "pass-through" wording

**Status:** [ ] open

[SPEC.md §3 / §4.1](../SPEC.md) still describe Mode 0 as "raw, extracted
legacy ZMBV payload blocks" / "intact zlib data packets", but no code
path produces verbatim DOSBox / FFmpeg ZMBV — the inner bitstream is
always the private per-frame ZMBC dialect (see
[FORMAT §3](./FORMAT.md) and the R.1 / R.15 decision).

**Fix:** reword so "pass-through" consistently means "inner codec,
zlib-compressed (`Compression: 0x00`)".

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

**Status:** [ ] open

Add `tests/vectors/`: one golden `.zmbc` per pixel format + one seek
case, each with expected RGBA and CRC, so an independent
implementation can be validated and the wire format is pinned against
doc drift. **Would have caught O.1 and O.2.** Deferred in the original
review as an optional follow-up.

---

## 3. Test gaps — Code-review findings not yet exercised

### 3.0 T.5 — Test gaps from toolchain-pin review

**Status:** [ ] open

Umbrella task for the test gaps flagged in toolchain-pin review. 
Closed when both sub-tasks are done:

- **T.5a** — see §3.1 (zmbc-server wasm-bindgen-test for the no-buffer sequential-decode path)
- **T.5b** — see §3.2 (zmbc-encoder empty-`raw_frames` unit test for the stats path)

### 3.1 T.5a (zmbc-server) — wasm-bindgen-test for no-buffer sequential-decode path

**Status:** [ ] open

Add a wasm-bindgen-test for the no-buffer sequential-decode path:
construct a decoder via `new_streaming` (no full-file buffer), then
call `decode_frame(1)` and assert it returns `Err` rather than
panicking on `unwrap` in the `if let Some(buffer)` branch.

### 3.2 T.5b (zmbc-encoder) — Empty-`raw_frames` unit test for the stats path

**Status:** [ ] open

Add a unit test that runs `write_zmbc_reencode` with an empty
`raw_frames` slice and captures the encode-stats `eprintln`. 
Assert that `"N/A"` appears in the stats output — this exercises the 
`checked_div None → "N/A"` branch on `mean_kf` / `mean_df`.

### 3.3 End-to-end lossless comparison against source video

**Status:** [ ] open

Add e2e tests that encode a source video to `.zmbc`, then decode every
frame and compare pixel-exact against the original source frames (not
just round-trip through the encoder's own buffers). The pipeline is
lossless — it must match, bit-for-bit, on every pixel, every frame, for
the full duration.

Test scenarios:
- `pal8`, `RGB565le`, `RGB555le`, `XRGB8888` source formats
- With and without audio (FLAC decode → PCM comparison)
- `--keyframe-interval` extremes (K=1 all-intra, K=600)
- Mode 0 (zlib) and Mode 1 (zstd)
- Variable framerate sources (NTSC 30000/1001, 50.12 Hz, 60/1)

Use `ffmpeg` to produce reference frame dumps (e.g. `ffmpeg -i source
-f rawvideo -pix_fmt rgba frame_%04d.rgba`) and compare the decoded
`.zmbc` output to those reference files byte-for-byte. Any mismatch is
a bug — lossless means exactly lossless.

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
(`zmbc-web-player/` → Cloudflare Pages`) is gated on accounts.
Cross-referenced in [`ARCHITECTURE.md` §8.6](../ARCHITECTURE.md#86-cloudflare-deployment-phase-33).

---

## 6. Nice-to-have

**Status:** [ ] open
Gated on no external resources; pick up as time permits.

### 6.0 Prevent large fixture uploads to remote

**Status:** [ ] open

Add a CI check or pre-commit hook that rejects commits containing files
above a size threshold (e.g. >10 MB) in paths that should only hold test
fixtures (`avi-raw/`, `avi-repack/`, `avi-zmbc/`, `scratch_pal8/`). The
purpose is to prevent accidental `git push` of multi-gigabyte video
captures — the repo should stay lean and only hold small golden fixtures.

Approach options:
- Add a `pre-push` hook (via `prek`) that runs `git diff --stat --cached`
  and fails on oversized staged files.
- Or add a CI step that checks the diff for binary blobs above a limit.
- Or use `git-lfs` for the fixture directories (requires org-wide setup).

### 6.1 Pack keyframes in parallel
The `zmbc-encoder pack` K-frame encode path is currently serial. Run
the K keyframes of the GOP in parallel via `std::thread::scope` and
collect. (Note: the GOP-atomic O.9b encoder writes **one** `GopBlock` 
per GOP so speedup is per-GOP, not per-keyframe).

### 6.2 Encoder progress bar and progression feedback
`pack` should display a real-time progress bar (% complete, estimated
time remaining, current GOP/frame) and encode stats (mean keyframe size,
compression ratio, audio/video breakdown). At minimum: show which GOP
is being encoded out of the total, elapsed time, and throughput (frames/s
or MB/s). Use `indicatif` or a similar terminal progress library.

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
the extra header bytes.

---

## 7. Cross-references — How this file relates to the rest

| Doc | What it covers | Where to look for open items |
|---|---|---|
| **This file (`ROADMAP.md`)** | Forward-looking work and point-in-time task history — priority-ordered for triage. | You are here. |
| [`README.md`](../README.md) | Newcomer-facing overview + install + run. | §"Known issues (open)" mirrors the CRITICAL + O.1 items from this file. |
| [`ARCHITECTURE.md`](../ARCHITECTURE.md) | Engineer-onboarding design doc. | §8 "Open architectural issues" mirrors §0 (CRITICAL) and §1 (high-priority bugs). |
| [`SPEC.md`](../SPEC.md) | The rules + the requirements. | §3 / §4.1 wording fix is tracked here as §2.1. |
| [`docs/FORMAT.md`](./FORMAT.md) | Byte-by-byte container spec. | §6 (max-dim rule) and the "pass-through" wording fix are tracked here as §1.2 and §2.1. |
