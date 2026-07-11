# Roadmap — zmbv.tv

> Forward-looking work: every open / uncompleted item extracted from
> [`TASKS.md`](./TASKS.md) and reorganised by **priority** (impact ×
> dependency), with the master file's task IDs (O.1, T.5a, Phase 3.3,
> etc.) preserved so the two files stay linkable.
>
> `TASKS.md` remains the authoritative historical record of *what was
> done and why* (ticked boxes, audit trails, full context). This file
> is the *what's next* slice — short, triageable, priority-ordered.
>
> **Priority tiers** (top = blocks everything below):
>
> 0. **CRITICAL** — Blocks other work or makes a feature unusable.
> 1. **High** — Correctness/seekability bug; affects real captures.
> 2. **Medium** — Spec/doc consistency; conformance; quality-of-life.
> 3. **Test gaps** — Code-review findings not yet exercised.
> 4. **Blocked on hardware** — needs physical playback + fixtures.
> 5. **Blocked on accounts** — needs Cloudflare / domain / R2 setup.
> 6. **Nice-to-have** — Listed under "Future / Nice-to-Have" in
>    `TASKS.md`; gated on no external resources.
>
> **Status legend**
> `[ ]` open &nbsp;·&nbsp; `[~]` open but blocked (external) &nbsp;·&nbsp;
> `[x]` done (kept here only as a tombstone for context).

---

## 0. CRITICAL — Blocks all other work

### 0.1  Encoder memory explosion — `zmbc-encoder pack --from-video` loads the entire decoded video into RAM

**Status:** [ ] open &nbsp;**Source:** [TASKS.md §Future / Nice-to-Have](./TASKS.md#future--nice-to-have)

`zmbc-encoder pack --from-video` currently loads the **entire decoded
video** into RAM before writing a single frame. A 30-minute capture
needs ~30 GB RSS. This is the **#1 memory issue** in the project, called
out in [`README.md`](../README.md) §"Known issues (open)" and
[`ARCHITECTURE.md`](../ARCHITECTURE.md) §8.1.

**Fix direction:** mmap, streaming encode, or a frame-at-a-time
forward-iterator pipeline so a 30-minute capture doesn't require
30+ GB RSS.

**Audit trail** (formerly `OPUS.md`, since removed per O.8):
- commit `0d02487` is the durable implementation of **Action #1**
  (pal8 rawvideo suffix-vs-prefix) and **Action #3** (end-to-end
  regression guard);
- the runner-up `pal8_384x272_ffmpeg_rawvideo_layout_end_to_end_round_trips`
  test in that commit already proves partial end-to-end pal8 correctness
  on synthetic 384×272 data;
- **Action #2** (faithful `avi-zmbc/1337-m{0,1}.zmbc` re-encode) is
  **gated on this fix landing**.

### 0.2  Dumping raw video content may blow up for long videos

**Status:** [ ] open &nbsp;**Source:** [TASKS.md §Future / Nice-to-Have](./TASKS.md#future--nice-to-have)

The raw video dump (before encode) is held entirely in memory. **Lower
priority than 0.1**, but when fixing the streaming pipeline, make sure
the intermediate dump is also streaming / temp-file-backed.

### 0.3  Investigate high memory usage of encoder

**Status:** [ ] open &nbsp;**Source:** [TASKS.md §Future / Nice-to-Have](./TASKS.md#future--nice-to-have)

Profile `zmbc-encoder pack --from-video` for excessive RSS growth;
check arena / reuse of frame buffers, temp files held in memory, and
FLAC encoder allocations. Overlaps with 0.1 / 0.2.

---

## 1. High — Correctness / seekability bugs

### 1.1  O.1 (A) — `peek_frame_type` misclassification

**Status:** [ ] open &nbsp;**Source:** [TASKS.md §Format Spec Review (OPUS.md) Follow-ups](./TASKS.md#format-spec-review-opusmd-follow-ups)

**Bug, affects `seek_to_frame` correctness.** `zmbv-core/src/decode.rs:99-115`
caps decompression at a hardcoded `64 * 1024`; a large delta frame
inflating past that returns `Err`, and
`zmbc-encoder/src/main.rs:1838-1842` turns `Err(_)` into "keyframe",
corrupting the container keyframe flag + footer index →
`seek_to_frame` then hits `NoKeyframeYet`.

**Fix:** read only the first decompressed byte (stream one byte), or
size the cap to the true keyframe bound (`w·h·bppb·4 + 769`, matching
the `decode()` cap at `decode.rs:210-212`) instead of a hard-coded
64 KiB.

**Test gap to close:** add a regression test with a delta frame whose
RAW blocks inflate past 64 KiB (the existing 1–2 pixel tests never
exceed the cap, which is why CI misses it).

**README cross-ref:** called out in [README.md §Known issues (open)](../README.md#known-issues-open)
as **[Critical — affects `seek_to_frame` correctness]**.

### 1.2  O.3 (C) — Max-dimension bound + overflow-safe cap math (untrusted wasm)

**Status:** [ ] open &nbsp;**Source:** [TASKS.md](./TASKS.md#format-spec-review-opusmd-follow-ups)

Header validation rejects only `0` dimensions
(`zmbv-core/src/header.rs:314-316`); `width`/`height` are `u16`, so a
header may declare up to 65535×65535. On `wasm32` (`usize` = 32-bit)
the `decode()` cap `(w as usize * h as usize * bppb).max(1) * 4 + 1 + 768`
(`decode.rs:210-212`) overflows → debug panic or a wrapped too-small
cap that defeats the decompression-bomb guard.

**Fix:** add a normative maximum-dimension rule to FORMAT §6 (e.g.
≤ 8192) and enforce it in `header.rs`; convert the cap arithmetic to
`u64` / `saturating_mul`.

### 1.3  O.4 (§7.5) — Audio cap independent of video dimensions

**Status:** [ ] open &nbsp;**Source:** [TASKS.md](./TASKS.md#format-spec-review-opusmd-follow-ups)

`FrameBlock::read` (`zmbv-core/src/frame.rs:103-134`) takes a single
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

### 2.1  O.5 (D) — Fix SPEC "pass-through" wording

**Status:** [ ] open &nbsp;**Source:** [TASKS.md](./TASKS.md#format-spec-review-opusmd-follow-ups)

[SPEC.md §3 / §4.1](../SPEC.md) still describe Mode 0 as "raw, extracted
legacy ZMBV payload blocks" / "intact zlib data packets", but no code
path produces verbatim DOSBox / FFmpeg ZMBV — the inner bitstream is
always the private per-frame ZMBC dialect (see
[FORMAT §3](./FORMAT.md) and the R.1 / R.15 decision).

**Fix:** reword so "pass-through" consistently means "inner codec,
zlib-compressed (`Compression: 0x00`)".

### 2.2  O.7 (E2–E5) — Smaller spec notes (mostly landed via O.7a)

**Status:** [x] done via [O.7a](./TASKS.md#o7a) &nbsp;**Source:** [TASKS.md](./TASKS.md#format-spec-review-opusmd-follow-ups)

Landed as the new `## Spec Notes (contract-level)` H2 section
appended to the end of `docs/FORMAT.md`. Four contract-level notes:

- **E2** (reserved flag bits not forward-compatible) — anchored to
  `VERSION = 1` in `zmbv-core/src/header.rs`, the absence of
  `HeaderFlags::from_byte` reserved-bit validation, and
  `decode.rs::decode`'s only checking bits 0/1/2 of inner Frame Flags.
- **E3** (FLAC per-slice framing overhead) — 42-byte `fLaC` magic +
  38-byte mandatory `STREAMINFO` block minimum + per-stream frame
  headers = 42 bytes minimum per slice; ~2.0–2.5 KiB/s constant-rate
  overhead at 50–60 fps.
- **E4** (audio-only / per-stream-disable is a non-goal) — anchored
  to `AudioCodec = None` (header byte `0x0C`) as the only audio-absence
  signal, `InvalidAudioParams` enforcement in
  `zmbv-core/src/header.rs::ZmbcHeader::read`, and the
  `Header.Framerate.num/den` lockstep model.
- **E5** (`frame_count` u32 overflow + `0` streaming sentinel) —
  anchored to `parse_from_end`'s `if declared_count == 0` branch
  (`zmbv-core/src/footer.rs:117`) and the `FooterIndexWrongCount`
  return at `zmbv-core/src/footer.rs:143`.

**Kept here** as a tombstone for cross-reference from §1–2 of
`FORMAT.md` and from `ARCHITECTURE.md` §7.3.

### 2.3  O.6 (E1) — Conformance vectors (optional, medium)

**Status:** [ ] open &nbsp;**Source:** [TASKS.md](./TASKS.md#format-spec-review-opusmd-follow-ups)

Add `tests/vectors/`: one golden `.zmbc` per pixel format + one seek
case, each with expected RGBA and CRC, so an independent
implementation can be validated and the wire format is pinned against
doc drift. **Would have caught O.1 and O.2.** Deferred in the original
review as an optional follow-up.

---

## 3. Test gaps — Code-review findings not yet exercised

### 3.0  T.5 — Test gaps from the 78cefc4 review (parent of T.5a + T.5b)

**Status:** [ ] open &nbsp;**Source:** [TASKS.md §Recent changes (post-2026-07-10)](../TASKS.md#recent-changes-post-2026-07-10)

Umbrella task for the two test gaps the code-reviewer flagged in
the 78cefc4 toolchain-pin review. Closed when both sub-tasks are
done:

- **T.5a** — see §3.1 (zmbc-server wasm-bindgen-test for the no-buffer sequential-decode path)
- **T.5b** — see §3.2 (zmbc-encoder empty-`raw_frames` unit test for the stats path)

### 3.1  T.5a (zmbc-server) — wasm-bindgen-test for no-buffer sequential-decode path

**Status:** [ ] open &nbsp;**Source:** [TASKS.md §Recent changes (post-2026-07-10)](./TASKS.md#recent-changes-post-2026-07-10)

Add a wasm-bindgen-test for the no-buffer sequential-decode path:
construct a decoder via `new_streaming` (no full-file buffer), then
call `decode_frame(1)` and assert it returns `Err` rather than
panicking on `unwrap` in the `if let Some(buffer)` branch.

### 3.2  T.5b (zmbc-encoder) — Empty-`raw_frames` unit test for the stats path

**Status:** [ ] open &nbsp;**Source:** [TASKS.md](./TASKS.md#recent-changes-post-2026-07-10)

Add a unit test that runs `write_zmbc_reencode` with an empty
`raw_frames` slice and captures the encode-stats `eprintln` via the
existing `line!(w, …)` writer infrastructure used by `Info`. Assert
that `"N/A"` appears in the stats output — this exercises the new
`checked_div` `None → "N/A"` branch on `mean_kf` / `mean_df`.

---

## 4. Blocked on hardware — Validation (Phase 1.5)

**Status:** [~] blocked on physical playback hardware + reference
captures on local disk &nbsp;**Source:** [TASKS.md §Phase 1.5 Validation](./TASKS.md#15-validation)

> ✅ R.1 and R.9 are resolved — re-encode pipeline + lockstep clock
> fixed. These two remaining checks need physical playback hardware.

### 4.1  Zero screen tearing, no interleaving artifacts, no timing drift over 5+ minute playback

### 4.2  Compare decoded output against reference files frame-by-frame

---

## 5. Blocked on accounts — Cloudflare deployment (Phase 3.3)

**Status:** [~] blocked on Cloudflare accounts + domain + R2 bucket
&nbsp;**Source:** [TASKS.md §Phase 3.3 Deployment](./TASKS.md#33-deployment)

### 5.1  Configure Cloudflare Pages for static site hosting

### 5.2  Set up Cloudflare R2 bucket for `.zmbc` assets

### 5.3  Wire range-request support (CORS, `Range` headers) on R2

### 5.4  Deploy and validate end-to-end — load `.zmbc` from R2 → Wasm decode → WebGL render

The web-player pipeline is shipped but the live deployment
(`zmbc-web-player/ → Cloudflare Pages`) is gated on accounts.
Cross-referenced in [`ARCHITECTURE.md` §8.6](../ARCHITECTURE.md#86-cloudflare-deployment-phase-33).

---

## 6. Nice-to-have — Listed under "Future / Nice-to-Have" in `TASKS.md`

**Source for all:** [TASKS.md §Future / Nice-to-Have](./TASKS.md#future--nice-to-have).
Gated on no external resources; pick up as time permits.

### 6.1  Pack keyframes in parallel

**Status:** [ ] open

The `zmbc-encoder pack` K-frame encode path is currently serial. Run
the K keyframes of the GOP in parallel via `std::thread::scope` and
collect.

> Note: the GOP-atomic O.9b encoder writes **one** `GopBlock` per GOP
> with **one** zlib/zstd stream per GOP — the parallel speedup would
> be per-GOP, not per-keyframe inside a GOP.

### 6.2  Pack stats display (encoding time, mean keyframe size, progress bar)

**Status:** [ ] open

`pack` should display more stats (encoding time, mean keyframe size)
and a progress bar. The `mean_kf` / `mean_df` `checked_div → "N/A"`
path (tested by T.5b, §3.2) is the only currently-handled edge case.

### 6.3  Review `/tmp` usage

**Status:** [ ] open

Audit `zmbc-encoder` and `zmbc-inspect` for `std::env::temp_dir()`
usage; ensure all temp files are routed through the
`TempDir` / `TEMP_REGISTRY` machinery that landed in
[DONE 2026-07-10](./TASKS.md#recent-changes-post-2026-07-10) (the
"`Ensure temporary files are always cleaned on error or cancel`"
task).

### 6.4  Rename `prepack.sh` → `repack.sh` for regular zmbv avi files (zlib9+exhaustive mv+flac)

**Status:** [ ] open

Cosmetic. Touches `scripts/zmbv-prepack.sh` → `scripts/zmbv-repack.sh`
(but the existing `scripts/zmbv-repack.sh` is already taken by
another tool — coordinate or pick a third name).

### 6.5  Explore multiple audio tracks — usage?

**Status:** [ ] open

The format spec is single-audio-track (per `ARCHITECTURE.md` §1
non-goals table). Decide whether to lift the non-goal. Likely
non-goal-stays given the lockstep A/V math from R.8.

### 6.6  Explore metadata tags

**Status:** [ ] open

The 32-byte header is the only metadata, plus FLAC stream-level
metadata inside each slice. Decide whether a small tags block (title,
author, capture date) is worth the extra header bytes.

---

## 7. Cross-references — How this file relates to the rest

| Doc | What it covers | Where to look for open items |
|---|---|---|
| [`TASKS.md`](./TASKS.md) | Full history — phase-by-phase completion record, audit trails, file:line anchors. Authoritative for *what was done and why*. | The `[ ]` items still in `TASKS.md` (left in place as historical context, mirrored here). |
| **This file (`ROADMAP.md`)** | Forward-looking — the *what's next* slice, priority-ordered for triage. | You are here. |
| [`README.md`](../README.md) | Newcomer-facing overview + install + run. | §"Known issues (open)" mirrors the CRITICAL + O.1 items from this file. |
| [`ARCHITECTURE.md`](../ARCHITECTURE.md) | Engineer-onboarding design doc. | §8 "Open architectural issues" mirrors §0 (CRITICAL) and §1 (high-priority bugs). |
| [`SPEC.md`](../SPEC.md) | The rules + the requirements. | §3 / §4.1 wording fix is tracked here as §2.1. |
| [`docs/FORMAT.md`](./FORMAT.md) | Byte-by-byte container spec. | §6 (max-dim rule) and the "pass-through" wording fix are tracked here as §1.2 and §2.1. |

**Convention:** when an item here is done, mark it `[x]` here **and**
in `TASKS.md`, with the commit SHA in the latter for the audit trail.
