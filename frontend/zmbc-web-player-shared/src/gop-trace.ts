/**
 * GOP-boundary telemetry for the web player.
 *
 * Everything that can stall the picture happens at the boundary between two
 * GOPs: fetching the next block, opening it as a stream, and getting that
 * GOP's audio onto the timeline. This module records each boundary event
 * with its timing so a stalling session can be told apart from a healthy
 * one. Mirrors `fetch-trace.ts` in shape and control surface.
 *
 * ## Reading the output
 *
 * The line that matters is `boundary`: the wall-clock cost of crossing into
 * the next GOP. A healthy boundary is a few ms; tens or hundreds of ms means
 * the crossing is visibly hitching. `sync-decode` records the cost of
 * opening the new GOP block itself — since the sliding window
 * replaced the whole-GOP decode-ahead, every boundary opens its block this
 * way, so a `sync-decode` line is expected on every crossing rather than a
 * sign decode-ahead missed. `stream-error` marks a batch pull that failed
 * mid-GOP (truncated/corrupt body): the frames already delivered stay
 * valid and the GOP just ends early.
 *
 * ## Control
 *
 * - Enabled automatically in browsers; **inert in Node** so vitest output
 *   stays clean.
 * - Disable with `window.__zmbcGopTraceDisabled = true` before a load, or add
 *   `?no-gop-trace` to the page URL.
 * - `window.__zmbcGopTrace()` prints the session summary on demand — the GOP
 *   mirror of `__zmbcFetchTrace()` / `__zmbcAudioTrace()`.
 */

export interface GopTraceEntry {
  kind:
    | "boundary"
    | "swap"
    | "sync-decode"
    | "audio"
    | "audio-silent"
    | "audio-prefetch-miss"
    | "stream-error";
  /** Block (GOP) index the event concerns. */
  block?: number;
  /** Absolute frame index, where the event has one. */
  frame?: number;
  /** Wall-clock duration in ms, for the events that measure one. */
  ms?: number;
  bytes?: number;
  detail?: string;
}

declare global {
  interface Window {
    __zmbcGopTrace?: () => void;
    __zmbcGopTraceDisabled?: boolean;
  }
}

/** Whether the trace is live: browser only, killable via the
 *  `__zmbcGopTraceDisabled` flag or the `no-gop-trace` URL query. */
function traceEnabled(): boolean {
  if (typeof window === "undefined") return false;
  if (window.__zmbcGopTraceDisabled === true) return false;
  if (
    typeof window.location !== "undefined" &&
    new URLSearchParams(window.location.search).has("no-gop-trace")
  ) {
    return false;
  }
  return true;
}

let _label = "";
let _boundaries = 0;
/** Every boundary cost in ms, for the mean/max/p95 in the summary. */
let _boundaryMs: number[] = [];
let _syncDecodes = 0;
let _swaps = 0;
let _silentGops = 0;
/** Mid-GOP `nextFrameBatch` failures (truncated/corrupt GOP body). The
 *  frames already delivered stay valid; the GOP just ends early. */
let _streamErrors = 0;
/** GOPs whose audio arrived before their boundary. */
let _audioDelivered = 0;
/** Prefetches discarded or failed — each one costs a boundary an inline decode. */
let _audioPrefetchMisses = 0;
let _summarized = false;

/** Boundary costs above this are logged at `warn` rather than `log` — roughly
 *  two frames at 50 fps, i.e. the point a viewer perceives a hitch. */
const STALL_WARN_MS = 40;

function fmtMs(n: number): string {
  return n >= 100 ? `${n.toFixed(0)}ms` : `${n.toFixed(1)}ms`;
}

function fmtBytes(n: number): string {
  if (n < 1024) return `${n}B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(0)} KiB`;
  return `${(n / (1024 * 1024)).toFixed(1)} MiB`;
}

/** Start a fresh trace session (called when a decoder begins a load). */
export function traceGopReset(label = ""): void {
  _label = label;
  _boundaries = 0;
  _boundaryMs = [];
  _syncDecodes = 0;
  _swaps = 0;
  _silentGops = 0;
  _streamErrors = 0;
  _audioDelivered = 0;
  _audioPrefetchMisses = 0;
  _summarized = false;
}

/** Record one GOP-boundary event and log it. */
export function traceGop(entry: GopTraceEntry): void {
  if (!traceEnabled()) return;

  const at = entry.block !== undefined ? ` blk#${entry.block}` : "";
  const frame = entry.frame !== undefined ? ` f${entry.frame}` : "";
  const ms = entry.ms !== undefined ? ` ${fmtMs(entry.ms)}` : "";
  const bytes = entry.bytes !== undefined ? ` ${fmtBytes(entry.bytes)}` : "";
  const detail = entry.detail ? ` ${entry.detail}` : "";

  switch (entry.kind) {
    case "boundary": {
      _boundaries++;
      if (entry.ms !== undefined) _boundaryMs.push(entry.ms);
      const slow = (entry.ms ?? 0) >= STALL_WARN_MS;
      const line = `[zm-gop] boundary →${at}${frame}${ms}${detail}`;
      // eslint-disable-next-line no-console
      if (slow) console.warn(`${line}  ⟵ STALL`);
      // eslint-disable-next-line no-console
      else console.log(line);
      return;
    }
    case "swap":
      _swaps++;
      // eslint-disable-next-line no-console
      console.debug(`[zm-gop] swap-in${at}${frame}${detail}`);
      return;
    case "sync-decode":
      _syncDecodes++;
      // Since the sliding window, every boundary opens its block this
      // way, so this is not a miss — it is the cost of the open itself, which
      // includes decoding that GOP's audio when the prefetch did not land.
      // eslint-disable-next-line no-console
      console.log(`[zm-gop] open${at}${ms}${bytes}${detail}`);
      return;
    case "audio":
      _audioDelivered++;
      // `console.log`, not `console.debug`: whether a GOP's audio arrived
      // ahead of its boundary or on it is the first question asked when
      // playback glitches, and debug level is hidden by default — which cost
      // one diagnosis already.
      // eslint-disable-next-line no-console
      console.log(`[zm-gop] audio${at}${frame}${bytes}${detail}`);
      return;
    case "audio-prefetch-miss":
      _audioPrefetchMisses++;
      // eslint-disable-next-line no-console
      console.warn(`[zm-gop] audio-prefetch MISS${at}${detail} — boundary will decode inline`);
      return;
    case "audio-silent":
      _silentGops++;
      // eslint-disable-next-line no-console
      console.warn(`[zm-gop] audio${at}${frame} SILENT${detail}`);
      return;
    case "stream-error":
      _streamErrors++;
      // eslint-disable-next-line no-console
      console.warn(`[zm-gop] stream-error${at}${detail}`);
      return;
  }
}

/** Aggregate boundary health for the session.
 *
 * The console summary is only visible to someone with devtools open; the same
 * numbers are the most direct answer to "why is playback hitching", so the F1
 * overlay reads them from here rather than keeping a second set of counters.
 */
export interface GopTraceStats {
  boundaries: number;
  meanMs: number;
  p95Ms: number;
  maxMs: number;
  /** Boundaries at or above `STALL_WARN_MS` — the ones a viewer perceives. */
  stalls: number;
  /** Boundaries served from a pre-decoded queue: the healthy path. */
  swaps: number;
  /** Boundaries that had to decode inline because decode-ahead missed. */
  syncDecodes: number;
  silentGops: number;
  /** Mid-GOP `nextFrameBatch` failures (truncated/corrupt GOP body) since
   *  the trace session began. @see stream-error in `GopTraceEntry`. */
  streamErrors: number;
  /** GOPs whose audio reached the timeline. */
  audioDelivered: number;
  /** Audio prefetches discarded or failed. Each one leaves its boundary to
   *  decode that GOP's Opus inline, which is the shape of an audible gap. */
  audioPrefetchMisses: number;
}

export function gopTraceStats(): GopTraceStats {
  const sorted = [..._boundaryMs].sort((a, b) => a - b);
  const n = sorted.length;
  return {
    boundaries: _boundaries,
    meanMs: n ? sorted.reduce((a, b) => a + b, 0) / n : 0,
    p95Ms: n ? sorted[Math.min(n - 1, Math.floor(n * 0.95))] : 0,
    maxMs: n ? sorted[n - 1] : 0,
    stalls: sorted.filter((v) => v >= STALL_WARN_MS).length,
    swaps: _swaps,
    syncDecodes: _syncDecodes,
    silentGops: _silentGops,
    streamErrors: _streamErrors,
    audioDelivered: _audioDelivered,
    audioPrefetchMisses: _audioPrefetchMisses,
  };
}

/** The threshold `gopTraceStats().stalls` counts against. */
export const GOP_STALL_WARN_MS = STALL_WARN_MS;

/** Print the session summary. Prints once per session. */
export function traceGopSummary(): void {
  if (!traceEnabled() || _summarized || _boundaries === 0) return;
  _summarized = true;

  const sorted = [..._boundaryMs].sort((a, b) => a - b);
  const mean = sorted.reduce((a, b) => a + b, 0) / (sorted.length || 1);
  const p95 = sorted.length ? sorted[Math.min(sorted.length - 1, Math.floor(sorted.length * 0.95))] : 0;
  const max = sorted.length ? sorted[sorted.length - 1] : 0;
  const stalls = sorted.filter((v) => v >= STALL_WARN_MS).length;

  // eslint-disable-next-line no-console
  console.info(
    `[zm-gop] SUMMARY ${_label ? `(${_label})` : ""}: ` +
      `${_boundaries} boundaries · mean ${fmtMs(mean)} · p95 ${fmtMs(p95)} · max ${fmtMs(max)} · ` +
      `${stalls} over ${STALL_WARN_MS}ms · ${_swaps} pre-decoded swap-ins · ` +
      `${_syncDecodes} synchronous decodes · ${_silentGops} silent GOPs` +
      (_streamErrors > 0 ? ` · ${_streamErrors} stream errors` : ""),
  );
}

/** Install the `__zmbcGopTrace()` console hook. Returns a disposer. */
export function installGopTraceHook(): () => void {
  if (typeof window === "undefined") return () => {};
  const previous = window.__zmbcGopTrace;
  window.__zmbcGopTrace = () => {
    _summarized = false;
    traceGopSummary();
  };
  return () => {
    window.__zmbcGopTrace = previous;
  };
}
