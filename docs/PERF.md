# Web Player Performance Architecture

> **Last updated:** 2026-08-11

This document describes the performance architecture of the ZMBC web player
(`zmbc-web-platform/`). Three layered optimisations ensure smooth playback even
for large multi-GOP files served over HTTP range requests.

---

## 1. Pre-fetch next GOP

**File:** `zmbc-web-player-shared/src/decoder.ts` — `_prefetchBlockBytes`

### Problem

In streaming (range-request) mode, each GOP block is fetched via HTTP `Range`
request, then decoded. Sequential playback blocks on network I/O before showing
each new GOP. A typical GOP fetch can take 50–200 ms depending on file size,
network latency, and server throughput.

### Solution

After the synchronous decode path fetches and decodes GOP block N, it
immediately starts an async fetch for block N+1. The promise is stored in
`_prefetchBlockBytes` / `_prefetchBlockIndex`. When the player advances to the
next GOP, the bytes are already available (or in-flight), eliminating the
network round-trip from the critical path.

```typescript
// Pseudocode — decoder.ts
this._prefetchBlockIndex = nextBlockIdx;
this._prefetchBlockBytes = this.remote!.fetchFrameBlock(nextBlockIdx);
```

### Key details

- Pre-fetch starts **after** the current block is fully decoded and queued
  (inside `_kickOffPrefetchAndBackgroundDecode`).
- On seek, `resetStreamingState` clears `_prefetchBlockIndex` to `-1`. The
  stale pre-fetch promise is caught and discarded (`?.catch(() => {})`).
- The pre-fetch promise is consumed at most once. After consumption, it is set
  to `null` so the background decode path (see §2) and synchronous path cannot
  both consume the same bytes.

### Impact

Hides network latency entirely during sequential playback. Most impactful for
large files (many GOPs, large block sizes).

---

## 2. Decode-ahead frame queue

**File:** `zmbc-web-player-shared/src/decoder.ts` — `_nextQueue*`, `_backgroundDecodePromise`

### Problem

Even with pre-fetched bytes, decoding a GOP block is a synchronous WASM call
that takes measurable time (1–15 ms depending on resolution, GOP size, and
compression). This decode stutter occurs at every GOP boundary, causing
perceivable hitches during playback.

### Solution

Building on top of the pre-fetch infrastructure, a background async task
(`_decodeNextBlockInBackground`) decodes the pre-fetched GOP block bytes
while the player is still rendering frames from the current queue. The
decoded frames are stored in `_nextQueue*` fields (`_nextQueue`,
`_nextQueueStartFrame`, `_nextQueueAudio`, `_nextQueueGopWidth`,
`_nextQueueGopHeight`).

When the current frame queue is exhausted and the player requests the next
frame, `decodeFrameStreaming` checks `_nextQueue.length > 0`. If the
background decode has completed, the next queue is swapped in **atomically**:

```typescript
// Pseudocode — decoder.ts
if (this._nextQueue.length > 0 && index >= this._nextQueueStartFrame) {
    this._frameQueue = this._nextQueue;          // swap queues
    this._queueStartFrame = this._nextQueueStartFrame;
    this._lastAudio = this._nextQueueAudio;
    this._currentGopWidth = this._nextQueueGopWidth;
    this._currentGopHeight = this._nextQueueGopHeight;
    this._cumulativeFrameCount = this._queueStartFrame + this._frameQueue.length;
    // ... clear next queue, start pre-fetch for block after next
}
```

### Key details

- The background decode is **fire-and-forget**. If it fails (network error,
  decode error), the result is silently discarded and the next frame request
  falls through to the synchronous fetch+decode path.
- If the synchronous path catches up to the background decode (e.g. user
  seeks forward rapidly), stale `_nextQueue` data is cleared via the
  `_nextQueueStartFrame < _cumulativeFrameCount` check.
- The GOP dimensions (`_currentGopWidth`/`_currentGopHeight`) are stashed
  after each decode so the background decode of the next GOP does not
  overwrite the getters while the player is still serving frames from the
  current GOP.
- After a seek, `_prefetchBlockIndex = -1` causes `_decodeNextBlockInBackground`
  to bail out immediately via the `targetIdx < 0` guard — no stale work.

### Impact

Eliminates decode stutter at GOP boundaries entirely. The decode time for
each GOP is hidden behind the player's rendering of the previous GOP.

---

## 3. Web Worker decoder

**Files:**
- `zmbc-web-platform/src/decode-worker.ts` — Worker entry point
- `zmbc-web-player-shared/src/decoder.ts` — Decoder class with worker proxy

### Problem

The WASM ZMBV decoder runs on the main thread. Every `decode_frame_block()`
and `decode_frame()` call blocks the event loop, delaying UI updates, input
handling, and `requestAnimationFrame` callbacks. For large GOPs (e.g., 256
frames of 640×480 XRGB8888), a single decode call can take 10+ ms.

### Solution

Move all WASM decode calls to a dedicated Web Worker. The `Decoder` class
accepts an optional `Worker` in its constructor. When a worker is provided,
all expensive decode operations are proxied through it via a
request/response message protocol.

#### Message protocol

| Direction | Type | Payload | Transferables |
|---|---|---|---|
| Main → Worker | `initWasm` | `module?: WebAssembly.Module` | — |
| Main → Worker | `loadFromArrayBuffer` | `buffer: ArrayBuffer` | `[buffer]` |
| Main → Worker | `loadStreaming` | `headerBytes, indexEntries` | — |
| Main → Worker | `decodeFrame` | `index: number` | — |
| Main → Worker | `decodeFrameBlock` | `blockBytes: ArrayBuffer` | `[blockBytes.buffer]` |
| Main → Worker | `resetState` | `headerBytes, indexEntries` | — |
| Worker → Main | `initialized` | — | — |
| Worker → Main | `loaded` | `header, bpp, frameCount, metadataJson, footerIndex` | — |
| Worker → Main | `streamingLoaded` | — | — |
| Worker → Main | `frameDecoded` | `pixels, lastAudio, lastAudioStartFrame, lastGopWidth, lastGopHeight` | `[pixels.buffer]` |
| Worker → Main | `blockDecoded` | `allPixels, lastAudio, ...` | `[allPixels.buffer]` |
| Worker → Main | `stateReset` | — | — |
| Worker → Main | `error` | `message` | — |

#### Transferable safety

The WASM decoder's output (`Uint8Array`) is a **view into WASM linear memory**.
Transferring the underlying `ArrayBuffer` via `postMessage` would destroy the
WASM instance. Therefore the worker **copies** pixel data with `slice(0)`
before posting:

```typescript
// decode-worker.ts — safe pattern
const allPixels: Uint8Array = stateful.decode_frame_block(blockBytes);
const allCopy = allPixels.slice(0);              // copy out of WASM memory
self.postMessage({ allPixels: allCopy, ... }, [allCopy.buffer]);  // transfer copy
```

Input `blockBytes` from the main thread are transferred **into** the worker
(zero-copy), since the main thread does not need them after sending.

#### State caching

The stateful WASM decoder's read-only properties (`last_gop_width`,
`last_gop_height`, `last_audio`, `last_audio_start_frame`, `bpp`,
`frame_count`, `footer_index`, `metadata_json`) are **not accessible** across
the thread boundary. Instead, the worker returns all relevant state in each
response, and the main thread caches it in `_workerState`.

#### Fallback

The worker is **optional**. When no worker is provided (e.g., in tests or
environments that don't support Workers), the `Decoder` falls back to direct
WASM calls (the original behaviour). This is selected by the constructor
argument:

```typescript
// Worker mode (browser playback):
const worker = new Worker(new URL("./decode-worker.ts", import.meta.url), { type: "module" });
const decoder = new Decoder(worker);

// Direct WASM mode (tests):
const decoder = new Decoder();  // no worker → direct WASM
```

### Key design decisions

1. **Whole decoder in worker, not partial.** The full `ZmbcWasmDecoder`
   instance lives inside the worker. The main thread never touches WASM
   linear memory directly (avoiding detachment issues).

2. **Consumer creates the worker.** The `Decoder` class does not create the
   `Worker` itself — the consumer does (`watch.ts`, `simple-player.ts`), so
   the shared package has no worker dependency.

3. **Request/response matching via message IDs.** `_callWorker` assigns a
   monotonic `id` to each message and stores a `{ resolve, reject }` pair
   in `_workerPending`. The worker echoes the `id` back in its response.
   This allows multiple in-flight requests without ordering assumptions.

4. **`as any` casts on `postMessage`.** TypeScript's worker type definitions
   have overload ambiguity between `Window.postMessage` and
   `DedicatedWorkerGlobalScope.postMessage`. The `as any` cast on the
   transferables argument avoids build errors.

### Impact

- **Main thread is free** during decode — no dropped frames due to decode
  latency.
- **Zero-copy** for the main thread's pixel data (the worker copies, but
  that copy is off the critical path).
- **Seamless integration** — the existing `Decoder` API surface is unchanged
  (`decodeFrameAt`, `decodeFrame`, `decodeFrame`, `lastAudio`, etc.).
- Workers are garbage-collected when the page unloads; no explicit
  `terminate()` needed for single-page-app navigation.

### Limitations

- The `decodeFrameAt` cached-frame path reads `this.stateful` directly.
  When using the worker, `this.stateful` is null, so the cache falls back
  to header dims. Per-GOP dims are lost on cache hits. This is a minor
  edge case (cache is only hit on repeated same-index decodes, uncommon
  during playback).
- Workers created in `watch.ts` are not explicitly terminated when the
  watch view is destroyed. Each navigate-away-and-back creates a new worker,
  leaving orphaned workers until GC collects them.

---

## 4. WASM build strategy

**File:** `zmbc-web-platform/package.json` — `build:wasm` script

### The V8 funcref table bug

A known V8/Chrome bug causes `WebAssembly.Table.grow()` to fail when a
Binaryen-optimised WASM binary is instantiated asynchronously from a raw
`ArrayBuffer`/`Buffer` source. The error manifests as:

```
Uncaught (in promise) RuntimeError: WebAssembly.Table.grow(): invalid address 1034 in funcref table of size 155
```

### Investigation history

Five configurations were tested to find a working release build:

| Config | WASM size | Size | V8 crash? | Browser test |
|---|---|---|---|---|
| `--dev` (original) | ~? kB | — | ✅ No | ✅ Working |
| `--release` | ~? kB | — | ❌ `Table.grow()` | ❌ Failed |
| `--release --wasm-opt='-O1'` | — | — | ❌ wasm-pack parsing bug | N/A |
| `--release --no-opt + manual wasm-opt -O1` | 403 kB | 17% shrink | ❌ `Table.grow()` | ❌ Failed |
| **`--release --no-opt`** (chosen) | **498 kB** | — | ✅ **No** | ✅ **Working** |

### Root cause

The V8 bug is triggered by **any** Binaryen `wasm-opt` pass, even `-O1`.
The `--release` flag alone triggers Binaryen because `wasm-pack` applies
`wasm-opt` by default in release mode. The only safe configuration that
provides Rust-level optimisations (LTO, inlining, vectorisation) without
triggering the bug is:

```json
{
  "build:wasm": "cd .. && npx wasm-pack build zmbc-decoder-wasm --release --no-opt --target web --out-dir $PWD/zmbc-web-platform/pkg"
}
```

This gives us Rust optimisations but skips the Binaryen post-processing step
that triggers the V8 bug. The resulting 498 kB WASM binary is ~17% larger
than an optimised build but works reliably across Chrome, Edge, and Node.

---

## 5. Build comparison summary

| Version | Decoder type | Main thread | GOP boundary latency | Network latency |
|---|---|---|---|---|
| Baseline (no pre-fetch, no worker, `--dev` WASM) | Direct WASM | Blocked during decode | ~10 ms decode stutter | ~50–200 ms fetch wait |
| + Pre-fetch (§1) | Direct WASM | Blocked during decode | ~10 ms decode stutter | 0 ms (hidden) |
| + Decode-ahead (§2) | Direct WASM | Blocked during decode | 0 ms (hidden) | 0 ms (hidden) |
| + Web Worker (§3) | Worker | **Free** during decode | 0 ms (hidden) | 0 ms (hidden) |
| + `--release --no-opt` WASM (§4) | Worker | Free | 0 ms | 0 ms |
| + WebCodecs Opus (§6) | Worker | Free | 0 ms | 0 ms |
| + Streaming sliding window | Worker | Free | see §7 below | 0 ms (hidden) |

With all optimisations enabled:
- **Network I/O** is fully hidden behind playback (pre-fetch)
- **Decode compute** is fully hidden behind playback (decode-ahead + worker)
- **Main thread** is never blocked by decode (worker)
- **No V8 crash** (`--release --no-opt`)

**Decode-ahead (§2) note, superseded 2026-08-11.** §2 above describes the
whole-GOP decode-ahead queue as it existed through 2026-08-09. ROADMAP 
deleted that queue outright (not just the frame *swap* mechanism §2
describes) in favour of a bounded sliding window — see the new §7 entry
below for what replaced it and why. The row above is retained for
historical accuracy about what each optimisation contributed at the time;
`_nextQueue` / `_frameQueue` / `DECODED_LOOKAHEAD_MAX_BYTES` no longer exist
in the code §2 was describing.

## 6. Audio decode: the row above was false for Opus (2026-08-09)

The "0 ms, fully hidden" claim held only for **video**. Console instrumentation
of a 384×272 / 255-frame GOP measured:

| phase | time |
|---|---|
| container decompress | 3 ms |
| ZMBV frame decode | 53 ms (255 frames, **0.2 ms/frame**) |
| RGBA accumulate | 73 ms → 10 ms once pre-sized |
| **Opus decode** | **6690 ms** |
| **total `decode_frame_block`** | **6877 ms** |

Every GOP boundary stalled for 4–7 s, and the cost tracked GOP *duration*, not
size: a 33 KiB block and a 185 KiB block both cost ~6.7 s, because both carry
255 packets.

The cause was the pure-Rust `vendor/opus-decoder`, at ~26 ms per 20 ms packet —
**0.76× real-time**. Below real-time is a structural fact, not a scheduling
problem: decode-ahead cannot hide work that outlasts the playback it hides
behind. A native measurement
(`cargo test --release -p zmbc-decoder-wasm --test opus_decode_bench --
--ignored --nocapture`) puts the same crate at 2.9× real-time against libopus's
~200×, so wasm costs ~4× on top of a crate that was already ~70× slow.

Opus now goes to the browser's WebCodecs `AudioDecoder`
(`set_opus_passthrough`), with the wasm decoder as the fallback. **Do not
"optimise" this back into wasm**, and note that `--no-opt` in §4 is unrelated:
it is a deliberate V8 workaround and was never the audio bottleneck.

---

## 7. Streaming decode residency: whole-GOP buffer → bounded sliding window

**Before.** The streaming web-player path decoded an entire GOP block into
one `pixels: Vec<u8>` in `decode_frame_block`, handed the whole thing to JS,
and held up to two such buffers at once (the active queue plus a
decode-ahead copy of the next GOP) — undoing the point of `GopStreamDecoder`
, which exists specifically so the *decoder's* working set never holds
a whole GOP. A browser trace captured before this work, at 800×600 (255
frames/GOP):

| phase | time / size |
|---|---|
| wasm decode (`decode_frame_block`) | 686 ms |
| copy-out of wasm linear memory | 269 ms |
| per-frame decode cost (255 frames) | 290 ms total (~1.1 ms/frame) |
| **total GOP-boundary stall** | **1228 ms** |
| decoded RGBA accumulated for one GOP | **466.9 MiB** |

466.9 MiB is itself over the 192 MB `DECODED_LOOKAHEAD_MAX_BYTES` ceiling
the 2026-08-02 GOP-loop fix had added as a stopgap (refusing the
decode-ahead queue above that size, at the cost of falling back to a
synchronous decode at every boundary for any GOP that large) — the ceiling
bounded the *decode-ahead* copy but not the active queue, and a boundary
that fell back to sync decode still paid the full 1228 ms inline.

**After.** `GopStreamDecoder::resume()` (`zmbc-core`) and the wasm
`open_gop_stream` / `stream_next_batch` / `close_gop_stream` surface
(`zmbc-decoder-wasm`) deliver a GOP's frames a batch at a time instead of as
one accumulated buffer. `Decoder` (`decoder.ts`) replaced both whole-GOP
queues with a single bounded window: `WINDOW_FRAMES = 16` frames resident at
once, refilled via `BATCH_FRAMES = 8`-frame `nextFrameBatch` round trips
once the window drops to half. Residency is now **structurally** bounded by
`WINDOW_FRAMES` × (current GOP's frame size), plus a handful of
`BATCH_FRAMES`-sized transients that all exist for the same batch-at-a-time
reason: one `BATCH_FRAMES`-frame worker response in flight, the wasm scratch
buffer inside `stream_next_batch` (also sized `BATCH_FRAMES` frames), and up
to `BATCH_FRAMES` frames evicted from the window awaiting hand-back to the
worker in `_recycled` — plus one more frame for `decodeFrameAt`'s single-slot
cache copy. All of these are fixed multiples of `WINDOW_FRAMES`/`BATCH_FRAMES`,
so the whole sum is still **independent of GOP length**: `(WINDOW_FRAMES + 3 ×
BATCH_FRAMES + 1)` frames, or `16 + 24 + 1 = 41` frames. At 800×600 (~1.83
MiB/frame) that is ≈ **75 MiB**, against the 466.9 MiB measured above — a
~6.2× reduction, not the ~16× a window-only estimate (29 MiB) would suggest.
The `DECODED_LOOKAHEAD_MAX_BYTES` ceiling and its synchronous-fallback path
are deleted, not raised — there is no second queue left to bound, so
`pixel-ceiling` boundary events can no longer occur at all.

**TODO (human partner, browser run):** the after-figures above are
structural claims from the code, not measurements — this environment has no
browser and not the specific 800×600 fixture the 1228 ms/466.9 MiB trace was
captured against. Record, from `window.__zmbcGopTrace()` and the F1
overlay's "Decoded buf." row against that same fixture:
- [x] GOP-boundary stall (should be single-digit ms; `pixel-ceiling` lines
      should not appear at all) — **measured 2026-08-11** via the new live
      e2e `tests/audio-boundary-glitch.spec.ts` (real Opus capture,
      andropolis ~19.3k frames @ 50 fps, 30 s of playback): **0 stalls** and
      **0 audio-prefetch misses** post-fix. The measurement doubled as the
      bug hunt: pre-fix the run reported **~1,100 prefetch misses**, i.e.
      every boundary decoded the GOP's Opus inline — the audible gap.
      Root cause was NOT the window but the boundary's audio path:
      `decode_gop_audio_only` failed on chunked files (it didn't strip the
      `GOP\0` envelope) and `openGopStream` re-decoded audio even on a
      prefetch hit (now skippable via `skipAudio`). See ROADMAP Recently
      Landed (2026-08-11).
- [x] decoded-residency figure (should sit near 70-80 MB, not 467 MB) —
      **measured 2026-08-11**: peak **29.3 MiB** at genuine 800×600. The
      new live e2e `tests/decoded-residency.spec.ts` plays a fresh encode of
      the 800×600 capture `videos/avi-repack/astral_blur_004.mkv` (4×-looped
      to ~41 s; encoded to `astral_blur_004.zmbc`, gitignored media) and
      reads the F1 overlay's "Decoded buf." row while playing: **peak 29.3
      MiB** across 23 samples over 45 s — exactly the structural max
      `WINDOW_FRAMES × frame size` (16 × 1.83 MiB), a **~15.9× reduction**
      from the 466.9 MiB whole-GOP trace. Caveats: `decodedQueueBytes`
      surfaces only the main-thread window; the ~75 MiB structural estimate
      additionally counts the worker response in flight, the wasm scratch
      buffer and the evicted-buffer hand-back queue (no single getter
      covers them). Also note the pre-existing `astral_blur.zmbc` in the
      media dir decodes at 320×200 despite its 800×600 header (per-GOP
      block dims), so it would have understated the measurement — the spec
      uses the fresh encode instead.
- [x] backward-scrub-within-a-GOP latency (designed trade-off: re-opens the
      GOP and re-decodes from its keyframe) — **measured 2026-08-11**: the
      design doc's "roughly a quarter second" estimate is essentially
      right for the worst case, and typical within-GOP scrubs are far
      cheaper. New live e2e `tests/backward-scrub-latency.spec.ts` (same
      800×600 fixture as the residency spec) times paused scrubber moves
      in-page (`performance.now()` from the `input` dispatch to the `#info`
      update — the harness's `Date.now()`+`getByText` polling added ~0.4 s
      of infrastructure overhead to the figures, so the in-page timing is
      the canonical user-perceived number), with the `[zm-gop] open blk#…`
      line as a reopen cross-check: **within-GOP (750→520, 11 frames
      re-decoded): 47-60 ms end-to-end across runs** (open ~8-10 ms +
      decoder-internal 33 ms to target); **full-GOP (770→764, all 255
      frames re-decoded from the keyframe): ~360-400 ms end-to-end across
      runs** (open ~7-16 ms + decoder-internal 352-357 ms to target; the
      remaining ~50 ms is the
      ~32 `BATCH_FRAMES`-sized batch round trips back to the target). So a
      deep backward scrub into the previously-played GOP costs ~0.4 s of
      perceived latency at 800×600 — roughly confirming the design
      estimate (measured ~1.6× its ~0.25 s); typical within-GOP scrubs are
      ~50-60 ms. The e2e asserts < 1 s
      (within-GOP) / < 2 s (full-GOP) and requires a fresh `open blk#`
      line per scrub so a cache-hit fast path cannot be mistaken for the
      real thing.

**GOP size halves the full-GOP scrub, verified (2026-08-11).** The spec is
now parameterised over BOTH the 255-frame and the 128-frame encode of the
same content (`astral_blur_004_g128.zmbc`, per-GOP targets: within 380→268
and full 384→383, re-decoding all 128 frames of GOP 2), so the scrub
latency is a permanent regression guard at two GOP sizes. Measured in the
same in-page harness:

| case | gop255 | gop128 |
|---|---|---|
| within-GOP (~11–13 frames re-decoded) | 44–56 ms (open 8–9 ms) | 44–58 ms (open 4–9 ms) |
| **full-GOP re-decode** | **376–389 ms** (255 frames, open 9–18 ms) | **190–212 ms** (128 frames, open 7–18 ms) |

Full-GOP latency tracks the re-decoded frame count almost exactly
(212/389 ≈ 0.54 vs the 128/255 = 0.50 ratio; the residual is the fixed open
cost + ~16 vs ~8 batch round trips). So a smaller GOP buys the same
reduction on every full-GOP backward scrub — the §7 size trade (+43 % file
size on this keyframe-dominated capture for the halved cold start and
halved scrub) — while within-GOP scrubs are unchanged.

**Hybrid GOP layout — scene-boundary keyframe alignment is free on this
fixture (2026-08-11).** The question was whether the +43 % could be traded
for latency only where it matters: keep large GOPs on static content but
force keyframes at scene-change / loop boundaries. Added
`--force-keyframe <FRAME>` (repeatable) to the re-encode paths and
re-encoded the fixture with `--keyframe-interval 255 --force-keyframe 715
--force-keyframe 1430 --force-keyframe 2145` (the 4×-loop boundaries) →
`astral_blur_004_hybrid.zmbc`. **Key discovery: the interval restarts
after every GOP, so forced keyframes sparser than the interval do not add
GOPs — they merely displace the natural grid** (715 forces 970 where 765
used to be). Net: the SAME 12 keyframes re-aligned to the loop boundaries,
and the file is **10.27 → 10.09 MB (−1.8 %)**, not +43 %. Denser-than-
interval placements DO pay (unit-test-verified: each added keyframe ≈ the
mean-KF 448 KB). The scrub spec gained a third per-fixture case, a
scene-boundary backward scrub (740→720: re-decodes 210 frames at gop255
from the 510 keyframe, 5 frames at hybrid from the new 715 keyframe):

| case | gop255 | gop128 | hybrid |
|---|---|---|---|
| within-GOP | 44–56 ms | 44–58 ms | 45–53 ms (open 5–11 ms) |
| full-GOP re-decode | 376–389 ms (255 fr) | 190–212 ms (128 fr) | 346–348 ms (255 fr — worst case unchanged) |
| **scene-boundary re-decode** | **307 ms** (210 fr) | — | **29–33 ms** (5 fr, **10×**) |

Verdict: the hybrid (a) costs nothing on this keyframe-dominated capture
and (b) buys a 10× latency win for scrubs landing just after a scene
change, while leaving the worst-case full-GOP scrub (255 frames mid-scene)
and the ~33 ms cold start (initial-read fix) untouched. The +43 % bill
only applies to the uniform-shrink strategy (g128); the alignment strategy
gives most of the boundary benefit for free. Both fixtures kept; the scrub
spec is now a three-way guard.

**Fix (implemented): the initial read is now sized from the fetch policy.**
`ZmbcRemoteFile.open()` takes the full policy instead of just the floor;
after parsing the §E.7 at-start index it extends the initial read to the
file position where the `minUndecodedGops`-th GOP ends — the exact,
per-GOP version of `max(floor, depth × mean-GOP-bytes)` — clamped to
`[floor, cap]` and never past EOF. The floor-sized first request (header +
index + first GOPs) is followed by ONE exact tail request when the policy
span exceeds it, spliced into `_initialChunk` before `open()` resolves, so
playback starts with `minUndecodedGops` GOPs resident and blk#0 opens in
~wasm time. The GOP-span walk is shared with the batch planner
(`planGopBatchEnd` in `fetch-policy.ts`), so the initial read and
`_planBlockBatch` can never disagree. Small-GOP files (depth × GOP <
floor) and files already fully read keep their single-request open —
verified by unit tests (`decoder-remote.test.ts`: large-GOP extension,
cap clamp, floor-covers case, whole-file-already-fetched guard). Re-measured
on the same throttled harness (0.3 MiB/s, RTT 25 ms, 28 s per combo):

| combo | cold start (open blk#0) pre → post | loading (post, incl. boot) | boundaries / stalls |
|---|---|---|---|
| GOP 255, default | 2566 → **33 ms** | 12.7 s | 7 / 0 |
| GOP 255, `?gops=4` | 8497 → **31 ms** | 23.7 s | 7 / 0 |
| GOP 128, default | 1281 → **36 ms** | 9.3 s | 13 / 0 |
| GOP 128, `?gops=4` | 5168 → **31 ms** | 17.8 s | 14 / 0 |

The gops=4 cold-start regression is **gone at both GOP sizes** — every
combo's blk#0 opens in ~30 ms because the wait moved into "Loading"
(covered by the spinner) instead of stalling playback right after it
starts. `[zm-fetch]` traces confirm each byte range downloads exactly
once (no over-fetch: e.g. gops=4 fetches `0-1 MiB` + `1 MiB-3.52 MiB` =
the exact 4-GOP span); the earlier GOP 255 + gops=4 over-fetch (14.6 MiB
> file) is gone too, since the initial chunk now covers the first batch
instead of re-downloading its prefix. Trade: loading grows by the
extension bytes (up to the cap) — the same total wait shifted before
playback; steady state unchanged. Memory: `_initialChunk` grows to at
most the cap (8 MiB default).

**Trade-off.** A backward scrub to a frame behind the window's start can no
longer resume mid-GOP (there is nothing to resume — the whole-GOP buffer
that made an arbitrary backward seek free is gone); it re-opens the
containing GOP and re-decodes forward from that GOP's keyframe to the
target frame. Forward playback and forward seeks within the currently open
GOP are unaffected — the window simply keeps refilling from the same open
stream.

## 8. Future opportunities

1. **Threaded thumbnail extraction.** The `browse.ts` thumbnail decoder
   does not use a worker (it creates a `Decoder` without one). Thumbnails
   are decoded one-shot, so this is acceptable, but a shared worker pool
   could parallelise thumbnail extraction for the browse grid.

2. **WebAudio decode in worker.** The FLAC/Opus audio decode currently
   happens inside the WASM decoder (on the worker). The decoded PCM samples
   are sent back to the main thread for `AudioBuffer` playback. A dedicated
   audio-worklet approach could reduce audio latency further.

3. **WASM thread + shared memory (`Atomics`).** If threading support is
   added to the WASM decoder, the worker could decode multiple GOPs in
   parallel using `SharedArrayBuffer` for zero-copy output.
