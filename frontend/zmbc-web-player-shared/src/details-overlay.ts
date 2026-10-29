/**
 * Shared HTML builder for the unified details overlay.
 *
 * Both the watch player and the simple player show the same F1-togglable
 * details overlay with sections: Video, Stream, GOP, Performance, Cache.
 * This module provides a render function that builds the DOM efficiently:
 * the static structure is created once, and only changing values are updated.
 */

import type { AudioTimelineDiagnostics } from "./audio";
import type { GopTraceStats } from "./gop-trace";
import type { PaceTraceStats } from "./pace-trace";
import { GOP_STALL_WARN_MS } from "./gop-trace";
import type { HeaderInfo } from "./decoder";
import { pixelFormatLabel, audioLabel, compressionLabel, aspectRatioLabel } from "./format-helpers";
import { escapeHtml } from "./dom";

/** Rows attributing audio gaps, appended to the Cache section.
 *
 * Only rendered when there is something to say — a healthy timeline adds no
 * rows, so the overlay stays as short as it is today during normal playback.
 * Each row maps to one known cause of audio gaps:
 *  - **A/V rate** — buffers are being resampled (context rate ≠ PCM rate).
 *  - **Late** / **Epoch drift** — GOPs arriving after their slot; the audio
 *    clock has been slid forward and the video must follow it.
 *  - **Residual** — decoded GOP lengths do not tile the media timeline.
 *  - **Dropped** — GOPs refused as duplicates or as wholly past.
 */
/** One label/value line. Shared so every section emits identical markup. */
function row(label: string, value: string): string {
  return (
    `      <div class="details-row">\n` +
    `        <span class="details-label">${label}</span>\n` +
    `        <span class="details-value">${value}</span>\n` +
    `      </div>\n`
  );
}

export function audioTimelineRows(
  d: AudioTimelineDiagnostics | undefined,
  audioOnly?: number,
): string {
  if (!d) return "";
  const rows: string[] = [];
  const warn = (s: string) => `<span style="color:#ddaa44">${s}</span>`;

  if (d.rateMismatch && d.ctxSampleRate !== null && d.bufferSampleRate !== null) {
    rows.push(row("A/V rate", warn(`${d.bufferSampleRate} → ${d.ctxSampleRate} Hz`)));
  }
  if (d.lastLateBy > 0) {
    rows.push(row("Audio late", warn(`${(d.lastLateBy * 1000).toFixed(0)} ms`)));
  }
  if (d.epochShiftTotal > 0) {
    rows.push(row("Epoch drift", warn(`${(d.epochShiftTotal * 1000).toFixed(0)} ms`)));
  }
  if (d.worstBoundaryResidual > 0) {
    rows.push(row("Residual", warn(`${(d.worstBoundaryResidual * 1000).toFixed(1)} ms`)));
  }
  if (audioOnly !== undefined && audioOnly > 0) {
    // Not a warning: this is the audio-only prefetch doing its job above the pixel ceiling.
    rows.push(row("Audio prefetch", `${audioOnly} solo`));
  }
  const drops = d.duplicateDrops + d.pastDrops + d.anchorPastEndDrops;
  if (drops > 0) {
    rows.push(
      row(
        "GOPs dropped",
        `${d.duplicateDrops} dup / ${warn(String(d.pastDrops))} past / ${d.anchorPastEndDrops} anchor`,
      ),
    );
  }
  return rows.join("");
}

/** The overlay's tab panels. */
export type DetailsOverlayTab =
  | "video"
  | "stream"
  | "gop"
  | "performance"
  | "cache"
  | "plot"
  | "memory";

/** All the data needed to render the details overlay. */
export interface DetailsOverlayData {
  header: HeaderInfo;
  /** All target platforms the production runs on (e.g. ["MS-DOS", "Amiga"]),
   *  rendered as chips in their own section above the technical ones.
   *  Optional — only the watch page populates it from the .meta.json
   *  sidecar / catalog. */
  platforms?: string[];
  dimW: number;
  dimH: number;
  frameCount: number;
  streaming: boolean;
  decoderLabel: string;
  vpW: number;
  vpH: number;
  totalGopBlocks: number;
  currentGopBlock: number;
  currentGopStartFrame: number;
  currentGopFrameCount: number;
  /** Which tab panel is active. Defaults to "video" when omitted. */
  activeTab?: DetailsOverlayTab;
  /** Rolling decode latencies (ms). Updated every frame. */
  decodeTimes: number[];
  /** Rolling renderer cost (ms): `texImage2D` upload + draw, main-thread
   *  wall time. Optional — a view that does not instrument its renderer
   *  omits it and the Render row reads "—". */
  renderTimes?: number[];
  /** Rolling presentation latency (ms): from the start of the texture upload
   *  to the compositor tick that put the frame on screen. Optional for the
   *  same reason as [`DetailsOverlayData.renderTimes`]. */
  presentTimes?: number[];
  /** Number of frames in the decode queue. Updated every frame. */
  frameQueueLen: number;
  /** Whether the last frame was a cache hit. Updated every frame. */
  cacheHit: boolean;
  /** Whether audio buffer has cached data. Updated every frame. */
  hasCachedAudio: boolean;
  /** Cached audio duration in seconds. Updated every frame. */
  cachedAudioDuration: number;
  audioContextState: AudioContextState | null;
  audioSourceActive: boolean;
  /** Timeline health from `AudioPlayer.timelineDiagnostics`. Omitted by
   *  callers that have no AudioPlayer (thumbnail/browse views). Used to
   *  attribute audio gaps. */
  audioTimeline?: AudioTimelineDiagnostics;
  /** Number of GOP blocks cached in raw-byte buffer. Updated every frame. */
  gopCacheSize: number;
  /** Total bytes of compressed GOP data in buffer. Updated every frame. */
  gopCacheBytes: number;
  /** Number of in-flight prefetch requests. Updated every frame. */
  prefetchQueueLen: number;
  /** Active streaming fetch policy (GOP depth / request floor / cap).
   *  Optional so non-player callers can omit it. */
  fetchPolicy?: { minUndecodedGops: number; minBatchFetchSize: number; maxBatchFetchBytes: number };
  /** Resident decoded RGBA in the bounded sliding window, in bytes. Updated every frame. */
  decodedQueueBytes: number;
  /** Frame batches pulled from the worker since load — the sliding
   *  window's real-activity counter, replacing the retired whole-GOP
   *  decode-ahead's launched/skipped counts. */
  batchesPulled: number;
  /** Audio-only pre-decodes that landed because the pixel ceiling had disabled
   *  the full pre-decode. Optional so non-player callers can omit it. */
  audioOnlyPreDecodes?: number;
  /** Total GOP blocks decoded (sync + background) since load. Updated every frame. */
  totalDecodedBlocks: number;
  /** Estimated network bandwidth (KB/s) from recent fetches. Updated every frame. */
  bandwidthEstimate: number;
  /** Frame currently on screen, for the position readout. Optional so
   *  non-player callers can omit it. */
  currentFrame?: number;
  /** Which decoder handles Opus. WebCodecs is the only path (the pure-Rust
   *  wasm decoder was removed — it ran below real-time, PERF.md §6);
   *  `unavailable` means this browser lacks `AudioDecoder`, so Opus is
   *  silent. */
  audioBackend?: "webcodecs" | "unavailable";
  /** Boundary health from `gopTraceStats()`. */
  gopStats?: GopTraceStats;
  /** Play-loop pacing health from `paceTraceStats()`. */
  paceStats?: PaceTraceStats;
  /** Total compressed size of the file, when known. */
  fileBytes?: number;
  /** Number of frames that were skipped/dropped (not decoded/presented). */
  missedFrames?: number;
  /** JS heap memory info (performance.memory), when available. */
  jsHeapUsed?: number;
  jsHeapTotal?: number;
  jsHeapLimit?: number;
  /** WASM linear memory info, when available. */
  wasmMemoryPages?: number;
  wasmMemoryMaxPages?: number;
  /** GOP video uncompressed bytes (for the decompressed-size bound reference). */
  gopVideoUncompressed?: number;
}

/** `h:mm:ss` / `m:ss` — seconds alone are unreadable past a minute. */
function formatDuration(seconds: number): string {
  if (!Number.isFinite(seconds) || seconds < 0) return "—";
  const s = Math.floor(seconds % 60);
  const m = Math.floor(seconds / 60) % 60;
  const h = Math.floor(seconds / 3600);
  const mm = h > 0 ? String(m).padStart(2, "0") : String(m);
  return `${h > 0 ? `${h}:` : ""}${mm}:${String(s).padStart(2, "0")}`;
}

function formatBytes(n: number): string {
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(0)} KB`;
  if (n < 1024 * 1024 * 1024) return `${(n / (1024 * 1024)).toFixed(1)} MB`;
  return `${(n / (1024 * 1024 * 1024)).toFixed(2)} GB`;
}

/** Pacing verdict: whether the picture is actually advancing one frame per
 *  frame interval, and what it did about falling behind.
 *
 *  `resyncs` is the one to read: it counts the times the audio clock snapped
 *  the picture forward, i.e. the visible jumps a viewer reports as stutter.
 *  Late ticks alone are normal on any machine. */
function formatPacing(p: PaceTraceStats | undefined): string {
  if (!p) return "—";
  // Frames the display could not show (video fps above refresh rate): not a
  // fault, so a note beside the verdict rather than part of it.
  const display =
    p.displayDrops > 0
      ? ` <span class="details-note">· ${p.displayDrops} dropped by the ` +
        `${p.displayHz.toFixed(0)} Hz display</span>`
      : "";
  if (p.late === 0 && p.resyncs === 0) {
    return `<span style="color:#44aa66">keeping up</span>${display}`;
  }
  const late = `${p.late} late`;
  if (p.resyncs === 0) {
    return `${late} <span class="details-note">(p95 ${p.p95LateMs.toFixed(0)} ms, absorbed)</span>${display}`;
  }
  return (
    `${late} · <span style="color:#dd6644">${p.resyncs} resync` +
    `</span> <span class="details-note">(${p.resyncFrames} frames skipped,` +
    ` max jump ${p.maxResyncJump})</span>${display}`
  );
}

/** Sustained decode rate implied by the rolling window, as a display string.
 *
 *  Guarded against a zero mean: a window of instantaneous decodes (a fully
 *  cached run, or a test fixture) divides to Infinity, which rendered as
 *  "Infinity fps". Fewer than two samples is not yet a rate. */
function decodeFpsEstimate(decodeTimes: readonly number[]): string {
  if (decodeTimes.length < 2) return "-";
  const mean = decodeTimes.reduce((a, b) => a + b, 0) / decodeTimes.length;
  return mean > 0 ? (1000 / mean).toFixed(1) : "-";
}

/** `last · mean · p95` over a rolling latency window, in ms.
 *
 *  The mean alone hides exactly the behaviour that makes a player feel
 *  broken on slow hardware: a run that is fine on average but spikes past
 *  the frame budget every GOP. p95 over the same window surfaces that
 *  without a full histogram. Returns an em dash for an empty window rather
 *  than `0.0`, so "not measured" never reads as "instant". */
export function formatLatencyStats(samples: readonly number[] | undefined): string {
  if (!samples || samples.length === 0) return "—";
  const last = samples[samples.length - 1];
  const mean = samples.reduce((a, b) => a + b, 0) / samples.length;
  // Sort a copy: the caller's array is the live rolling window.
  const sorted = [...samples].sort((a, b) => a - b);
  // Nearest-rank p95, clamped so a 1-sample window reports that sample.
  const p95 = sorted[Math.min(sorted.length - 1, Math.ceil(sorted.length * 0.95) - 1)];
  return `${last.toFixed(1)} ms · mean ${mean.toFixed(1)} · p95 ${p95.toFixed(1)}`;
}

/** Mean of a rolling window, or `null` for an empty one. */
function meanOf(samples: readonly number[] | undefined): number | null {
  if (!samples || samples.length === 0) return null;
  return samples.reduce((a, b) => a + b, 0) / samples.length;
}

/** The per-frame budget verdict: how much of one frame interval the decode
 *  and render legs consume together. Over 100% the player cannot sustain
 *  playback and will drop frames — the single number worth reading first on
 *  a Raspberry Pi. */
function formatFrameBudget(data: DetailsOverlayData): string {
  const fps = data.header.framerate_den > 0
    ? data.header.framerate_num / data.header.framerate_den
    : 0;
  if (fps <= 0) return "—";
  const budgetMs = 1000 / fps;
  const decodeMean = meanOf(data.decodeTimes);
  const renderMean = meanOf(data.renderTimes);
  if (decodeMean === null && renderMean === null) return "—";
  const usedMs = (decodeMean ?? 0) + (renderMean ?? 0);
  const pct = (usedMs / budgetMs) * 100;
  // Colour only when there is something to flag. A healthy budget is the
  // common case and colouring it green would make the overlay a wall of
  // green that nothing stands out against.
  const body = `${pct.toFixed(0)}%`;
  const marked =
    pct >= 100 ? `<span style="color:#dd6644">${body}</span>`
    : pct >= 75 ? `<span style="color:#ddaa44">${body}</span>`
    : body;
  return `${marked} <span class="details-note">of ${budgetMs.toFixed(1)} ms</span>`;
}


/**
 * DOM-based renderer for the details overlay.
 * Creates the DOM structure once, then updates only changing values.
 */
export class DetailsOverlayRenderer {
  private container: HTMLElement | null = null;
  private elements: Map<string, HTMLElement> = new Map();
  private lastData: DetailsOverlayData | null = null;

  /** Build the overlay DOM once, then hand every later call to
   *  [`DetailsOverlayRenderer.update`], which touches only the values that
   *  changed. The full build goes through [`buildDetailsOverlayHTML`] so the
   *  markup has exactly one definition — the pure builder is also what the
   *  test suite asserts against. */
  render(container: HTMLElement, data: DetailsOverlayData): void {
    if (this.container === container && this.lastData) {
      this.update(data);
      return;
    }

    this.container = container;
    container.innerHTML = buildDetailsOverlayHTML(data);
    this.cacheElements();
    this.lastData = { ...data };
  }

  /** Index every `dov-*` element once per full build, so the per-frame
   *  [`DetailsOverlayRenderer.update`] costs a Map lookup instead of a DOM
   *  query. Tab buttons and panels are deliberately NOT cached: only
   *  [`DetailsOverlayRenderer.setActiveTab`] touches them, and it runs on a
   *  click rather than on a frame. */
  private cacheElements(): void {
    this.elements.clear();
    if (!this.container) return;
    this.container.querySelectorAll<HTMLElement>("[id^='dov-']").forEach((el) => {
      this.elements.set(el.id, el);
    });
  }

  /** Update only the values that changed since last render. */
  update(data: DetailsOverlayData): void {
    if (!this.lastData) {
      // First time, do full render
      if (this.container) this.render(this.container, data);
      return;
    }

    const fps = data.header.framerate_den > 0
      ? data.header.framerate_num / data.header.framerate_den
      : 0;
    const durationSec = fps > 0 ? data.frameCount / fps : 0;
    const posSec = fps > 0 && data.currentFrame !== undefined ? data.currentFrame / fps : null;
    const g = data.gopStats;

    // Helper to update element text content
    const setText = (id: string, value: string | number) => {
      const el = this.elements.get(id);
      if (el && el.textContent !== String(value)) {
        el.textContent = String(value);
      }
    };

    const setHtml = (id: string, html: string) => {
      const el = this.elements.get(id);
      if (el && el.innerHTML !== html) {
        el.innerHTML = html;
      }
    };

    const fpsEstimate = decodeFpsEstimate(data.decodeTimes);

    // Update frequently changing values
    setText("dov-resolution", `${data.dimW} × ${data.dimH}${data.header.width !== data.dimW || data.header.height !== data.dimH ? ` (max ${data.header.width}×${data.header.height})` : ""}`);
    setText("dov-framerate", `${data.header.framerate_num} / ${data.header.framerate_den} (${(data.header.framerate_num / data.header.framerate_den).toFixed(4)} Hz)`);
    setText("dov-aspect", aspectRatioLabel(data.header.display_aspect_ratio));
    setText("dov-pixel-format", pixelFormatLabel(data.header.pixel_format));
    setText("dov-video-codec", `ZMBC / ${compressionLabel(data.header.compression)} (${pixelFormatLabel(data.header.pixel_format)})`);
    setText("dov-compression", compressionLabel(data.header.compression));
    setText("dov-audio", data.header.audio_codec !== 0
      ? `${audioLabel(data.header.audio_codec)} · ${data.header.audio_channels}ch · ${data.header.audio_sample_rate} Hz · ${data.header.audio_bits_per_sample} bit`
      : "None");
    setText("dov-frames", String(data.frameCount));
    setText("dov-duration", formatDuration(durationSec) + (posSec !== null ? ` at ${formatDuration(posSec)}` : ""));
    setText("dov-mode", data.streaming ? "Streaming (range-request)" : "Full-file");
    setText("dov-decoder", data.decoderLabel);
    setText("dov-viewport", `${data.vpW} × ${data.vpH} px`);
    setText("dov-gop-block", `${data.currentGopBlock + 1} / ${data.totalGopBlocks}`);
    setText("dov-gop-range", `${data.currentGopStartFrame + 1}–${data.currentGopStartFrame + data.currentGopFrameCount} (${data.currentGopFrameCount} frames)`);
    setText("dov-decode", data.decodeTimes.length > 0 ? data.decodeTimes[data.decodeTimes.length - 1].toFixed(1) + " ms" : "—");
    setText("dov-decode-rate", `${fpsEstimate} fps vs ${fps.toFixed(2)} needed`);
    setText("dov-render", formatLatencyStats(data.renderTimes));
    setText("dov-present", formatLatencyStats(data.presentTimes));
    setHtml("dov-frame-budget", formatFrameBudget(data));
    setHtml("dov-pacing", formatPacing(data.paceStats));
    setText("dov-samples", String(data.decodeTimes.length));
    setText("dov-dropped-frames", String(data.missedFrames ?? 0));
    setText("dov-frame-buf", String(data.frameQueueLen));
    setText("dov-decoded-buf", `${(data.decodedQueueBytes / (1024 * 1024)).toFixed(1)} MB`);
    setText("dov-batches", String(data.batchesPulled));
    setText("dov-blocks-decoded", String(data.totalDecodedBlocks));
    setText("dov-gop-cache", `${data.gopCacheSize} blocks (${(data.gopCacheBytes / 1024).toFixed(0)} KB)`);
    setText("dov-prefetch", `${data.prefetchQueueLen} in-flight`);
    setText("dov-bandwidth", data.bandwidthEstimate > 0 ? `${(data.bandwidthEstimate / 1024).toFixed(0)} KB/s` : '—');
    setText("dov-cache-hit", data.cacheHit ? '✓ hit' : 'miss');
    setText("dov-buf-dur", data.cachedAudioDuration > 0 ? `${data.cachedAudioDuration.toFixed(1)} s` : "—");
    setText("dov-audio-ctx", data.audioContextState ?? "—");
    setText("dov-audio-src", data.audioSourceActive ? 'active' : "idle");

    // Update memory tab
    const perfMem = (performance as any).memory;
    if (perfMem) {
      setText("dov-js-heap-used", perfMem.usedJSHeapSize !== undefined ? formatBytes(perfMem.usedJSHeapSize) : "—");
      setText("dov-js-heap-total", perfMem.totalJSHeapSize !== undefined ? formatBytes(perfMem.totalJSHeapSize) : "—");
      setText("dov-js-heap-limit", perfMem.jsHeapSizeLimit !== undefined ? formatBytes(perfMem.jsHeapSizeLimit) : "—");
    }
    // WASM memory from decoder
    if (data.wasmMemoryPages !== undefined) {
      setText("dov-wasm-pages", `${data.wasmMemoryPages} (${(data.wasmMemoryPages * 65536 / 1024 / 1024).toFixed(1)} MB)`);
    }
    if (data.wasmMemoryMaxPages !== undefined) {
      setText("dov-wasm-max-pages", `${data.wasmMemoryMaxPages} (${(data.wasmMemoryMaxPages * 65536 / 1024 / 1024).toFixed(1)} MB)`);
    }
    if (data.gopVideoUncompressed !== undefined) {
      setText("dov-gop-video-uncompressed", formatBytes(data.gopVideoUncompressed));
    }
    setText("dov-decoded-buf-mem", `${(data.decodedQueueBytes / (1024 * 1024)).toFixed(1)} MB`);
    setText("dov-gop-cache-mem", `${data.gopCacheSize} blocks (${(data.gopCacheBytes / 1024).toFixed(0)} KB)`);

    // Update more complex elements
    if (data.header.audio_codec === 2 && data.audioBackend) {
      const el = this.elements.get("dov-audio-buf");
      if (el) {
        el.innerHTML = data.hasCachedAudio
          ? `<span style="color:#44aa66">✓ ${audioLabel(data.header.audio_codec)}</span>`
          : "—";
      }
    }

    // Update GOP section
    if (this.lastData.totalGopBlocks !== data.totalGopBlocks ||
        this.lastData.currentGopBlock !== data.currentGopBlock ||
        this.lastData.currentGopStartFrame !== data.currentGopStartFrame ||
        this.lastData.currentGopFrameCount !== data.currentGopFrameCount) {
      setText("dov-gop-block", `${data.currentGopBlock + 1} / ${data.totalGopBlocks}`);
      setText("dov-gop-range", `${data.currentGopStartFrame + 1}–${data.currentGopStartFrame + data.currentGopFrameCount} (${data.currentGopFrameCount} frames)`);
    }

    // Update boundary section if gopStats changed
    if (g && g.boundaries > 0 && (!this.lastData.gopStats || 
        this.lastData.gopStats!.boundaries !== g.boundaries ||
        this.lastData.gopStats!.meanMs !== g.meanMs ||
        this.lastData.gopStats!.p95Ms !== g.p95Ms ||
        this.lastData.gopStats!.maxMs !== g.maxMs ||
        this.lastData.gopStats!.stalls !== g.stalls ||
        this.lastData.gopStats!.swaps !== g.swaps ||
        this.lastData.gopStats!.silentGops !== g.silentGops ||
        this.lastData.gopStats!.streamErrors !== g.streamErrors)) {
      const el = this.elements.get("dov-gop-boundary");
      if (el) {
        // Rebuild boundary section
        const boundaryHtml = `
    <div class="details-section">
      <div class="details-section-title">GOP boundaries</div>
${row("Crossed", `${g.boundaries}`)}${row(
      "Cost",
      `mean ${g.meanMs.toFixed(1)} ms · p95 ${g.p95Ms.toFixed(1)} ms · max ${g.maxMs.toFixed(0)} ms`,
    )}${row(
      "Stalls",
      g.stalls > 0
        ? `<span style="color:#ddaa44">${g.stalls} over ${GOP_STALL_WARN_MS} ms</span>`
        : "none",
    )}${row(
      "Served by",
      `<span style="color:#44aa66">${g.swaps} pre-decoded</span>${
        g.syncDecodes > 0 ? ` · <span style="color:#ddaa44">${g.syncDecodes} synchronous</span>` : ""
      }`,
    )}${g.silentGops > 0 ? row("Silent GOPs", `<span style="color:#dd6644">${g.silentGops}</span>`) : ""}${g.streamErrors > 0 ? row("Stream errors", `<span style="color:#dd6644">${g.streamErrors}</span>`) : ""}
    </div>`;
        el.innerHTML = boundaryHtml;
      }
    }

    // Update audio timeline
    if (data.audioTimeline) {
      const timelineHtml = audioTimelineRows(data.audioTimeline, data.audioOnlyPreDecodes);
      const el = this.elements.get("dov-audio-timeline");
      if (el && el.innerHTML !== timelineHtml) {
        el.innerHTML = timelineHtml;
      }
    }

    // Update AV1 decode row if needed
    if (this.lastData.header.audio_codec === 2 && data.audioBackend) {
      const el = this.elements.get("dov-audio-decode");
      if (el && el.innerHTML !== (
        data.audioBackend === "webcodecs"
          ? `<span style="color:#44aa66">WebCodecs (native)</span>`
          : `<span style="color:#dd6644">unavailable — no AudioDecoder</span>`
      )) {
        el.innerHTML = data.audioBackend === "webcodecs"
          ? `<span style="color:#44aa66">WebCodecs (native)</span>`
          : `<span style="color:#dd6644">unavailable — no AudioDecoder</span>`;
      }
    }

    this.lastData = { ...data };
  }

  /** Update the active tab.
   *
   *  The callback parameters are deliberately NOT named `tab`: shadowing the
   *  argument made every comparison `Element === string`, so no button or
   *  panel ever matched and the switcher silently did nothing. */
  setActiveTab(tab: string): void {
    if (!this.container) return;
    const apply = (el: Element): void => {
      el.classList.toggle("active", el.getAttribute("data-tab") === tab);
    };
    this.container.querySelectorAll(".details-tab").forEach(apply);
    this.container.querySelectorAll(".details-tab-panel").forEach(apply);
  }

  /** Drop the memo so the next [`DetailsOverlayRenderer.render`] rebuilds the
   *  markup instead of patching values. Needed whenever something outside the
   *  per-frame value set has to change — INPUT `value=` attributes, a section
   *  appearing or disappearing — which the incremental path does not cover. */
  invalidate(): void {
    this.lastData = null;
  }

  destroy(): void {
    this.container = null;
    this.elements.clear();
    this.lastData = null;
  }
}

/** Build the complete overlay markup from structured data.
 *
 *  Pure: no DOM reads, no globals — which is why it is the surface the test
 *  suite asserts against. [`DetailsOverlayRenderer`] calls it once per
 *  container and then patches individual values in place; a per-frame
 *  innerHTML rebuild of this much markup is precisely what makes the overlay
 *  expensive on low-end hardware. */
export function buildDetailsOverlayHTML(data: DetailsOverlayData): string {
    const h = data.header;
    const fps = data.header.framerate_num / data.header.framerate_den;
    const durationSec = fps > 0 ? data.frameCount / fps : 0;
    const posSec = fps > 0 && data.currentFrame !== undefined ? data.currentFrame / fps : null;
    const g = data.gopStats;

    // Helper functions
    const ok = (t: string) => `<span style="color:#44aa66">${t}</span>`;
    const warn = (t: string) => `<span style="color:#ddaa44">${t}</span>`;
    const bad = (t: string) => `<span style="color:#dd6644">${t}</span>`;

    const fpsEstimate = decodeFpsEstimate(data.decodeTimes);

    const decodeLast = data.decodeTimes.length > 0
      ? data.decodeTimes[data.decodeTimes.length - 1]
      : 0;

    const sizeRow = data.fileBytes ? `      <div class="details-row">
          <span class="details-label">File size</span>
          <span class="details-value">${formatBytes(data.fileBytes)}</span>
        </div>` : "";

  const bitrateRow = data.fileBytes && durationSec > 0
    ? `      <div class="details-row">
          <span class="details-label">Bitrate</span>
          <span class="details-value">${((data.fileBytes * 8) / durationSec / 1000).toFixed(0)} kbps</span>
        </div>` : "";

  const boundarySection = (() => {
    if (!g || g.boundaries === 0) return "";
    return `
    <div class="details-section">
      <div class="details-section-title">GOP boundaries</div>
${row("Crossed", `${g.boundaries}`)}${row(
      "Cost",
      `mean ${g.meanMs.toFixed(1)} ms · p95 ${g.p95Ms.toFixed(1)} ms · max ${g.maxMs.toFixed(0)} ms`,
    )}${row(
      "Stalls",
      g.stalls > 0
        ? `<span style="color:#ddaa44">${g.stalls} over ${GOP_STALL_WARN_MS} ms</span>`
        : "none",
    )}${row(
      "Served by",
      `${`<span style="color:#44aa66">${g.swaps} pre-decoded</span>`}${
        g.syncDecodes > 0 ? ` · <span style="color:#ddaa44">${g.syncDecodes} synchronous</span>` : ""
      }`,
    )}${g.silentGops > 0 ? `<div class="details-row">
        <span class="details-label">Silent GOPs</span>
        <span class="details-value" style="color:#dd6644">${g.silentGops}</span>
      </div>` : ""}${g.streamErrors > 0 ? `<div class="details-row">
        <span class="details-label">Stream errors</span>
        <span class="details-value" style="color:#dd6644">${g.streamErrors}</span>
      </div>` : ""}
    </div>`;
  })();

  const sizeRowHtml = sizeRow;
  const bitrateRowHtml = bitrateRow;

  // Build the HTML
  return `
    ${data.platforms && data.platforms.length > 0 ? `
    <div class="details-section">
      <div class="details-section-title">Platforms</div>
      <div class="details-platform-chips">
        ${[...new Set(data.platforms)].map((p) => `<span class="details-platform-chip">${escapeHtml(p)}</span>`).join("")}
      </div>
    </div>
    ` : ""}
    <div class="details-tabs">
      <div class="details-tab-bar">
        ${(
          [
            ["video", "Video"],
            ["stream", "Stream"],
            ...(data.totalGopBlocks > 1 ? [["gop", "GOP"]] : []),
            ["performance", "Performance"],
            ["cache", "Cache"],
            ["memory", "Memory"],
            ["plot", "Plot"],
          ] as [string, string][]
        ).map(
          ([tab, label]) =>
            `<button class="details-tab${(data.activeTab ?? "video") === tab ? " active" : ""}" data-tab="${tab}">${label}</button>`,
        ).join("")}
      </div>

      <div class="details-tab-panel${(data.activeTab ?? "video") === "video" ? " active" : ""}" data-tab="video">
        <div class="details-row">
          <span class="details-label">Resolution</span>
          <span class="details-value" id="dov-resolution">${data.dimW} × ${data.dimH}${data.header.width !== data.dimW || data.header.height !== data.dimH ? ` <span class="details-note">(max ${data.header.width}×${data.header.height})</span>` : ""}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Framerate</span>
          <span class="details-value" id="dov-framerate">${data.header.framerate_num} / ${data.header.framerate_den} (${(data.header.framerate_num / data.header.framerate_den).toFixed(4)} Hz)</span>
        </div>
        <div class="details-row">
          <span class="details-label">Aspect ratio</span>
          <span class="details-value" id="dov-aspect">${aspectRatioLabel(data.header.display_aspect_ratio)}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Pixel format</span>
          <span class="details-value" id="dov-pixel-format">${pixelFormatLabel(data.header.pixel_format)}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Video codec</span>
          <span class="details-value" id="dov-video-codec">ZMBC / ${compressionLabel(data.header.compression)} (${pixelFormatLabel(data.header.pixel_format)})</span>
        </div>
        <div class="details-row">
          <span class="details-label">Compression</span>
          <span class="details-value" id="dov-compression">${compressionLabel(data.header.compression)}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Audio</span>
          <span class="details-value" id="dov-audio">${data.header.audio_codec !== 0
            ? `${audioLabel(data.header.audio_codec)} · ${data.header.audio_channels}ch · ${data.header.audio_sample_rate} Hz · ${data.header.audio_bits_per_sample} bit`
            : "None"}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Frames</span>
          <span class="details-value" id="dov-frames">${data.frameCount}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Duration</span>
          <span class="details-value" id="dov-duration">${formatDuration(durationSec)}${posSec !== null ? ` <span class="details-note">at ${formatDuration(posSec)}</span>` : ""}</span>
        </div>
        ${sizeRowHtml}${bitrateRowHtml}
      </div>

      <div class="details-tab-panel${(data.activeTab ?? "video") === "stream" ? " active" : ""}" data-tab="stream">
        <div class="details-row">
          <span class="details-label">Mode</span>
          <span class="details-value" id="dov-mode">${data.streaming ? "Streaming (range-request)" : "Full-file"}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Decoder</span>
          <span class="details-value" id="dov-decoder">${data.decoderLabel}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Viewport</span>
          <span class="details-value" id="dov-viewport">${data.vpW} × ${data.vpH} px</span>
        </div>
      </div>

      ${data.totalGopBlocks > 1 ? `
      <div class="details-tab-panel${data.activeTab === "gop" ? " active" : ""}" data-tab="gop">
        <div class="details-row">
          <span class="details-label">Block</span>
          <span class="details-value" id="dov-gop-block">${data.currentGopBlock + 1} / ${data.totalGopBlocks}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Frame range</span>
          <span class="details-value" id="dov-gop-range">${data.currentGopStartFrame + 1}–${data.currentGopStartFrame + data.currentGopFrameCount} (${data.currentGopFrameCount} frames)</span>
        </div>
        <div id="dov-gop-boundary">${boundarySection}</div>
      </div>
      ` : ""}

      <div class="details-tab-panel${(data.activeTab ?? "video") === "performance" ? " active" : ""}" data-tab="performance">
        <div class="details-row">
          <span class="details-label">Decode</span>
          <span class="details-value" id="dov-decode">${decodeLast.toFixed(1)} ms</span>
        </div>
        <div class="details-row">
          <span class="details-label">Decode rate</span>
          <span class="details-value" id="dov-decode-rate">${fpsEstimate} fps <span class="details-note">vs ${(data.header.framerate_num / data.header.framerate_den).toFixed(2)} needed</span></span>
        </div>
        <div class="details-row">
          <span class="details-label">Render</span>
          <span class="details-value" id="dov-render">${formatLatencyStats(data.renderTimes)}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Present</span>
          <span class="details-value" id="dov-present">${formatLatencyStats(data.presentTimes)}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Frame budget</span>
          <span class="details-value" id="dov-frame-budget">${formatFrameBudget(data)}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Pacing</span>
          <span class="details-value" id="dov-pacing">${formatPacing(data.paceStats)}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Samples</span>
          <span class="details-value" id="dov-samples">${data.decodeTimes.length}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Dropped frames</span>
          <span class="details-value" id="dov-dropped-frames">${data.missedFrames ?? 0}</span>
        </div>
      </div>

      <div class="details-tab-panel${(data.activeTab ?? "video") === "cache" ? " active" : ""}" data-tab="cache">
        <div class="details-row">
          <span class="details-label">Frame buf.</span>
          <span class="details-value" id="dov-frame-buf">${data.frameQueueLen}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Decoded buf.</span>
          <span class="details-value" id="dov-decoded-buf">${(data.decodedQueueBytes / (1024 * 1024)).toFixed(1)} MB</span>
        </div>
        <div class="details-row">
          <span class="details-label">Batches pulled</span>
          <span class="details-value" id="dov-batches">${data.batchesPulled}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Blocks decoded</span>
          <span class="details-value" id="dov-blocks-decoded">${data.totalDecodedBlocks}</span>
        </div>
        <div class="details-row">
          <span class="details-label">GOP cache</span>
          <span class="details-value" id="dov-gop-cache">${data.gopCacheSize} blocks (${(data.gopCacheBytes / 1024).toFixed(0)} KB)</span>
        </div>
        <div class="details-row">
          <span class="details-label">Prefetch</span>
          <span class="details-value" id="dov-prefetch">${data.prefetchQueueLen} in-flight</span>
        </div>
        ${data.fetchPolicy ? `<div class="details-fetch-editor" id="fetch-policy-editor">
          <div class="details-row">
            <span class="details-label">Fetch policy</span>
            <span class="details-value" id="dov-fetch-policy">${data.fetchPolicy.minUndecodedGops} GOPs · ${(data.fetchPolicy.minBatchFetchSize / 1024).toFixed(0)} KB floor · ${(data.fetchPolicy.maxBatchFetchBytes / (1024 * 1024)).toFixed(0)} MB cap</span>
          </div>
          <div class="details-fetch-fields">
            <label class="details-fetch-label">GOPs<input type="number" id="fetch-policy-gops" min="1" max="16" step="1" value="${data.fetchPolicy.minUndecodedGops}"></label>
            <label class="details-fetch-label">Floor KB<input type="number" id="fetch-policy-floor" min="1" step="1" value="${Math.round(data.fetchPolicy.minBatchFetchSize / 1024)}"></label>
            <label class="details-fetch-label">Cap MB<input type="number" id="fetch-policy-cap" min="1" step="1" value="${Math.round(data.fetchPolicy.maxBatchFetchBytes / (1024 * 1024))}"></label>
          </div>
          <div class="details-fetch-actions">
            <button type="button" data-fetch-action="apply">Apply</button>
            <button type="button" data-fetch-action="reset">Reset</button>
          </div>
        </div>` : ""}
        <div class="details-row">
          <span class="details-label">Bandwidth</span>
          <span class="details-value" id="dov-bandwidth">${data.bandwidthEstimate > 0 ? `${(data.bandwidthEstimate / 1024).toFixed(0)} KB/s` : '—'}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Frame cache</span>
          <span class="details-value" id="dov-cache-hit">${data.cacheHit ? '<span style="color:#44aa66">✓ hit</span>' : 'miss'}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Audio buf.</span>
          <span class="details-value" id="dov-audio-buf">${data.header.audio_codec === 0
            ? "—"
            : data.hasCachedAudio
              ? `<span style="color:#44aa66">✓ ${audioLabel(data.header.audio_codec)}</span>`
              : "—"}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Buf dur.</span>
          <span class="details-value" id="dov-buf-dur">${data.cachedAudioDuration > 0 ? `${data.cachedAudioDuration.toFixed(1)} s` : "—"}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Audio ctx</span>
          <span class="details-value" id="dov-audio-ctx">${data.audioContextState ?? "—"}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Audio src</span>
          <span class="details-value" id="dov-audio-src">${data.audioSourceActive ? '<span style="color:#44aa66">active</span>' : "idle"}</span>
        </div>
        ${data.header.audio_codec === 2 && data.audioBackend ? `
        <div class="details-row">
          <span class="details-label">Audio decode</span>
          <span class="details-value" id="dov-audio-decode">${data.audioBackend === "webcodecs"
            ? `<span style="color:#44aa66">WebCodecs (native)</span>`
            : `<span style="color:#dd6644">unavailable — no AudioDecoder</span>`}</span>
        </div>
        ` : ""}
        <div id="dov-audio-timeline">${data.audioTimeline ? audioTimelineRows(data.audioTimeline, data.audioOnlyPreDecodes) : ""}</div>
      </div>
      <div class="details-tab-panel${(data.activeTab ?? "video") === "memory" ? " active" : ""}" data-tab="memory">
        <div class="details-row">
          <span class="details-label">JS heap used</span>
          <span class="details-value" id="dov-js-heap-used">${data.jsHeapUsed !== undefined ? formatBytes(data.jsHeapUsed) : "—"}</span>
        </div>
        <div class="details-row">
          <span class="details-label">JS heap total</span>
          <span class="details-value" id="dov-js-heap-total">${data.jsHeapTotal !== undefined ? formatBytes(data.jsHeapTotal) : "—"}</span>
        </div>
        <div class="details-row">
          <span class="details-label">JS heap limit</span>
          <span class="details-value" id="dov-js-heap-limit">${data.jsHeapLimit !== undefined ? formatBytes(data.jsHeapLimit) : "—"}</span>
        </div>
        <div class="details-row">
          <span class="details-label">WASM pages</span>
          <span class="details-value" id="dov-wasm-pages">${data.wasmMemoryPages !== undefined ? `${data.wasmMemoryPages} (${(data.wasmMemoryPages * 65536 / 1024 / 1024).toFixed(1)} MB)` : "—"}</span>
        </div>
        <div class="details-row">
          <span class="details-label">WASM max pages</span>
          <span class="details-value" id="dov-wasm-max-pages">${data.wasmMemoryMaxPages !== undefined ? `${data.wasmMemoryMaxPages} (${(data.wasmMemoryMaxPages * 65536 / 1024 / 1024).toFixed(1)} MB)` : "—"}</span>
        </div>
        <div class="details-row">
          <span class="details-label">GOP video uncompressed</span>
          <span class="details-value" id="dov-gop-video-uncompressed">${data.gopVideoUncompressed !== undefined ? formatBytes(data.gopVideoUncompressed) : "—"}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Decoded buffer</span>
          <span class="details-value" id="dov-decoded-buf-mem">${(data.decodedQueueBytes / (1024 * 1024)).toFixed(1)} MB</span>
        </div>
        <div class="details-row">
          <span class="details-label">GOP cache</span>
          <span class="details-value" id="dov-gop-cache-mem">${data.gopCacheSize} blocks (${(data.gopCacheBytes / 1024).toFixed(0)} KB)</span>
        </div>
      </div>
      <div class="details-tab-panel${(data.activeTab ?? "video") === "plot" ? " active" : ""}" data-tab="plot">
        <canvas id="perf-plot-canvas" class="perf-plot-canvas" width="280" height="100"></canvas>
      </div>
    </div>
  `;
}
