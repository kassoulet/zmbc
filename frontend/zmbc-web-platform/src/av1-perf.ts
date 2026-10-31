/**
 * Live performance statistics for the AV1 watch page (`./av1-player`).
 *
 * The Performance tab answers one question — "is the player keeping up?" — with
 * three numbers that fail independently, so all three are shown:
 *
 *  - **Dropped frames**: frames the pacer superseded because a newer one was
 *    already due (`Av1MkvPlayer.framesDropped`). This is what a viewer calls a
 *    stutter, and it is the only number that says the picture *lost* frames.
 *  - **Buffer ahead**: decoded video waiting ahead of the playhead, in seconds
 *    and frames. Zero means the next frame has not arrived — the player is
 *    living hand to mouth, whatever the render times say.
 *  - **Buffer health plot**: that second number over time, so a dip (a slow
 *    cluster fetch, a decode spike) is visible after it recovered, with the
 *    dropped frames marked where they happened.
 *
 * Everything here is pure or canvas-only: the sampling lives in the view, the
 * plotting lives here, and the numbers can be asserted without a browser.
 */

/** Samples kept for the plot: 300 × 500 ms = the last 2.5 minutes. */
export const BUFFER_PLOT_MAX_SAMPLES = 300;

/** How often the view samples the buffer (2 Hz — the same cadence the `.zmbc`
 *  page's plot uses). */
export const BUFFER_PLOT_SAMPLE_MS = 500;

/** One buffer reading. */
export interface BufferSample {
  /** `performance.now()` when the sample was taken. */
  atMs: number;
  /** Decoded seconds waiting ahead of the playhead. */
  aheadSecs: number;
  /** The session's dropped-frame total at that moment. */
  dropped: number;
}

/**
 * A rolling window of buffer readings.
 *
 * The view records on a timer; the trace keeps the last
 * {@link BUFFER_PLOT_MAX_SAMPLES} readings plus the drop marks, so the plot has
 * history even when the overlay was closed while it accumulated.
 */
export class BufferHealthTrace {
  private readonly samples: BufferSample[] = [];

  constructor(private readonly maxSamples = BUFFER_PLOT_MAX_SAMPLES) {}

  /**
   * Record one reading.
   *
   * A reading taken sooner than `minIntervalMs` after the previous one replaces
   * nothing and is skipped: the view samples from a timer, but a seek or a
   * status change can ask for a sample too, and two marks a millisecond apart
   * would only make the plot jitter.
   */
  record(nowMs: number, aheadSecs: number, dropped: number, minIntervalMs = BUFFER_PLOT_SAMPLE_MS / 2): void {
    const last = this.samples[this.samples.length - 1];
    if (last && nowMs - last.atMs < minIntervalMs) return;
    this.samples.push({ atMs: nowMs, aheadSecs: Math.max(0, aheadSecs), dropped: Math.max(0, dropped) });
    while (this.samples.length > this.maxSamples) this.samples.shift();
  }

  /** The readings, oldest first. */
  get series(): readonly BufferSample[] {
    return this.samples;
  }

  reset(): void {
    this.samples.length = 0;
  }
}

/** `"12 · 1.4 % of 850"`, or `"0"` when nothing was lost. */
export function formatDropRate(dropped: number, presented: number): string {
  if (!(dropped > 0)) return "0";
  const seen = dropped + presented;
  const pct = seen > 0 ? (dropped / seen) * 100 : 0;
  const shown = pct >= 10 ? pct.toFixed(0) : pct.toFixed(1);
  return `${dropped} · ${shown} % of ${seen}`;
}

/** `"0.42 s · 21/48 frames"`, or `"—"` when the frame interval is unknown. */
export function formatBufferAhead(aheadSecs: number, frames: number, budgetFrames: number): string {
  const budget = budgetFrames > 0 ? budgetFrames : frames;
  if (!(budget > 0)) return "—";
  return `${aheadSecs.toFixed(2)} s · ${frames}/${budget} frames`;
}

/** Plot geometry in canvas pixels — separated from the drawing so the mapping
 *  (and the scale) can be tested without a 2D context. */
export interface BufferPlotGeometry {
  /** Polyline points, oldest → newest. */
  points: [number, number][];
  /** x of every sample in which frames were dropped. */
  dropXs: number[];
  /** y of the read-ahead budget line. */
  budgetY: number;
  /** Top of the value axis, in seconds. */
  scaleSecs: number;
  /** Height of the plotting area (canvas px). */
  plotH: number;
}

/**
 * Map a sample series onto canvas pixels.
 *
 * The value axis runs 0 → the read-ahead budget, so the line's height is
 * literally "how full is the buffer". A sample above the budget (a resolution
 * change lowering the budget) raises the scale rather than clipping.
 *
 * Returns null for fewer than two samples: a single point is not a trend, and
 * the caller draws its "collecting…" placeholder instead.
 */
export function bufferPlotGeometry(
  series: readonly BufferSample[],
  opts: { width: number; height: number; budgetSecs: number },
): BufferPlotGeometry | null {
  if (series.length < 2) return null;
  const margin = { left: 26, right: 4, top: 6, bottom: 14 };
  const plotW = Math.max(1, opts.width - margin.left - margin.right);
  const plotH = Math.max(1, opts.height - margin.top - margin.bottom);

  let scaleSecs = Math.max(opts.budgetSecs, 0.001);
  for (const s of series) if (s.aheadSecs > scaleSecs) scaleSecs = s.aheadSecs;

  const xAt = (i: number): number => margin.left + (i / (series.length - 1)) * plotW;
  const yAt = (secs: number): number =>
    margin.top + plotH - Math.min(1, Math.max(0, secs / scaleSecs)) * plotH;

  const points: [number, number][] = series.map((s, i) => [xAt(i), yAt(s.aheadSecs)]);
  const dropXs: number[] = [];
  for (let i = 0; i < series.length; i++) {
    if (series[i].dropped > (series[i - 1]?.dropped ?? 0)) dropXs.push(xAt(i));
  }
  return { points, dropXs, budgetY: margin.top, scaleSecs, plotH };
}

/** Colours shared by the AV1 plot (the `.zmbc` page's plot uses the same
 *  palette: accent area, red marks, faint grid). */
const PLOT = {
  grid: "rgba(255, 255, 255, 0.06)",
  area: "rgba(68, 170, 102, 0.18)",
  line: "rgba(140, 220, 170, 0.95)",
  budget: "rgba(110, 190, 240, 0.45)",
  drop: "rgba(235, 90, 90, 0.9)",
  text: "rgba(255, 255, 255, 0.35)",
  empty: "rgba(255, 255, 255, 0.15)",
} as const;

/** Draw the buffer-health plot into `canvas` (a no-op when the 2D context is
 *  unavailable, e.g. a headless test). */
export function drawBufferHealthPlot(
  canvas: HTMLCanvasElement,
  series: readonly BufferSample[],
  budgetSecs: number,
): void {
  const ctx = canvas.getContext("2d");
  if (!ctx) return;
  const { width: w, height: h } = canvas;
  ctx.clearRect(0, 0, w, h);

  const geometry = bufferPlotGeometry(series, { width: w, height: h, budgetSecs });
  if (!geometry) {
    ctx.fillStyle = PLOT.empty;
    ctx.font = "10px monospace";
    ctx.textAlign = "center";
    ctx.fillText("Collecting data…", w / 2, h / 2 + 3);
    return;
  }
  const margin = { left: 26, top: 6, bottom: 14 };
  const plotW = Math.max(1, w - margin.left - 4);
  const { points, dropXs, budgetY, scaleSecs, plotH } = geometry;

  // Grid: the baseline and the budget line.
  ctx.strokeStyle = PLOT.grid;
  ctx.lineWidth = 1;
  for (const y of [budgetY, budgetY + plotH / 2, budgetY + plotH]) {
    ctx.beginPath();
    ctx.moveTo(margin.left, y);
    ctx.lineTo(margin.left + plotW, y);
    ctx.stroke();
  }

  // The budget the reader fills towards — dashed, so it reads as a target
  // rather than another series.
  ctx.save();
  ctx.setLineDash([3, 3]);
  ctx.strokeStyle = PLOT.budget;
  ctx.beginPath();
  ctx.moveTo(margin.left, budgetY);
  ctx.lineTo(margin.left + plotW, budgetY);
  ctx.stroke();
  ctx.restore();

  // The buffer, filled: the area is the "how much is in hand" reading.
  ctx.beginPath();
  ctx.moveTo(points[0][0], budgetY + plotH);
  for (const [x, y] of points) ctx.lineTo(x, y);
  ctx.lineTo(points[points.length - 1][0], budgetY + plotH);
  ctx.closePath();
  ctx.fillStyle = PLOT.area;
  ctx.fill();

  ctx.beginPath();
  points.forEach(([x, y], i) => (i === 0 ? ctx.moveTo(x, y) : ctx.lineTo(x, y)));
  ctx.strokeStyle = PLOT.line;
  ctx.lineWidth = 1.5;
  ctx.stroke();

  // Dropped frames: a tick per sample in which the picture lost frames.
  ctx.strokeStyle = PLOT.drop;
  ctx.lineWidth = 2;
  for (const x of dropXs) {
    ctx.beginPath();
    ctx.moveTo(x, budgetY + plotH);
    ctx.lineTo(x, budgetY + plotH - 6);
    ctx.stroke();
  }

  // Axis labels: only the scale's top and the floor — the plot is too small
  // for more, and the exact numbers are the rows above it.
  ctx.fillStyle = PLOT.text;
  ctx.font = "9px monospace";
  ctx.textAlign = "right";
  ctx.fillText(`${scaleSecs.toFixed(2)}s`, margin.left - 3, budgetY + 8);
  ctx.fillText("0", margin.left - 3, budgetY + plotH);
  ctx.textAlign = "left";
  ctx.fillText("2.5 min ago", margin.left, h - 3);
  ctx.textAlign = "right";
  ctx.fillText("now", margin.left + plotW, h - 3);
}

/** The plot block inside a details panel: title, canvas, one-line legend. */
export function bufferPlotHtml(): string {
  return (
    `        <div class="details-plot">\n` +
    `          <div class="details-plot-title">Buffer health · last 2.5 min</div>\n` +
    `          <canvas id="av1-buffer-plot" class="perf-plot-canvas" width="280" height="100"></canvas>\n` +
    `          <div class="details-plot-legend">decoded ahead · red = dropped · dashed = read-ahead budget</div>\n` +
    `        </div>\n`
  );
}
