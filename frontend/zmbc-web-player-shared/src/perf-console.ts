/**
 * Console profile + performance reporting for the web player.
 *
 * The details overlay (F1 → Performance) already shows these numbers, but a
 * console log is the form you can actually get *out* of a machine: on a
 * Raspberry Pi the overlay competes with the player for the very budget it is
 * measuring, and a number on screen cannot be pasted into a bug report.
 *
 * Two distinct things are emitted:
 *
 *  - **The profile**, once per playback session: what this machine, this
 *    browser and this file are. Static, so it costs one grouped log and
 *    answers most of the "what were you running?" round trip up front.
 *  - **The summary**, on a slow timer while playing: the rolling decode,
 *    render and presentation windows plus the boundary and network health.
 *
 * Both are on by default — the point is that a Pi session produces a log
 * without anyone having to find a flag first. `?perf=0` turns them off.
 */
import type { GopTraceStats } from "./gop-trace";
import type { PaceTraceStats } from "./pace-trace";

/** Prefix on every line, so a session's output greps out of a noisy console. */
const TAG = "[zmbc perf]";

/** How often the rolling summary is emitted while playing. Deliberately slow:
 *  this is a trend readout, not a trace, and a line per frame would make the
 *  console itself a measurable cost on the hardware under investigation. */
export const PERF_SUMMARY_INTERVAL_MS = 5000;

/** Whether console reporting is on for this session.
 *
 *  Default **on**. `?perf=0` (or `off`/`false`/`no`) turns it off; `?perf=1`
 *  states the default explicitly. Anything else is ignored rather than
 *  guessed at, so a typo leaves logging on rather than silently killing the
 *  thing someone was trying to enable. */
export function perfConsoleEnabled(query?: URLSearchParams | null): boolean {
  const v = query?.get("perf");
  if (v === null || v === undefined) return true;
  return !["0", "off", "false", "no"].includes(v.trim().toLowerCase());
}

/** Everything static about a playback session. */
export interface PerfProfileInfo {
  /** GPU strings from `WEBGL_debug_renderer_info`, when the browser exposes
   *  it. Firefox and Safari mask these by default, so both may be null — the
   *  rest of the profile is still worth having. */
  gpuRenderer: string | null;
  gpuVendor: string | null;
  maxTextureSize: number | null;
  /** Video geometry and codec, from the file header. */
  videoW: number;
  videoH: number;
  fps: number;
  pixelFormat: string;
  compression: string;
  audio: string;
  /** How this session is set up to play it. */
  decoderLabel: string;
  streaming: boolean;
  audioBackend?: string;
  scalingMode: string;
  crtPreset: string;
  /** Displayed pixel height / width (1 square, 1.2 for PAR 4:3). */
  pixelAspect?: number;
  /** Output geometry — the canvas backing store, in device pixels. */
  canvasW: number;
  canvasH: number;
  devicePixelRatio: number;
}

/** Render the profile as the lines of a collapsed console group.
 *
 *  Returned rather than logged so it can be asserted in a test without
 *  spying on the console. */
export function formatPerfProfile(p: PerfProfileInfo): string[] {
  const scale = p.videoW > 0 ? (p.canvasW / p.videoW).toFixed(3).replace(/\.?0+$/, "") : "?";
  return [
    `GPU          ${p.gpuRenderer ?? "(masked by browser)"}`,
    `GPU vendor   ${p.gpuVendor ?? "(masked by browser)"}`,
    `Max texture  ${p.maxTextureSize ?? "?"} px`,
    `Hardware     ${navigatorSummary()}`,
    `Video        ${p.videoW}×${p.videoH} @ ${p.fps.toFixed(3)} fps · ${p.pixelFormat} · ${p.compression}`,
    `Audio        ${p.audio}${p.audioBackend ? ` · ${p.audioBackend}` : ""}`,
    `Decoder      ${p.decoderLabel} · ${p.streaming ? "streaming (range-request)" : "full-file"}`,
    `Output       ${p.canvasW}×${p.canvasH} device px @ DPR ${p.devicePixelRatio} · ${scale}× · ${p.scalingMode}${p.pixelAspect && p.pixelAspect !== 1 ? " · PAR 4:3" : ""}${p.crtPreset !== "off" ? ` · CRT ${p.crtPreset}` : ""}`,
  ];
}

/** CPU/memory hints, where the browser offers them. Both are absent on
 *  Safari and `deviceMemory` is Chromium-only, hence the guards. */
function navigatorSummary(): string {
  if (typeof navigator === "undefined") return "(unknown)";
  const cores = navigator.hardwareConcurrency;
  const mem = (navigator as Navigator & { deviceMemory?: number }).deviceMemory;
  const bits = [
    cores ? `${cores} cores` : null,
    mem ? `${mem} GB` : null,
  ].filter(Boolean);
  return bits.length > 0 ? bits.join(" · ") : "(not reported)";
}

/** The live numbers behind one summary line. */
export interface PerfSnapshot {
  /** Frame currently on screen. */
  frame: number;
  /** Nominal playback rate from the header, i.e. the rate to keep up with. */
  fps: number;
  decodeTimes: readonly number[];
  renderTimes: readonly number[];
  presentTimes: readonly number[];
  gopStats?: GopTraceStats;
  /** Play-loop pacing health from `paceTraceStats()`. */
  paceStats?: PaceTraceStats;
  /** Bytes/second over the decoder's sliding window. */
  bandwidthEstimate: number;
  gopCacheSize: number;
  frameQueueLen: number;
}

/** `last/mean/p95`, in ms, or `—` for an empty window. Compact on purpose:
 *  five of these share one line. */
function window3(samples: readonly number[]): string {
  if (samples.length === 0) return "—";
  const last = samples[samples.length - 1];
  const mean = samples.reduce((a, b) => a + b, 0) / samples.length;
  const sorted = [...samples].sort((a, b) => a - b);
  const p95 = sorted[Math.min(sorted.length - 1, Math.ceil(sorted.length * 0.95) - 1)];
  return `${last.toFixed(1)}/${mean.toFixed(1)}/${p95.toFixed(1)}`;
}

function mean(samples: readonly number[]): number {
  return samples.length === 0 ? 0 : samples.reduce((a, b) => a + b, 0) / samples.length;
}

/** One summary line: the same story the overlay's Performance tab tells.
 *
 *  Every latency is `last/mean/p95` in ms. `budget` is the share of one frame
 *  interval that decode plus render consume — over 100 % the player cannot
 *  keep up, which is the number to read first. */
export function formatPerfSummary(s: PerfSnapshot): string {
  const budgetMs = s.fps > 0 ? 1000 / s.fps : 0;
  const usedMs = mean(s.decodeTimes) + mean(s.renderTimes);
  const budget = budgetMs > 0 ? `${((usedMs / budgetMs) * 100).toFixed(0)}% of ${budgetMs.toFixed(1)}ms` : "—";

  const parts = [
    `f=${s.frame}`,
    `decode ${window3(s.decodeTimes)}`,
    `render ${window3(s.renderTimes)}`,
    `present ${window3(s.presentTimes)}`,
    `budget ${budget}`,
  ];

  const g = s.gopStats;
  if (g && g.boundaries > 0) {
    parts.push(
      `gop ${g.boundaries}x p95 ${g.p95Ms.toFixed(0)}ms` +
        (g.stalls > 0 ? ` ${g.stalls} STALLS` : "") +
        (g.silentGops > 0 ? ` ${g.silentGops} SILENT` : ""),
    );
  }
  // Pacing before the network: a viewer's "it stutters" is far more often
  // this than bandwidth, and a resync is the line that says so.
  const p = s.paceStats;
  if (p && p.displayDrops > 0) {
    parts.push(`display ${p.displayHz.toFixed(0)}Hz dropped ${p.displayDrops}`);
  }
  if (p && (p.late > 0 || p.resyncs > 0)) {
    parts.push(
      `pace ${p.late} late` +
        (p.resyncs > 0 ? ` ${p.resyncs} RESYNC (${p.resyncFrames}f skipped)` : ""),
    );
  }
  if (s.bandwidthEstimate > 0) {
    parts.push(`net ${(s.bandwidthEstimate / 1024).toFixed(0)}KB/s`);
  }
  parts.push(`cache ${s.gopCacheSize}b q${s.frameQueueLen}`);

  return `${TAG} ${parts.join(" | ")}`;
}

/**
 * Emits the profile once and the summary on a timer.
 *
 * The view owns one of these and feeds it a sampler; the reporter owns only
 * the cadence and the formatting. It samples nothing while stopped, so a
 * paused or torn-down player is silent.
 */
export class PerfConsole {
  private _timer: ReturnType<typeof setInterval> | null = null;
  private _profileLogged = false;

  /** @param sample Returns the current numbers, or `null` when there is
   *   nothing meaningful to report yet (no header, not playing).
   *  @param enabled When false every method is a no-op, so callers need no
   *   conditionals of their own. */
  constructor(
    private readonly sample: () => PerfSnapshot | null,
    private readonly enabled = true,
    private readonly intervalMs = PERF_SUMMARY_INTERVAL_MS,
  ) {}

  /** Log the session profile. Ignored after the first call, so a view may
   *  call it from whatever point first knows the whole picture without
   *  tracking whether it already did. */
  logProfile(info: PerfProfileInfo): void {
    if (!this.enabled || this._profileLogged) return;
    this._profileLogged = true;
    const lines = formatPerfProfile(info);
    // Collapsed: one clickable line when nobody cares, the full profile when
    // someone does.
    console.groupCollapsed(`${TAG} session profile`);
    for (const line of lines) console.info(line);
    console.groupEnd();
  }

  /** Begin (or restart) the periodic summary. */
  start(): void {
    if (!this.enabled || this._timer !== null) return;
    this._timer = setInterval(() => this.emit(), this.intervalMs);
  }

  /** Stop the periodic summary. Safe to call when not started. */
  stop(): void {
    if (this._timer === null) return;
    clearInterval(this._timer);
    this._timer = null;
  }

  /** Emit one summary now, if there is anything to say. Public so a view can
   *  force a final line at a natural boundary (pause, teardown). */
  emit(): void {
    if (!this.enabled) return;
    const snap = this.sample();
    if (!snap) return;
    console.info(formatPerfSummary(snap));
  }
}
