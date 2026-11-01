# Web Player Performance

How the ZMBC web player (`frontend/zmbc-web-platform/` +
`frontend/zmbc-web-player-shared/`) keeps playback smooth for large multi-GOP
files served over HTTP range requests, the measurements behind each decision,
the render-path work done for low-end GPUs (Raspberry Pi 4), and the memory
baselines the Playwright memory-regression suite is calibrated against.

Section numbers 1–8 are cited from code comments; keep them stable.

---

## 1. Pre-fetch next GOP

**File:** `zmbc-web-player-shared/src/decoder.ts`

In streaming (range-request) mode each GOP block is fetched with an HTTP
`Range` request, then decoded. Without pre-fetching, sequential playback
blocks on network I/O at every GOP boundary (typically 50–200 ms).

`ZmbcRemoteFile` fetches GOP-batched exact spans — at least 2 GOPs per
request, grown to a 1 MiB floor for small GOPs, capped at 8 MiB — and keeps at
least 2 undecoded GOPs cached or in flight ahead of the playhead. When the
player reaches the next GOP its bytes are already resident, so network latency
is off the critical path during sequential playback. On seek the stale
pre-fetch is discarded. The batch policy lives in `fetch-policy.ts`
(`planGopBatchEnd`) and can be overridden per session (`?gops=N`).

## 2. Decode-ahead frame queue (superseded)

The original design decoded the whole next GOP in the background into a second
frame queue and swapped it in at the boundary. That doubled GOP-length
residency (two whole decoded GOPs resident at once) and was replaced by the
bounded sliding window described in §7. `_nextQueue`, `_frameQueue` and
`DECODED_LOOKAHEAD_MAX_BYTES` no longer exist.

## 3. Web Worker decoder

**Files:** `zmbc-web-platform/src/decode-worker.ts` (worker entry point),
`zmbc-web-player-shared/src/decoder.ts` (`Decoder`, worker proxy).

Every WASM decode call would otherwise block the main thread, delaying UI,
input and `requestAnimationFrame`. The `Decoder` accepts an optional `Worker`;
when given one, all decode work is proxied through a request/response protocol
(`initWasm`, `loadFromArrayBuffer`, `loadStreaming`, `decodeFrame`,
`openGopStream`, `nextFrameBatch`, `closeGopStream`, `decodeGopAudioOnly`,
`resetState`). Each request carries a monotonic `id`; `_callWorker` keeps a
`{ resolve, reject }` pair per id so several requests can be in flight.

Design points:

- **The whole decoder lives in the worker.** The main thread never touches
  WASM linear memory.
- **Transferable safety.** WASM output is a view into linear memory;
  transferring its buffer would detach the instance's memory. The worker copies
  out (`slice(0)`) and transfers the copy. Frame buffers evicted from the
  window are handed back to the worker and reused at a matching frame size.
- **State caching.** Stateful decoder getters are not reachable across the
  thread boundary, so the worker returns the relevant state with each response
  and the main thread caches it.
- **The consumer creates the worker** (`watch.ts`, `simple-player.ts`), so the
  shared package has no worker dependency. Without a worker (unit tests) the
  `Decoder` calls WASM directly.

## 4. WASM build strategy

**File:** `zmbc-web-platform/package.json` — `build:wasm`, `build:wasm-encoder`

Both modules build with `wasm-pack build --release` (Binaryen `wasm-opt`
enabled). The workspace `[profile.release]` sets `lto = true,
codegen-units = 1`; `crates/zmbc-encoder-wasm` is excluded from the workspace
and is its own root, so its `Cargo.toml` repeats the same release profile.

History worth knowing: older wasm-bindgen/Binaryen combinations triggered a V8
bug where `WebAssembly.Table.grow()` failed when a `wasm-opt`-processed binary
was instantiated asynchronously from a raw `ArrayBuffer`:

```
RuntimeError: WebAssembly.Table.grow(): invalid address 1034 in funcref table of size 155
```

The workaround was `--release --no-opt`. With current wasm-pack, wasm-bindgen
and Binaryen the bug no longer reproduces (Chromium playback/encode e2e specs and the Node wasm-encoder suite
pass), so `--no-opt` was dropped. **If that error reappears, restore
`--no-opt` first.**

## 5. Summary

| Layer | Effect |
|---|---|
| Pre-fetch (§1) | Network I/O hidden behind playback |
| Web Worker (§3) | Main thread never blocked by decode |
| Bounded sliding window (§7) | Decode residency independent of GOP length; boundary cost single-digit ms to tens of ms |
| WebCodecs Opus (§6) | Opus decode off the WASM path entirely |
| Render path (Pi 4 render path) | Fewer fragment taps, no per-frame layout, cheaper uploads |

## 6. Audio decode: Opus goes to WebCodecs

Instrumenting a 384×272 / 255-frame GOP when Opus was still decoded in WASM:

| phase | time |
|---|---|
| container decompress | 3 ms |
| ZMBV frame decode | 53 ms (255 frames, 0.2 ms/frame) |
| RGBA accumulate | 73 ms → 10 ms once pre-sized |
| **Opus decode** | **6690 ms** |
| **total** | **6877 ms** |

Every GOP boundary stalled for 4–7 s, and the cost tracked GOP *duration*, not
size. The pure-Rust Opus decoder ran at ~0.76× real-time in WASM (2.9× natively
against libopus's ~200×). Below real-time is structural: decode-ahead cannot
hide work that outlasts the playback it hides behind.

Opus now goes exclusively to the browser's WebCodecs `AudioDecoder`; the WASM
decoder only hands raw packets over. A browser without `AudioDecoder` gets
silent Opus (surfaced in the details overlay). FLAC is decoded by the browser
via `AudioContext.decodeAudioData()`. **Do not move Opus decode back into
WASM.**

## 7. Streaming decode residency: bounded sliding window

**Before.** The streaming path decoded a whole GOP into one buffer, handed it
to JS, and held up to two such buffers (active + decode-ahead). At 800×600
(255 frames/GOP):

| phase | time / size |
|---|---|
| WASM decode | 686 ms |
| copy-out of WASM memory | 269 ms |
| **total GOP-boundary stall** | **1228 ms** |
| decoded RGBA for one GOP | **466.9 MiB** |

**After.** `GopStreamDecoder::resume()` (`zmbc-core`) and the WASM
`open_gop_stream` / `stream_next_batch` / `close_gop_stream` surface deliver a
GOP's frames a batch at a time. `Decoder` keeps a single window of
`WINDOW_FRAMES = 16` frames, refilled by `BATCH_FRAMES = 8`-frame
`nextFrameBatch` round trips when it drops to half. Worst-case residency is
`WINDOW_FRAMES + 3 × BATCH_FRAMES + 1 = 41` frames (window, one batch in
flight, the WASM scratch batch, evicted buffers awaiting hand-back, one cached
frame) — ≈ 75 MiB at 800×600, independent of GOP length.

### Measured (live e2e specs, 800×600 fixture)

- **Decoded residency** (`tests/decoded-residency.spec.ts`, F1 overlay
  "Decoded buf." row): peak **29.3 MiB** = `WINDOW_FRAMES × 1.83 MiB`, a ~15.9×
  reduction from 466.9 MiB. The overlay row covers only the main-thread window,
  not the worker-side transients counted in the 75 MiB bound.
- **GOP-boundary stall** (`tests/audio-boundary-glitch.spec.ts`, real Opus
  capture, 30 s): 0 stalls, 0 audio-prefetch misses. The boundary's audio path
  must use the prefetched audio (`skipAudio`) rather than re-decode it inline.
- **Backward-scrub-within-a-GOP latency** (`tests/backward-scrub-latency.spec.ts`,
  timed in-page from scrubber `input` to the `#info` update). A backward scrub
  behind the window re-opens the GOP and re-decodes from its keyframe:

| case | GOP 255 | GOP 128 | hybrid (keyframes at scene boundaries) |
|---|---|---|---|
| within-GOP (~11 frames re-decoded) | 44–56 ms | 44–58 ms | 45–53 ms |
| full-GOP re-decode | 376–389 ms (255 fr) | 190–212 ms (128 fr) | 346–348 ms (255 fr) |
| scene-boundary re-decode | 307 ms (210 fr) | — | 29–33 ms (5 fr) |

  The spec asserts < 1 s (within-GOP) / < 2 s (full-GOP) and requires a fresh
  `open blk#` trace line per scrub so a cache hit cannot pass as a re-open.
  Full-GOP latency tracks the re-decoded frame count. Occasional single-rep
  outliers (~2× median) were traced to main-thread scheduling/GC, not the
  re-open path; the ceilings leave ~10× headroom.

### GOP size and keyframe placement

- Halving the GOP (128 frames) halves full-GOP scrubs and cold start, but on
  keyframe-dominated content costs file size (+43 % on the test capture: every
  extra GOP is another ~450 KB keyframe).
- `--force-keyframe <FRAME>` (repeatable) aligns keyframes to scene/loop
  boundaries. The keyframe interval restarts after every GOP, so forced
  keyframes sparser than the interval displace the grid rather than adding
  GOPs: on the test capture the same 12 keyframes re-aligned cost −1.8 % size
  and made scene-boundary scrubs 10× faster. Denser-than-interval placements
  do pay roughly one mean keyframe each.

### Forward-play boundary cost

Playing the 800×600 fixture (255-frame GOPs, ~1 MiB blocks) for 38 s:

- **`open blk#`: 4.4–13.7 ms** steady state (cold start 64 ms). Zero non-cache
  requests in the run; the cost is the worker round trip and stream open.
- **`boundary →` pull-to-target: 15–41 ms** — one `nextFrameBatch` round trip.

The WASM `open_gop_stream` call itself is ~70–85 % whole-GOP zstd decompress
(≈0.35–0.5 ms per 100 KiB compressed); allocation and zeroing of the ~18.5 MiB
of decoder + stream scratch costs only ~0.5–2 ms. A persistent stream handle
would save ~1–2 ms; pre-opening the next GOP is the only lever that removes the
decompress from the critical path, at the cost of a second resident stream
(~20–25 MiB at 800×600) and WASM restructuring. Not taken: 8/9 boundaries
already stay under the 40 ms `STALL_WARN_MS` threshold.

Deeper GOP batching (`?gops=4`) under a throttled link (RTT 25 ms, 0.3 and
0.8 MiB/s) showed 0 steady-state stalls with either policy — the 2-GOP lead
already covers the transfer. Batching depth saves request count, not
throughput; a link slower than the file's average bitrate stalls regardless.

### Initial read sized from the fetch policy

Deep batching originally regressed cold start (blk#0 open 2.6 s → 8.5 s at
`?gops=4`, 0.3 MiB/s) because the first post-initial batch had to land before
playback could open the first GOP. `ZmbcRemoteFile.open()` now takes the full
fetch policy: after parsing the at-start ZIDX index it extends the initial
read to the end of the `minUndecodedGops`-th GOP, clamped to `[floor, cap]`
and EOF — one floor-sized request, then at most one exact tail request.
The GOP-span walk is shared with the batch planner (`planGopBatchEnd`), so the
two cannot disagree. Unit-tested in `decoder-remote.test.ts`.

| combo (0.3 MiB/s, RTT 25 ms) | cold start (open blk#0) before → after |
|---|---|
| GOP 255, default | 2566 → 33 ms |
| GOP 255, `?gops=4` | 8497 → 31 ms |
| GOP 128, default | 1281 → 36 ms |
| GOP 128, `?gops=4` | 5168 → 31 ms |

The wait moved into "Loading" (behind the spinner); each byte range is
downloaded exactly once. `_initialChunk` grows to at most the cap (8 MiB).

**Trade-off.** A backward scrub behind the window cannot resume mid-GOP; it
re-opens the GOP and re-decodes forward from the keyframe. Forward playback and
forward seeks within the open GOP are unaffected.

## 8. Future opportunities

1. **Threaded thumbnail extraction.** `browse.ts` decodes thumbnails without a
   worker; a shared worker pool could parallelise the browse grid.
2. **Pre-open the next GOP** (see §7) if boundary cost ever matters more than
   residency — this is also the fix for Firefox's slower GOP boundaries (see
   Playback pacing).
3. **WASM threads + `SharedArrayBuffer`** to decode several GOPs in parallel
   with zero-copy output.
4. **One request per AV1 cluster — landed for indexed clusters.**
   `Av1MkvPlayer.pump()` used to read a Matroska `Cluster` in two range
   requests: a 64-byte window at the element offset (`ELEMENT_HEADER_BYTES`,
   `readElementAt`) to learn the element's id and size, then the payload. The
   size is derivable from the `Cues` index read at open — every `MkvCue.offset`
   is a `Cluster` *element* offset (`mkv-demux.ts`), so two adjoining cues
   bracket a whole cluster — and `readClusterInSpan()` now reads that span once
   and parses the header out of the same buffer. A file with `N` indexed
   clusters costs `N-1` probes fewer and one RTT less per seek. What still
   probes: the cluster after the last cue (a single cue does not bound it —
   spanning to end-of-object would fetch every remaining cluster of a file
   whose index names only its first), a cue that points *inside* a cluster (a
   muxer packing several keyframes into one), a file with no `Cues`, and
   unknown-size clusters. A written cluster index — offset *and* size per
   cluster, the `.zmbc` ZIDX shape — would remove the rest, as would a sliding
   read-ahead window, which trades the per-cluster byte bound for fewer
   requests and over-reads at seeks.

---

## Pi 4 render path

The render half of the pipeline — from "the decoder handed us an RGBA frame" to
"the picture is on the glass" — tuned for low-end GPUs after playback on a
Raspberry Pi 4 rendered too slowly. Proposals 3.1–3.5 are landed and
unit-tested (`renderer.test.ts`); 3.6 is open pending Pi measurements. None of
the landed changes alters what is drawn. The figures below are derived from the
source and the hardware's published characteristics, not measured on a Pi; the
instrumentation exists so they can be confirmed or discarded.

### Instrumentation

`Renderer` (`frontend/zmbc-web-player-shared/src/renderer.ts`) carries a
`timing: RenderTiming` field updated on every `uploadFrame()`:

| Field | What it times |
|---|---|
| `uploadMs` | the texture upload call (driver-side copy of the whole frame) |
| `drawMs` | `draw()` — canvas reconcile plus the shader passes |

Both are **main-thread wall time, not GPU time** (GPU timer queries are not
exposed by the target browsers). The play loop measures the other half:
`_measurePresentation()` in `watch.ts` and `simple-player.ts` records
upload-start → next `requestAnimationFrame`, the closest portable measure of
upload-to-glass, sampling one frame at a time so it cannot become part of what
it measures.

The details overlay (**F1 → Performance**) shows **Render**, **Present** and
**Frame budget** as `last · mean · p95`. Frame budget is
`mean(decode) + mean(render)` as a percentage of one frame interval: amber from
75 %, red from 100 % (past 100 % playback cannot be sustained).

`perf-console.ts` emits the same numbers to the console, **on by default**
(`?perf=0` silences it): a one-time session profile (GPU, max texture, video
format, audio path, decoder mode, output size and scale factor) and a rolling
summary every 5 s while playing:

```
[zmbc perf] f=179 | decode 0.2/0.4/2.6 | render 0.2/0.2/0.3 | present 25.7/21.3/32.2 |
            budget 3% of 16.7ms | gop 8x p95 3ms | net 26KB/s | cache 8b q16
```

Latencies are `last/mean/p95` ms; stalls and silent GOPs are shouted in caps.

**Reading a session:** if Frame budget is under 100 % but playback stutters,
look at **Present** — far above Render means the compositor or fragment shader
is the bottleneck (3.1, 3.2). If **Render** dominates, it is the texture upload
(3.3, 3.4). If **Decode** dominates, the problem is in the codec, not here.

### 3.1 Integer-scale case takes a one-tap shader — landed

The default two-pass sharp-bilinear shader runs four texture taps per fragment
(~8.3 M fetches per 1080p frame), and fragment cost tracks *output* pixels, so
it grows with the display, not the video. At an exact integer scale its blend
weight is zero everywhere and all four taps return the same texel — the output
equals plain NEAREST.

`Renderer._isIntegerScale(cw, ch)` gates it: with no CRT preset and an integer
multiple on each axis (not necessarily equal, e.g. 4:3 PAR at 5×/6×), `draw()`
binds the one-tap NEAREST program. The identity proof is in the method's doc
comment. `padding` mode uses the shader only when its canvas is not such a
multiple. The CRT tier is a single pass from the video texture; CRT Deluxe
compiles on first use and costs an extra canvas-sized pass plus a 25-tap bloom
— not recommended on a Pi.

Useful A/B: scaling mode `padding` forces the one-tap path at every scale. If
it is dramatically cheaper than two-pass at a fractional size, the fragment
shader is confirmed as the bottleneck.

### 3.2 Ask the compositor for less — landed

The WebGL context is created with `{ alpha: false, depth: false,
stencil: false, antialias: false, preserveDrawingBuffer: false }`. An opaque
canvas lets the compositor blit instead of blend, and no depth buffer is
allocated/resolved per frame on a tiled GPU. Asserted by a test that captures
the attributes passed to `getContext`.

`desynchronized: true` is deliberately **not** set: it can tear. It belongs
behind a player preference, judged by the Present number (open).

### 3.3 Texture overwrite instead of respecify — landed

`uploadFrame` calls `texSubImage2D` when the frame matches the last upload's
dimensions (`_texW`/`_texH`) and `texImage2D` only on the first upload and on a
dimension change (multi-resolution files). Writing a smaller frame into old
storage would leave stale pixels at the edges; that guard has its own test.
The saving is driver-dependent; `uploadMs` measures it directly.

### 3.4 No forced layout on every frame — landed

`draw()` used to measure the parent box (`getComputedStyle`, `clientWidth`)
every frame, forcing style/layout. The fit is now memoized in `_fitCache` and
recomputed only on `resize()` / `invalidateFit()`, a `ResizeObserver` on the
parent, or a DPR change (compared against `_fitCacheDpr`; zoom changes device
pixels without a resize event). Without a `ResizeObserver` (jsdom) the renderer
measures every frame — slower but never stale. Assigning `canvas.width/height`
clears the drawing buffer, so the reconcile still runs ahead of the draw;
caching only skips the measurement.

### 3.5 Per-frame DOM writes in `showFrame` trimmed — landed

`watch.ts` looks up the scrubber and info elements once (`_scrubberEl()`,
`_infoEl()`, lazily) and writes the visible timecode only when it changes
(`_lastTimecode`) — at 30 fps that drops ~29 of every 30 `textContent` writes.
`data-frame` still updates every frame because e2e specs and the overlay read
it.

### 3.6 Decouple render cadence from decode cadence — open

`loop()` runs at rAF rate; `showFrame` awaits the decode, then uploads and
draws, so decode and present are serialized on the main thread and a slow
decode drops the frame. If Pi numbers show Decode and Render each comfortably
inside the budget while Present is not, the fix is a ready-frame slot filled by
decode and presented from the rAF callback. It is the largest change here and
the only one that can affect A/V sync — do not start it without measurements.

### Already correct — do not "optimize" backwards

- Uniform locations are cached per program.
- The decode worker recycles and transfers frame buffers (reused only at a
  matching frame size — the correct guard for multi-res).
- Shader objects are deleted after linking.
- The FBO path is only taken with a CRT preset, and a failed creation is not
  retried per frame.
- `dispose()` releases every GL object and force-loses the context, so repeated
  watch-page visits do not exhaust the browser's context cap.
- The details overlay does nothing per frame while closed, and updates
  incrementally while open.

### Open items

1. Measure on a Pi 4 (F1 → Performance) at the resolution that stutters.
2. Run the 3.1 `padding` A/B at a fractional size.
3. Decide on `desynchronized` (3.2) behind a preference.
4. 3.6, only if the numbers call for it.

---

## Playback pacing

Symptom: periodic hiccups, worse in Firefox. Not a Firefox bug and not the
network — effective throughput was identical in both browsers.

**Mechanism.** `loop()` advanced exactly one frame per tick however many
intervals had elapsed, then re-based its clock as if on time, so every late
tick left the picture permanently one frame behind. Once picture and audio
drifted past `MAX_AV_DRIFT_FRAMES` (3), `resyncFrame` snapped forward — never by
fewer than 4 frames, i.e. a visible lurch every 10–15 s. Firefox reaches it
sooner because its GOP-boundary p95 (24 ms vs 9 ms in Chromium) exceeds a
50 fps frame budget, but a loaded Chromium shows the same defect.

**Fix.** A late tick consumes the intervals it missed
(`wallTarget = currentFrame + 1 + catchUp`), bounded by half the resident
window (so a catch-up cannot trigger batch pulls) and clamped to the last
frame. Interleaved A/B, 25 s each: resync snaps dropped from 3–15 per run to
**0** in both Firefox and loaded Chromium.

**Telemetry: `pace-trace.ts`.** Records `late` (interval elapsed without
advancing; `warn` from two intervals), `resync` (always `warn` — the visible
symptom) and `blocked` (tick skipped because a decode was in flight).
`window.__zmbcPaceTrace()` prints a summary; `?no-pace-trace` disables it;
`paceTraceStats()` feeds the console summary and the F1 **Pacing** row.

**Open.** Firefox's boundary p95 still exceeds the budget, costing a (now
invisible) late tick per GOP crossing; pre-opening the next GOP (§7, §8) is the
fix.

**Display slower than the video.** The loop runs from `requestAnimationFrame`,
so it can never present faster than the display refreshes: 70 fps on a 60 Hz
screen must drop ~1 frame in 7 whatever the renderer does. `loop()` keeps the
median rAF gap (`paceVsyncMs`), and a skip that one refresh explains
(`isDisplayLimitedSkip`) is recorded as `display`, not `late` — shown as
"N dropped by the 60 Hz display" in the overlay, perf line and summary. The
tick grid uses the rAF callback's vsync-aligned timestamp, not
`performance.now()`, so the skips land evenly. Showing every frame needs a
70/140 Hz display.

**Caveat.** Firefox clamps `performance.now()` to 1 ms
(`privacy.reduceTimerPrecision`), vs 0.1 ms in Chromium. Sub-millisecond
figures there read as "under a millisecond"; the millisecond-scale numbers
(boundary cost, lateness, present latency) are unaffected.

---

## Memory baselines

Baselines for `frontend/zmbc-web-platform/tests/memory-regression.spec.ts`.
Its thresholds are deliberately generous (2–5× these figures) so they hold
across Chrome versions and dev vs release WASM builds; a failure means a
significant regression, not noise.

### Methodology

- Playwright, Chromium headless with `--enable-precise-memory-info`, viewport
  1280×720, DPR 1, Vite dev server.
- Metric: `performance.memory.usedJSHeapSize` (Chromium only — the spec skips
  when unavailable), read after load settles (`networkidle` + a short delay;
  ~10 s of playback for videos).
- `.zmbc` fixtures are served by `serveZmbcWithRangeSupport()` with real
  `206 Partial Content` responses, so the streaming (range-request) decoder
  path is exercised end to end.

What the metric does **not** see:

- **The decode and encode workers.** WASM decode and encode run in Web
  Workers with their own heaps; the main-thread heap shows only the page, the
  input buffers and messaging overhead.
- **Audio.** FLAC is decoded by `AudioContext.decodeAudioData()` and Opus by
  WebCodecs; their buffers (~2–4 MB for the context, a few MB for the audio
  graph) live in the browser's audio subsystem. Audio vs no-audio fixtures
  measure **identical** heap. Use Chrome's Task Manager for process RSS
  (typically 2–3× the JS heap for audio pages).
- **GPU memory.** WebGL textures (RGBA, `W × H × 4` per texture regardless of
  source format) are not in the JS heap.

### Baseline figures

| Scenario | Used JS heap | Spec threshold |
|---|---|---|
| Browse page idle (empty manifest) | 4.72 MB | 14 MB |
| Watch/player app shell, small fixture (`gop_3frames.zmbc` or `tiny_audio.zmbc`) | 9.54 MB (audio and no-audio identical) | 36 MB |
| Real 320×200 XRGB8888 + FLAC capture | ~18.3 MB | 36 MB |
| Real 320×200 RGB565 + FLAC capture | 11.4 MB | — |
| Synthetic 1280×720 RGB888, 600 frames, no audio | 11.5 MB | — |
| Seek stress (5 seeks, 30-frame audio fixture) | 0.00 MB growth | max 36 MB, final within 2 MB of start |
| Player + watch concurrently, audio | ~19–25 MB expected | 50 MB |
| Studio thumbnail grid (~16 decodes + AVIF export) + watch | ~25–35 MB expected | 60 MB |
| Encode page idle (encoder WASM loaded) | 4.13 MB | 14 MB |
| Encode page, AVI loaded (967 KB, 320×240, 120 frames) | 5.96 MB | 30 MB |
| Active encode peak (main thread only) | 7.67 MB | 40 MB |

Streaming residency is `O(pixels)`, not `O(GOP length)`: a 600-frame 1280×720
file uses less main-thread heap than a short 320×200 capture with audio.

### Decoder scratch and textures (calculated)

Per-format decoder working set (`GopStreamDecoder`, one frame at a time):

| Pixel format | Delta steady state | Keyframe transient | At 1280×720 |
|---|---|---|---|
| pal8 | 5× source framebuffer | 5× | 4.6 MB |
| RGB565 | 3× | 3× | 5.5 MB |
| RGB888 | ~2.3× | ~3× | 6.4 MB |
| XRGB8888 | 2× | ~2.75× | 7.4 MB |

WebGL textures cost `W × H × 4` each: 3.7 MB at 720p, 8.3 MB at 1080p,
33.2 MB at 4K. See `docs/ARCHITECTURE.md` §5.1 for the full peak-memory
formula. The encoder's `estimatePeakMemory()` is deliberately conservative
(4 bytes/pixel for every format).

### Catalog scale (browse grid)

Measured with `scripts/dev/stress-catalog.py --sweep … --measure`, which
multiplies a local catalog entry N× (each with its own 1280×960 thumbgrid
AVIF) and samples at the top of the grid and after scrolling every card.

Before paging, rendering every card up front grew DOM nodes linearly (~16 per
card: 16,200 at 1,000 entries) and renderer RSS to ~1.1 GB, dominated by
decoded thumbgrid cells (~4.9 MB RGBA each). The JS heap stayed flat at
~6–9 MB throughout.

With paging (`browse.ts` `BROWSE_PAGE_SIZE = 96`):

| Entries | Cards in DOM | DOM nodes | Renderer RSS (scrolled) |
|---|---|---|---|
| 1 | 1 | 220 | 144 MB |
| 50 | 50 | 1,004 | 684 MB |
| 250 | 96 | 2,450 | 723 MB |
| 1000 | 96 | 2,452 | 723 MB |

Both are flat past one page; `BROWSE_PAGE_SIZE` tunes the remaining cost.

### Not covered

- 4K playback (no fixture; projections only).
- Process-level RSS (not automatable via `performance.memory`).
