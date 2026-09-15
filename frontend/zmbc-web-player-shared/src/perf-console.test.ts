/**
 * @vitest-environment node
 *
 * Unit tests for the console profile + performance reporter.
 *
 * The formatters are pure, so they are asserted directly rather than by
 * spying on the console. `PerfConsole` itself is tested for the two things
 * that actually matter operationally: that it is silent when disabled, and
 * that it never leaves a timer running.
 */
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  PerfConsole,
  formatPerfProfile,
  formatPerfSummary,
  perfConsoleEnabled,
  type PerfProfileInfo,
  type PerfSnapshot,
} from "./perf-console";

function makeSnapshot(overrides?: Partial<PerfSnapshot>): PerfSnapshot {
  return {
    frame: 120,
    fps: 30,
    decodeTimes: [4, 6],
    renderTimes: [1, 1],
    presentTimes: [16, 18],
    bandwidthEstimate: 0,
    gopCacheSize: 3,
    frameQueueLen: 7,
    ...overrides,
  };
}

function makeProfile(overrides?: Partial<PerfProfileInfo>): PerfProfileInfo {
  return {
    gpuRenderer: "V3D 4.2",
    gpuVendor: "Broadcom",
    maxTextureSize: 4096,
    videoW: 384,
    videoH: 272,
    fps: 60,
    pixelFormat: "RGB565",
    compression: "Zstd",
    audio: "Opus · 2ch · 48000 Hz",
    decoderLabel: "Web Worker",
    streaming: true,
    scalingMode: "two-pass",
    crtPreset: "off",
    canvasW: 1536,
    canvasH: 1088,
    devicePixelRatio: 1,
    ...overrides,
  };
}

describe("perfConsoleEnabled", () => {
  it("is on when no perf param is present", () => {
    // A Pi session should produce a log without anyone finding a flag first.
    expect(perfConsoleEnabled(null)).toBe(true);
    expect(perfConsoleEnabled(new URLSearchParams(""))).toBe(true);
  });

  it("is off for the documented off values", () => {
    for (const v of ["0", "off", "false", "no", "OFF", " 0 "]) {
      expect(perfConsoleEnabled(new URLSearchParams(`perf=${v}`))).toBe(false);
    }
  });

  it("stays on for perf=1 and for anything unrecognised", () => {
    // A typo must not silently disable the thing someone was enabling.
    expect(perfConsoleEnabled(new URLSearchParams("perf=1"))).toBe(true);
    expect(perfConsoleEnabled(new URLSearchParams("perf=yes"))).toBe(true);
    expect(perfConsoleEnabled(new URLSearchParams("perf=trve"))).toBe(true);
  });
});

describe("formatPerfSummary", () => {
  it("reports each window as last/mean/p95 in ms", () => {
    const line = formatPerfSummary(makeSnapshot());
    expect(line).toContain("decode 6.0/5.0/6.0");
    expect(line).toContain("render 1.0/1.0/1.0");
    expect(line).toContain("present 18.0/17.0/18.0");
  });

  it("reports the frame budget as decode + render over the frame interval", () => {
    // 30 fps → 33.3 ms; decode mean 5 + render mean 1 = 6 → 18%.
    expect(formatPerfSummary(makeSnapshot())).toContain("budget 18% of 33.3ms");
  });

  it("shows an em dash for a window with no samples", () => {
    const line = formatPerfSummary(makeSnapshot({ presentTimes: [] }));
    expect(line).toContain("present —");
  });

  it("carries the tag so a session greps out of a noisy console", () => {
    expect(formatPerfSummary(makeSnapshot())).toMatch(/^\[zmbc perf\] /);
  });

  it("omits the GOP section until a boundary has been crossed", () => {
    expect(formatPerfSummary(makeSnapshot())).not.toContain("gop ");
  });

  it("shouts about stalls and silent GOPs, which degrade quietly otherwise", () => {
    const line = formatPerfSummary(
      makeSnapshot({
        gopStats: {
          boundaries: 12,
          meanMs: 8,
          p95Ms: 28,
          maxMs: 40,
          stalls: 2,
          swaps: 10,
          syncDecodes: 2,
          silentGops: 1,
          streamErrors: 0,
          audioDelivered: 12,
          audioPrefetchMisses: 0,
        },
      }),
    );
    expect(line).toContain("gop 12x p95 28ms");
    expect(line).toContain("2 STALLS");
    expect(line).toContain("1 SILENT");
  });

  it("omits bandwidth until there is an estimate", () => {
    expect(formatPerfSummary(makeSnapshot())).not.toContain("net ");
    expect(formatPerfSummary(makeSnapshot({ bandwidthEstimate: 524288 }))).toContain("net 512KB/s");
  });

  it("survives a zero framerate without emitting NaN or Infinity", () => {
    const line = formatPerfSummary(makeSnapshot({ fps: 0 }));
    expect(line).toContain("budget —");
    expect(line).not.toMatch(/NaN|Infinity/);
  });
});

describe("formatPerfProfile", () => {
  it("reports the GPU, the file and the output geometry", () => {
    const lines = formatPerfProfile(makeProfile()).join("\n");
    expect(lines).toContain("V3D 4.2");
    expect(lines).toContain("384×272 @ 60.000 fps · RGB565 · Zstd");
    expect(lines).toContain("1536×1088 device px");
    expect(lines).toContain("two-pass");
  });

  it("states that the GPU strings are masked rather than printing null", () => {
    // Firefox and Safari mask WEBGL_debug_renderer_info by default; that is
    // the normal case, not a failure, and must not read as a bug.
    const lines = formatPerfProfile(
      makeProfile({ gpuRenderer: null, gpuVendor: null }),
    ).join("\n");
    expect(lines).toContain("(masked by browser)");
    expect(lines).not.toContain("null");
  });

  it("reports the output scale, which is what the shader cost tracks", () => {
    // 1536/384 = 4× — an exact integer, so the one-tap path applies.
    expect(formatPerfProfile(makeProfile()).join("\n")).toContain("4×");
  });

  it("names the CRT preset only when one is active", () => {
    expect(formatPerfProfile(makeProfile()).join("\n")).not.toContain("CRT");
    expect(
      formatPerfProfile(makeProfile({ crtPreset: "scanline" })).join("\n"),
    ).toContain("CRT scanline");
  });
});

describe("PerfConsole", () => {
  afterEach(() => {
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  it("emits nothing at all when disabled", () => {
    const info = vi.spyOn(console, "info").mockImplementation(() => {});
    const group = vi.spyOn(console, "groupCollapsed").mockImplementation(() => {});
    const reporter = new PerfConsole(() => makeSnapshot(), false);
    reporter.logProfile(makeProfile());
    reporter.start();
    reporter.emit();
    expect(info).not.toHaveBeenCalled();
    expect(group).not.toHaveBeenCalled();
  });

  it("logs the profile once however many times it is asked", () => {
    vi.spyOn(console, "info").mockImplementation(() => {});
    const group = vi.spyOn(console, "groupCollapsed").mockImplementation(() => {});
    vi.spyOn(console, "groupEnd").mockImplementation(() => {});
    const reporter = new PerfConsole(() => makeSnapshot());
    reporter.logProfile(makeProfile());
    reporter.logProfile(makeProfile());
    expect(group).toHaveBeenCalledTimes(1);
  });

  it("stays silent while the sampler has nothing to report", () => {
    const info = vi.spyOn(console, "info").mockImplementation(() => {});
    new PerfConsole(() => null).emit();
    expect(info).not.toHaveBeenCalled();
  });

  it("emits on the interval, and stops when stopped", () => {
    vi.useFakeTimers();
    const info = vi.spyOn(console, "info").mockImplementation(() => {});
    const reporter = new PerfConsole(() => makeSnapshot(), true, 1000);
    reporter.start();
    vi.advanceTimersByTime(3000);
    expect(info).toHaveBeenCalledTimes(3);

    reporter.stop();
    vi.advanceTimersByTime(5000);
    expect(info).toHaveBeenCalledTimes(3);
  });

  it("start is idempotent — a second call does not double the rate", () => {
    vi.useFakeTimers();
    const info = vi.spyOn(console, "info").mockImplementation(() => {});
    const reporter = new PerfConsole(() => makeSnapshot(), true, 1000);
    reporter.start();
    reporter.start();
    vi.advanceTimersByTime(2000);
    expect(info).toHaveBeenCalledTimes(2);
    reporter.stop();
  });

  it("stop is safe before start", () => {
    expect(() => new PerfConsole(() => makeSnapshot()).stop()).not.toThrow();
  });
});
