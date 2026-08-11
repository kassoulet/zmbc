/**
 * GOP-boundary telemetry for the web player.
 *
 * Playback is smooth *within* a GOP — the frames are already decoded and
 * sitting in a queue. Everything that can stall the picture happens at the
 * boundary between two GOPs: fetching the next block, decoding it, swapping
 * the queue, and getting that GOP's audio onto the timeline. When a player
 * "stops at every GOP boundary" the cause is one of those four, and until now
 * none of them reported anything: the decode-ahead had a single
 * `_bgDecodesSkipped` counter shared by four *very* different reasons (two
 * benign, two meaning "the boundary just became synchronous"), so a healthy
 * session and a stalling one produced identical numbers.
 *
 * This module records each boundary event with its timing and, crucially, the
 * REASON the decode-ahead did or did not run. Mirrors `fetch-trace.ts` in
 * shape and control surface.
 *
 * ## Reading the output
 *
 * The line that matters is `boundary`: the wall-clock cost of crossing into
 * the next GOP. A healthy boundary is a few ms (the queue was pre-decoded and
 * just swapped in). Tens or hundreds of ms means the decode-ahead did not run
 * — and the `predecode` lines say why:
 *
 * - `ready` / `in-flight` — benign, the pipeline is working.
 * - `pixel-ceiling` — the GOP's decoded RGBA exceeds
 *   `DECODED_LOOKAHEAD_MAX_BYTES`, so pixel decode-ahead is DISABLED and every
 *   boundary is a synchronous fetch + whole-GOP decode (ROADMAP ).
 *   Expected on large frames: 640×400 × 255 frames ≈ 261 MB against a 192 MB
 *   ceiling. This is the usual answer to "why does it stop at every GOP".
 * - `prefetch-behind` — the byte prefetch has not reached the next block, so
 *   the decode could not be launched against it.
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

/** Why the pixel decode-ahead did or did not run for the next block. */
export type PredecodeReason =
  /** Already decoded and waiting to be swapped in — the healthy steady state. */
  | "ready"
  /** A decode for this block is already in flight. */
  | "in-flight"
  /** Decoded RGBA for this GOP exceeds the lookahead ceiling: pixel
   *  decode-ahead is off and the boundary will be synchronous. */
  | "pixel-ceiling"
  /** The byte prefetch has not reached this block yet. */
  | "prefetch-behind"
  /** A decode was launched. */
  | "launched";

export interface GopTraceEntry {
  kind:
    | "boundary"
    | "predecode"
    | "swap"
    | "sync-decode"
    | "audio"
    | "audio-silent"
    | "stream-error";
  /** Block (GOP) index the event concerns. */
  block?: number;
  /** Absolute frame index, where the event has one. */
  frame?: number;
  /** Wall-clock duration in ms, for the events that measure one. */
  ms?: number;
  bytes?: number;
  reason?: PredecodeReason;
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
let _summarized = false;
const _predecode = new Map<PredecodeReason, number>();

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
  _summarized = false;
  _predecode.clear();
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
    case "predecode": {
      const reason = entry.reason ?? "ready";
      _predecode.set(reason, (_predecode.get(reason) ?? 0) + 1);
      // The two reasons that make a boundary synchronous deserve visibility;
      // the benign ones are debug-level so the console stays readable.
      const bad = reason === "pixel-ceiling" || reason === "prefetch-behind";
      const line = `[zm-gop] predecode${at} ${reason}${detail}`;
      // eslint-disable-next-line no-console
      if (bad) console.warn(line);
      // eslint-disable-next-line no-console
      else console.debug(line);
      return;
    }
    case "swap":
      _swaps++;
      // eslint-disable-next-line no-console
      console.debug(`[zm-gop] swap-in${at}${frame}${detail}`);
      return;
    case "sync-decode":
      _syncDecodes++;
      // eslint-disable-next-line no-console
      console.warn(
        `[zm-gop] sync-decode${at}${ms}${bytes} — decode-ahead did not cover this boundary`,
      );
      return;
    case "audio":
      // eslint-disable-next-line no-console
      console.debug(`[zm-gop] audio${at}${frame}${bytes}${detail}`);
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
  /** Predecode outcomes by reason, highest count first. */
  reasons: Array<[PredecodeReason, number]>;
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
    reasons: [..._predecode.entries()].sort((a, b) => b[1] - a[1]),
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

  const reasons = [..._predecode.entries()]
    .sort((a, b) => b[1] - a[1])
    .map(([r, n]) => `${r} ${n}×`)
    .join(", ");

  // eslint-disable-next-line no-console
  console.info(
    `[zm-gop] SUMMARY ${_label ? `(${_label})` : ""}: ` +
      `${_boundaries} boundaries · mean ${fmtMs(mean)} · p95 ${fmtMs(p95)} · max ${fmtMs(max)} · ` +
      `${stalls} over ${STALL_WARN_MS}ms · ${_swaps} pre-decoded swap-ins · ` +
      `${_syncDecodes} synchronous decodes · ${_silentGops} silent GOPs` +
      (reasons ? `\n         decode-ahead: ${reasons}` : ""),
  );
  if (_syncDecodes > 0 && _predecode.get("pixel-ceiling")) {
    // eslint-disable-next-line no-console
    console.info(
      "[zm-gop] The pixel decode-ahead was disabled by the lookahead ceiling " +
        "(ROADMAP ), so each boundary paid a synchronous whole-GOP decode. " +
        "Expected for large frames; see DECODED_LOOKAHEAD_MAX_BYTES.",
    );
  }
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
