/**
 * Playback-pacing telemetry for the web player.
 *
 * The existing traces each cover one subsystem: `fetch-trace` the network,
 * `gop-trace` the GOP boundary, `audio-trace` the timeline. None of them
 * covers the **play loop** — whether the picture is actually advancing one
 * frame per frame interval — which is the layer a viewer perceives as
 * smooth or hitching.
 *
 * That gap matters because the loop can fall behind for reasons no other
 * trace records, and then recover in a way that is *itself* visible:
 *
 *  - **`late`** — a frame interval elapsed without the picture advancing,
 *    because the previous `showFrame` (decode + upload + draw) was still
 *    running. The wall clock does not try to catch up: `lastFrameTime` is
 *    re-based modulo the interval, so missed intervals are discarded and
 *    playback simply runs slow.
 *  - **`resync`** — `resyncFrame` snapped the picture forward to the audio
 *    clock because the two had drifted more than `MAX_AV_DRIFT_FRAMES`. This
 *    is the visible consequence of accumulated `late` ticks: the audio clock
 *    keeps real time while the video falls behind, and past the threshold the
 *    audio wins and the picture *jumps*. A run of these is a stutter, and it
 *    can feed back — a jump may land outside the decoder's resident window,
 *    which costs batch pulls, which makes the next tick later still.
 *  - **`blocked`** — the loop found a decode still in flight and skipped the
 *    tick entirely. Counted separately from `late` because it says the cost
 *    is downstream (decode/render), not in the loop.
 *
 *  - **`display`** — a skip the display forced: when the screen refreshes
 *    slower than the video's frame rate (70 fps on 60 Hz), the loop can only
 *    run at the refresh rate, so frames must be dropped to stay on the
 *    timeline. Counted apart from `late` — it is expected, not a fault — and
 *    never logged per tick.
 *
 * Together these answer "is the player keeping up, and if not, what is it
 * doing about it" — the question that separates a browser being slow from the
 * player mishandling a browser being slow.
 *
 * ## Control
 *
 * - Enabled automatically in browsers; **inert in Node** so vitest output
 *   stays clean.
 * - Disable with `window.__zmbcPaceTraceDisabled = true` before a load, or
 *   add `?no-pace-trace` to the page URL.
 * - `window.__zmbcPaceTrace()` prints the session summary on demand — the
 *   pacing mirror of `__zmbcGopTrace()` / `__zmbcFetchTrace()`.
 */

export interface PaceTraceEntry {
  kind: "late" | "resync" | "blocked" | "display";
  /** Frame the loop was showing when the event happened. */
  frame?: number;
  /** `resync`: where the picture was snapped to. */
  toFrame?: number;
  /** How late the tick was, in ms beyond the frame interval (`late`). */
  lateMs?: number;
  /** Whole frame intervals missed (`late`), or frames jumped (`resync`). */
  frames?: number;
  detail?: string;
}

declare global {
  interface Window {
    __zmbcPaceTrace?: () => void;
    __zmbcPaceTraceDisabled?: boolean;
  }
}

/** Whether the trace is live: browser only, killable via the
 *  `__zmbcPaceTraceDisabled` flag or the `no-pace-trace` URL query. */
function traceEnabled(): boolean {
  if (typeof window === "undefined") return false;
  if (window.__zmbcPaceTraceDisabled === true) return false;
  if (
    typeof window.location !== "undefined" &&
    new URLSearchParams(window.location.search).has("no-pace-trace")
  ) {
    return false;
  }
  return true;
}

/** A single late tick under this many missed intervals is logged at `debug`.
 *  One dropped interval is unremarkable on any machine; two or more in a row
 *  is the threshold at which a viewer starts to see it. */
const LATE_WARN_FRAMES = 2;

let _label = "";
let _late = 0;
let _lateFramesTotal = 0;
let _lateMs: number[] = [];
let _blocked = 0;
let _resyncs = 0;
let _resyncFramesTotal = 0;
let _resyncMaxJump = 0;
let _displayDrops = 0;
let _summarized = false;

/** Recent rAF-to-rAF gaps, ms: the display's refresh period. Survives
 *  `tracePaceReset` — the display does not change when playback restarts. */
const _vsync: number[] = [];
const VSYNC_SAMPLES = 30;
/** Gaps outside this are stalls or a hidden tab, not the refresh period. */
const VSYNC_MIN_MS = 2;
const VSYNC_MAX_MS = 50;

/** Feed one gap between consecutive play-loop rAF callbacks. */
export function tracePaceVsync(gapMs: number): void {
  if (gapMs < VSYNC_MIN_MS || gapMs > VSYNC_MAX_MS) return;
  _vsync.push(gapMs);
  if (_vsync.length > VSYNC_SAMPLES) _vsync.shift();
}

/** Median refresh period in ms (robust to the odd long frame), 0 until a
 *  handful of samples are in. */
export function paceVsyncMs(): number {
  if (_vsync.length < 10) return 0;
  const sorted = [..._vsync].sort((a, b) => a - b);
  return sorted[sorted.length >> 1];
}

/** Whether `missed` skipped intervals are fully explained by the display:
 *  it refreshes slower than the video (by more than rAF jitter) and one
 *  refresh spans at most `missed + 1` video intervals. */
export function isDisplayLimitedSkip(missed: number, intervalMs: number): boolean {
  const v = paceVsyncMs();
  return v > intervalMs * 1.05 && missed <= Math.ceil(v / intervalMs) - 1;
}

function fmtMs(n: number): string {
  return n >= 100 ? `${n.toFixed(0)}ms` : `${n.toFixed(1)}ms`;
}

/** Start a fresh pacing session (called when playback starts). */
export function tracePaceReset(label = ""): void {
  _label = label;
  _late = 0;
  _lateFramesTotal = 0;
  _lateMs = [];
  _blocked = 0;
  _resyncs = 0;
  _resyncFramesTotal = 0;
  _resyncMaxJump = 0;
  _displayDrops = 0;
  _summarized = false;
}

/** Record one pacing event and log it. */
export function tracePace(entry: PaceTraceEntry): void {
  if (!traceEnabled()) return;

  const frame = entry.frame !== undefined ? ` f${entry.frame}` : "";
  const detail = entry.detail ? ` ${entry.detail}` : "";

  switch (entry.kind) {
    case "late": {
      _late++;
      const missed = entry.frames ?? 1;
      _lateFramesTotal += missed;
      if (entry.lateMs !== undefined) _lateMs.push(entry.lateMs);
      const line =
        `[zm-pace] late${frame} by ${fmtMs(entry.lateMs ?? 0)}` +
        ` (${missed} interval${missed === 1 ? "" : "s"} missed)${detail}`;
      // eslint-disable-next-line no-console
      if (missed >= LATE_WARN_FRAMES) console.warn(line);
      // eslint-disable-next-line no-console
      else console.debug(line);
      return;
    }
    case "resync": {
      _resyncs++;
      const jump = entry.frames ?? 0;
      _resyncFramesTotal += jump;
      if (jump > _resyncMaxJump) _resyncMaxJump = jump;
      // Always `warn`: a resync snap is a visible jump in the picture, and
      // it is the single most informative line when someone reports a
      // stutter they cannot attribute to the network or a GOP boundary.
      // eslint-disable-next-line no-console
      console.warn(
        `[zm-pace] resync${frame} → f${entry.toFrame} (+${jump} frames,` +
          ` audio clock won)${detail}`,
      );
      return;
    }
    case "display":
      _displayDrops += entry.frames ?? 1;
      return;
    case "blocked":
      _blocked++;
      // eslint-disable-next-line no-console
      console.debug(`[zm-pace] blocked${frame} — decode still in flight${detail}`);
      return;
  }
}

/** Aggregate pacing health for the session. */
export interface PaceTraceStats {
  /** Ticks where an interval elapsed without the picture advancing. */
  late: number;
  /** Total frame intervals missed across all late ticks. */
  lateFrames: number;
  /** Worst single late tick, in ms beyond the interval. */
  maxLateMs: number;
  p95LateMs: number;
  /** Ticks skipped because a decode was still running. */
  blocked: number;
  /** Times the audio clock snapped the picture forward. */
  resyncs: number;
  /** Total frames skipped by those snaps — frames the viewer never saw. */
  resyncFrames: number;
  /** Largest single snap, in frames. */
  maxResyncJump: number;
  /** Frames the display's refresh rate forced the loop to skip (expected). */
  displayDrops: number;
  /** Measured display refresh in Hz, 0 until known. */
  displayHz: number;
}

export function paceTraceStats(): PaceTraceStats {
  const sorted = [..._lateMs].sort((a, b) => a - b);
  const p95 =
    sorted.length === 0
      ? 0
      : sorted[Math.min(sorted.length - 1, Math.ceil(sorted.length * 0.95) - 1)];
  return {
    late: _late,
    lateFrames: _lateFramesTotal,
    maxLateMs: sorted.length === 0 ? 0 : sorted[sorted.length - 1],
    p95LateMs: p95,
    blocked: _blocked,
    resyncs: _resyncs,
    resyncFrames: _resyncFramesTotal,
    maxResyncJump: _resyncMaxJump,
    displayDrops: _displayDrops,
    displayHz: paceVsyncMs() > 0 ? 1000 / paceVsyncMs() : 0,
  };
}

function displayNote(s: PaceTraceStats): string {
  return s.displayDrops > 0
    ? ` · ${s.displayDrops} frames dropped by the ${s.displayHz.toFixed(0)} Hz display (expected)`
    : "";
}

/** Print the session summary. Idempotent per session unless `force`. */
export function tracePaceSummary(force = false): void {
  if (!traceEnabled()) return;
  if (_summarized && !force) return;
  _summarized = true;
  const s = paceTraceStats();
  const head = `[zm-pace] summary${_label ? ` ${_label}` : ""}`;
  if (s.late === 0 && s.resyncs === 0) {
    // eslint-disable-next-line no-console
    console.log(
      `${head}: kept up — 0 late ticks, 0 resyncs (${s.blocked} blocked)${displayNote(s)}`,
    );
    return;
  }
  // eslint-disable-next-line no-console
  console.warn(
    `${head}: ${s.late} late ticks (${s.lateFrames} intervals missed,` +
      ` p95 ${fmtMs(s.p95LateMs)}, max ${fmtMs(s.maxLateMs)}) ·` +
      ` ${s.resyncs} resyncs (${s.resyncFrames} frames skipped,` +
      ` max jump ${s.maxResyncJump}) · ${s.blocked} blocked${displayNote(s)}`,
  );
}

/** Install `window.__zmbcPaceTrace()`. Returns a cleanup that removes it. */
export function installPaceTraceHook(): () => void {
  if (typeof window === "undefined") return () => {};
  window.__zmbcPaceTrace = () => tracePaceSummary(true);
  return () => {
    delete window.__zmbcPaceTrace;
  };
}
