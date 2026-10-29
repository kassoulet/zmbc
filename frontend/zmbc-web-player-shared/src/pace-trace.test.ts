/**
 * @vitest-environment jsdom
 *
 * Unit tests for the playback-pacing trace.
 *
 * The trace is the instrument that identified the resync-lurch defect, so the
 * properties asserted here are the ones that made it diagnostic: a resync is
 * always visible in the log (it is the symptom a viewer reports), the stats
 * separate "how far behind" from "how much was skipped", and the whole thing
 * is inert in Node so it cannot pollute the rest of the suite.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  installPaceTraceHook,
  isDisplayLimitedSkip,
  paceVsyncMs,
  tracePaceVsync,
  paceTraceStats,
  tracePace,
  tracePaceReset,
  tracePaceSummary,
} from "./pace-trace";

describe("pace-trace", () => {
  beforeEach(() => {
    tracePaceReset("test");
    vi.spyOn(console, "warn").mockImplementation(() => {});
    vi.spyOn(console, "log").mockImplementation(() => {});
    vi.spyOn(console, "debug").mockImplementation(() => {});
  });

  afterEach(() => {
    vi.restoreAllMocks();
    delete (window as Window).__zmbcPaceTraceDisabled;
  });

  it("starts from a clean slate", () => {
    expect(paceTraceStats()).toEqual({
      displayDrops: 0,
      displayHz: 0,
      late: 0,
      lateFrames: 0,
      maxLateMs: 0,
      p95LateMs: 0,
      blocked: 0,
      resyncs: 0,
      resyncFrames: 0,
      maxResyncJump: 0,
    });
  });

  it("counts late ticks and the intervals they missed separately", () => {
    // "How often" and "how far behind" are different questions: one long
    // stall and five short ones need telling apart.
    tracePace({ kind: "late", frame: 10, lateMs: 25, frames: 1 });
    tracePace({ kind: "late", frame: 40, lateMs: 80, frames: 3 });
    const s = paceTraceStats();
    expect(s.late).toBe(2);
    expect(s.lateFrames).toBe(4);
    expect(s.maxLateMs).toBe(80);
  });

  it("warns on a multi-interval late tick and stays quiet for a single one", () => {
    // One dropped interval happens on any machine; two in a row is where a
    // viewer starts to see it, so only that reaches `warn`.
    tracePace({ kind: "late", frame: 1, lateMs: 21, frames: 1 });
    expect(console.warn).not.toHaveBeenCalled();
    expect(console.debug).toHaveBeenCalled();

    tracePace({ kind: "late", frame: 2, lateMs: 60, frames: 2 });
    expect(console.warn).toHaveBeenCalledWith(
      expect.stringContaining("2 intervals missed"),
    );
  });

  it("always warns on a resync, and records the jump size", () => {
    // A resync is a visible jump in the picture. It is the single most
    // informative line when someone reports a stutter, so it must never be
    // hidden behind the default-off debug level.
    tracePace({ kind: "resync", frame: 100, toFrame: 105, frames: 4 });
    tracePace({ kind: "resync", frame: 200, toFrame: 212, frames: 11 });
    expect(console.warn).toHaveBeenCalledWith(
      expect.stringContaining("resync f100 → f105 (+4 frames"),
    );
    const s = paceTraceStats();
    expect(s.resyncs).toBe(2);
    expect(s.resyncFrames).toBe(15);
    expect(s.maxResyncJump).toBe(11);
  });

  it("counts blocked ticks apart from late ones", () => {
    // A blocked tick says the cost is downstream in decode/render; a late
    // tick says the loop itself did not get there in time.
    tracePace({ kind: "blocked", frame: 7 });
    const s = paceTraceStats();
    expect(s.blocked).toBe(1);
    expect(s.late).toBe(0);
  });

  it("reports p95 lateness over the window", () => {
    for (const ms of [10, 20, 30, 40, 100]) {
      tracePace({ kind: "late", frame: 1, lateMs: ms, frames: 1 });
    }
    // Nearest-rank p95 over 5 samples is the largest.
    expect(paceTraceStats().p95LateMs).toBe(100);
  });

  it("summarises a healthy session as having kept up", () => {
    tracePace({ kind: "blocked", frame: 1 });
    tracePaceSummary(true);
    expect(console.log).toHaveBeenCalledWith(expect.stringContaining("kept up"));
    expect(console.warn).not.toHaveBeenCalled();
  });

  it("summarises an unhealthy session at warn level with both counts", () => {
    tracePace({ kind: "late", frame: 1, lateMs: 40, frames: 2 });
    tracePace({ kind: "resync", frame: 2, toFrame: 6, frames: 4 });
    tracePaceSummary(true);
    expect(console.warn).toHaveBeenCalledWith(
      expect.stringMatching(/1 late ticks.*2 intervals missed.*1 resyncs.*4 frames skipped/s),
    );
  });

  it("prints the summary once unless forced", () => {
    tracePaceSummary();
    tracePaceSummary();
    expect(console.log).toHaveBeenCalledTimes(1);
    tracePaceSummary(true);
    expect(console.log).toHaveBeenCalledTimes(2);
  });

  it("reset clears the session", () => {
    tracePace({ kind: "resync", frame: 1, toFrame: 6, frames: 5 });
    tracePaceReset("next");
    expect(paceTraceStats().resyncs).toBe(0);
    expect(paceTraceStats().resyncFrames).toBe(0);
  });

  it("goes fully silent when disabled", () => {
    (window as Window).__zmbcPaceTraceDisabled = true;
    tracePace({ kind: "resync", frame: 1, toFrame: 9, frames: 8 });
    tracePace({ kind: "late", frame: 1, lateMs: 99, frames: 4 });
    tracePaceSummary(true);
    expect(console.warn).not.toHaveBeenCalled();
    expect(console.log).not.toHaveBeenCalled();
    // Counters stay untouched too — a disabled trace must not pretend to
    // have data the overlay would then display.
    expect(paceTraceStats().resyncs).toBe(0);
  });

  it("installs and removes the window hook", () => {
    expect(window.__zmbcPaceTrace).toBeUndefined();
    const cleanup = installPaceTraceHook();
    expect(typeof window.__zmbcPaceTrace).toBe("function");
    window.__zmbcPaceTrace!();
    expect(console.log).toHaveBeenCalled();
    cleanup();
    expect(window.__zmbcPaceTrace).toBeUndefined();
  });

  describe("display-limited skips", () => {
    const feed = (gap: number) => { for (let i = 0; i < 30; i++) tracePaceVsync(gap); };

    it("explains one skipped frame per refresh when 70 fps meets 60 Hz", () => {
      feed(16.67);
      expect(isDisplayLimitedSkip(1, 1000 / 70)).toBe(true);
      expect(isDisplayLimitedSkip(2, 1000 / 70)).toBe(false); // a real stall
    });

    it("explains nothing when the display is faster than the video", () => {
      feed(6.94); // 144 Hz
      expect(isDisplayLimitedSkip(1, 1000 / 70)).toBe(false);
    });

    it("ignores stalls and hidden-tab gaps, and needs samples first", () => {
      feed(16.67);
      for (let i = 0; i < 30; i++) tracePaceVsync(500);
      expect(paceVsyncMs()).toBeCloseTo(16.67, 1);
    });

    it("counts a display skip apart from late ticks", () => {
      tracePace({ kind: "display", frames: 1 });
      tracePace({ kind: "display", frames: 1 });
      const s = paceTraceStats();
      expect(s.displayDrops).toBe(2);
      expect(s.late).toBe(0);
    });
  });
});
