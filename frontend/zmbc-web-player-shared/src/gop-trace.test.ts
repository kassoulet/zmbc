import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import {
  traceGop,
  traceGopReset,
  traceGopSummary,
  installGopTraceHook,
} from "./gop-trace";

/** The module is deliberately inert outside a browser so vitest output stays
 *  clean; these tests stub a minimal `window` to exercise it. */
function withWindow(fn: () => void): void {
  vi.stubGlobal("window", { location: { search: "" } });
  try {
    fn();
  } finally {
    vi.unstubAllGlobals();
  }
}

describe("gop-trace", () => {
  let logs: string[];
  let warns: string[];
  let infos: string[];

  beforeEach(() => {
    logs = [];
    warns = [];
    infos = [];
    vi.spyOn(console, "log").mockImplementation((m: any) => void logs.push(String(m)));
    vi.spyOn(console, "warn").mockImplementation((m: any) => void warns.push(String(m)));
    vi.spyOn(console, "info").mockImplementation((m: any) => void infos.push(String(m)));
    vi.spyOn(console, "debug").mockImplementation(() => {});
  });

  afterEach(() => {
    vi.restoreAllMocks();
  });

  it("is inert outside a browser so test output stays clean", () => {
    traceGopReset("x");
    traceGop({ kind: "boundary", block: 1, ms: 500 });
    traceGopSummary();
    expect(logs).toEqual([]);
    expect(warns).toEqual([]);
    expect(infos).toEqual([]);
  });

  it("flags a slow boundary as a stall but logs a fast one plainly", () => {
    withWindow(() => {
      traceGopReset("v.zmbc");
      traceGop({ kind: "boundary", block: 1, frame: 255, ms: 2 });
      traceGop({ kind: "boundary", block: 2, frame: 510, ms: 300 });
      expect(logs.some((l) => l.includes("blk#1"))).toBe(true);
      expect(logs.some((l) => l.includes("STALL"))).toBe(false);
      const stall = warns.find((l) => l.includes("STALL"));
      expect(stall).toBeDefined();
      expect(stall).toContain("blk#2");
      expect(stall).toContain("300ms");
    });
  });

  it("warns only on the predecode reasons that make a boundary synchronous", () => {
    withWindow(() => {
      traceGopReset();
      // Benign — the pipeline is working; must not shout.
      traceGop({ kind: "predecode", block: 1, reason: "ready" });
      traceGop({ kind: "predecode", block: 2, reason: "in-flight" });
      traceGop({ kind: "predecode", block: 3, reason: "launched" });
      expect(warns).toEqual([]);
      // These two mean the next boundary pays for a synchronous decode.
      traceGop({ kind: "predecode", block: 4, reason: "pixel-ceiling" });
      traceGop({ kind: "predecode", block: 5, reason: "prefetch-behind" });
      expect(warns).toHaveLength(2);
      expect(warns[0]).toContain("pixel-ceiling");
      expect(warns[1]).toContain("prefetch-behind");
    });
  });

  it("reports a silent GOP — the state a degraded Opus decode leaves behind", () => {
    withWindow(() => {
      traceGopReset();
      traceGop({ kind: "audio-silent", frame: 2040 });
      expect(warns[0]).toContain("SILENT");
      expect(warns[0]).toContain("f2040");
    });
  });

  it("summarises boundary cost, swap-ins, sync decodes and silent GOPs", () => {
    withWindow(() => {
      traceGopReset("demo.zmbc");
      traceGop({ kind: "boundary", block: 1, ms: 4 });
      traceGop({ kind: "boundary", block: 2, ms: 200 });
      traceGop({ kind: "swap", block: 1 });
      traceGop({ kind: "sync-decode", block: 2, ms: 190 });
      traceGop({ kind: "audio-silent", frame: 10 });
      traceGop({ kind: "predecode", block: 2, reason: "pixel-ceiling" });
      traceGopSummary();

      const sum = infos.find((l) => l.includes("SUMMARY"));
      expect(sum).toBeDefined();
      expect(sum).toContain("demo.zmbc");
      expect(sum).toContain("2 boundaries");
      expect(sum).toContain("1 over 40ms");
      expect(sum).toContain("1 pre-decoded swap-ins");
      expect(sum).toContain("1 synchronous decodes");
      expect(sum).toContain("1 silent GOPs");
      expect(sum).toContain("pixel-ceiling 1×");
      // The ceiling + sync-decode combination gets an explanatory follow-up,
      // since that pairing IS the "stops at every GOP boundary" diagnosis.
      expect(infos.some((l) => l.includes("lookahead ceiling"))).toBe(true);
    });
  });

  it("prints the summary once per session, and again after a reset", () => {
    withWindow(() => {
      traceGopReset();
      traceGop({ kind: "boundary", block: 1, ms: 1 });
      traceGopSummary();
      traceGopSummary();
      expect(infos.filter((l) => l.includes("SUMMARY"))).toHaveLength(1);
      traceGopReset();
      traceGop({ kind: "boundary", block: 1, ms: 1 });
      traceGopSummary();
      expect(infos.filter((l) => l.includes("SUMMARY"))).toHaveLength(2);
    });
  });

  it("stays silent when a session recorded no boundaries", () => {
    withWindow(() => {
      traceGopReset();
      traceGopSummary();
      expect(infos).toEqual([]);
    });
  });

  it("__zmbcGopTrace() dumps on demand, repeatedly", () => {
    const win: any = { location: { search: "" } };
    vi.stubGlobal("window", win);
    try {
      traceGopReset();
      traceGop({ kind: "boundary", block: 1, ms: 1 });
      const dispose = installGopTraceHook();
      expect(typeof win.__zmbcGopTrace).toBe("function");
      win.__zmbcGopTrace();
      win.__zmbcGopTrace();
      expect(infos.filter((l) => l.includes("SUMMARY"))).toHaveLength(2);
      dispose();
      expect(win.__zmbcGopTrace).toBeUndefined();
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("honours the ?no-gop-trace opt-out", () => {
    vi.stubGlobal("window", { location: { search: "?no-gop-trace" } });
    try {
      traceGopReset();
      traceGop({ kind: "boundary", block: 1, ms: 999 });
      traceGopSummary();
      expect([...logs, ...warns, ...infos]).toEqual([]);
    } finally {
      vi.unstubAllGlobals();
    }
  });
});
