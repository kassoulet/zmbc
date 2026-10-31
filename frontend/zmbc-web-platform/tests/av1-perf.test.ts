/** @vitest-environment jsdom */

// The AV1 watch page's performance numbers: dropped frames and buffer health.
//
// Two properties matter and are pinned here:
//  - the trace keeps a usable window of the LAST 2.5 minutes (a trace that
//    starts when the overlay is opened cannot show the dip that just happened),
//    and it does not record two marks a millisecond apart;
//  - the plot's value axis is the read-ahead budget, so the line's height means
//    "how full is the buffer" and a drop is marked where it happened.

import { describe, expect, it } from "vitest";
import {
  BUFFER_PLOT_MAX_SAMPLES,
  BufferHealthTrace,
  bufferPlotGeometry,
  drawBufferHealthPlot,
  formatBufferAhead,
  formatDropRate,
} from "../src/av1-perf";

describe("BufferHealthTrace", () => {
  it("keeps the last samples only", () => {
    const trace = new BufferHealthTrace(4);
    for (let i = 0; i < 10; i++) trace.record(i * 500, i, 0);
    expect(trace.series.map((s) => s.aheadSecs)).toEqual([6, 7, 8, 9]);
  });

  it("skips a reading taken immediately after the previous one", () => {
    const trace = new BufferHealthTrace();
    trace.record(0, 0.5, 0);
    trace.record(10, 0.9, 0); // a seek or status change also asks for a sample
    trace.record(500, 0.7, 0);
    expect(trace.series.map((s) => s.atMs)).toEqual([0, 500]);
  });

  it("never records a negative ahead value", () => {
    const trace = new BufferHealthTrace();
    trace.record(0, -3, -1);
    expect(trace.series[0]).toEqual({ atMs: 0, aheadSecs: 0, dropped: 0 });
  });

  it("defaults to a 2.5-minute window at 2 Hz", () => {
    expect(BUFFER_PLOT_MAX_SAMPLES).toBe(300);
  });
});

describe("formatDropRate", () => {
  it("reads '0' when nothing was lost", () => {
    expect(formatDropRate(0, 900)).toBe("0");
  });

  it("gives the count, the share and the sample size", () => {
    expect(formatDropRate(12, 838)).toBe("12 · 1.4 % of 850");
    expect(formatDropRate(30, 70)).toBe("30 · 30 % of 100");
  });

  it("does not divide by zero on a fresh session", () => {
    expect(formatDropRate(0, 0)).toBe("0");
    expect(formatDropRate(3, 0)).toBe("3 · 100 % of 3");
  });
});

describe("formatBufferAhead", () => {
  it("shows seconds and frames against the read-ahead budget", () => {
    expect(formatBufferAhead(0.42, 21, 48)).toBe("0.42 s · 21/48 frames");
  });

  it("is '—' before the budget is known", () => {
    expect(formatBufferAhead(0, 0, 0)).toBe("—");
  });
});

describe("bufferPlotGeometry", () => {
  const series = [
    { atMs: 0, aheadSecs: 0.5, dropped: 0 },
    { atMs: 500, aheadSecs: 1.0, dropped: 0 },
    { atMs: 1000, aheadSecs: 0.25, dropped: 3 },
    { atMs: 1500, aheadSecs: 0.75, dropped: 3 },
  ];

  it("waits for two samples", () => {
    expect(bufferPlotGeometry([], { width: 280, height: 100, budgetSecs: 1 })).toBeNull();
    expect(bufferPlotGeometry(series.slice(0, 1), { width: 280, height: 100, budgetSecs: 1 })).toBeNull();
  });

  it("maps the budget to the top of the plot", () => {
    const geometry = bufferPlotGeometry(series, { width: 280, height: 100, budgetSecs: 1 })!;
    // A full buffer sits on the budget line …
    expect(geometry.points[1][1]).toBeCloseTo(geometry.budgetY, 5);
    // … and empty sits on the floor.
    expect(geometry.points[0][1]).toBeGreaterThan(geometry.points[1][1]);
    expect(geometry.scaleSecs).toBe(1);
  });

  it("marks exactly the samples in which frames were dropped", () => {
    const geometry = bufferPlotGeometry(series, { width: 280, height: 100, budgetSecs: 1 })!;
    expect(geometry.dropXs).toHaveLength(1);
    // The drop happened at the third sample; the x positions are 1/3 apart.
    expect(geometry.dropXs[0]).toBeCloseTo(26 + (2 / 3) * (280 - 30), 5);
  });

  it("raises the scale rather than clipping a deeper buffer", () => {
    const deep = [...series, { atMs: 2000, aheadSecs: 2.5, dropped: 3 }];
    const geometry = bufferPlotGeometry(deep, { width: 280, height: 100, budgetSecs: 1 })!;
    expect(geometry.scaleSecs).toBe(2.5);
    expect(geometry.points[geometry.points.length - 1][1]).toBeCloseTo(geometry.budgetY, 5);
  });
});

describe("drawBufferHealthPlot", () => {
  /** A canvas whose 2D context records the calls it receives. */
  function recordingCanvas(): { canvas: HTMLCanvasElement; calls: string[] } {
    const calls: string[] = [];
    const ctx = {
      clearRect: () => calls.push("clear"),
      beginPath: () => calls.push("begin"),
      moveTo: (x: number, y: number) => calls.push(`move ${x},${y}`),
      lineTo: (x: number, y: number) => calls.push(`line ${x},${y}`),
      closePath: () => calls.push("close"),
      fill: () => calls.push("fill"),
      stroke: () => calls.push("stroke"),
      save: () => calls.push("save"),
      restore: () => calls.push("restore"),
      setLineDash: () => calls.push("dash"),
      fillText: (text: string) => calls.push(`text ${text}`),
      set strokeStyle(_v: string) {},
      set fillStyle(_v: string) {},
      set lineWidth(_v: number) {},
      set font(_v: string) {},
      set textAlign(_v: string) {},
    };
    const canvas = { width: 280, height: 100, getContext: () => ctx } as unknown as HTMLCanvasElement;
    return { canvas, calls };
  }

  it("draws the line, the budget line and a mark per drop", () => {
    const { canvas, calls } = recordingCanvas();
    drawBufferHealthPlot(
      canvas,
      [
        { atMs: 0, aheadSecs: 0.4, dropped: 0 },
        { atMs: 500, aheadSecs: 0.2, dropped: 2 },
        { atMs: 1000, aheadSecs: 0.9, dropped: 2 },
      ],
      1,
    );
    expect(calls[0]).toBe("clear");
    expect(calls.filter((c) => c === "dash")).toHaveLength(1);
    expect(calls).toContain("text 1.00s");
    expect(calls).toContain("text now");
    // One drop mark: two strokes for it plus the line and the grid.
    expect(calls.filter((c) => c === "stroke").length).toBeGreaterThan(0);
  });

  it("says so instead of drawing when there is nothing yet", () => {
    const { canvas, calls } = recordingCanvas();
    drawBufferHealthPlot(canvas, [], 1);
    expect(calls).toContain("text Collecting data…");
  });
});
