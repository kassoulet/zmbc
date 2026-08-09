/**
 * @vitest-environment node
 *
 * fetch-trace tests. The module is browser-only by design (inert in Node,
 * where `window` is undefined), so tests simulate a browser by installing a
 * minimal fake `window` on `globalThis` and restoring it afterwards.
 */

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  installFetchTraceHook,
  traceFetch,
  traceReset,
  traceSummary,
} from "./fetch-trace";

/** The few `window` members the trace module touches. */
interface FakeWindow {
  __zmbcFetchTrace?: () => void;
  __zmbcFetchTraceDisabled?: boolean;
  location?: { search: string };
}

type GlobalWithWindow = { window?: FakeWindow };

/** Install a minimal fake browser `window`; returns it for assertions. */
function installFakeWindow(opts: { search?: string; disabled?: boolean } = {}): FakeWindow {
  const win: FakeWindow = {};
  if (opts.search !== undefined) win.location = { search: opts.search };
  if (opts.disabled !== undefined) win.__zmbcFetchTraceDisabled = opts.disabled;
  (globalThis as GlobalWithWindow).window = win;
  return win;
}

function removeFakeWindow(): void {
  delete (globalThis as GlobalWithWindow).window;
}

describe("fetch-trace", () => {
  let logSpy: ReturnType<typeof vi.fn>;
  let debugSpy: ReturnType<typeof vi.fn>;
  let infoSpy: ReturnType<typeof vi.fn>;

  beforeEach(() => {
    logSpy = vi.spyOn(console, "log").mockImplementation(() => {});
    debugSpy = vi.spyOn(console, "debug").mockImplementation(() => {});
    infoSpy = vi.spyOn(console, "info").mockImplementation(() => {});
  });

  afterEach(() => {
    removeFakeWindow();
    traceReset();
    vi.restoreAllMocks();
  });

  it("is inert in Node (no window): no logs, no counters", () => {
    traceFetch({ kind: "video-range", url: "https://cdn/v.zmbc", rangeStart: 0, rangeEnd: 9, bytes: 10, status: 206 });
    traceSummary();
    expect(logSpy).not.toHaveBeenCalled();
    expect(infoSpy).not.toHaveBeenCalled();
    expect(debugSpy).not.toHaveBeenCalled();
  });

  it("logs each network fetch with range, bytes, status and running totals", () => {
    installFakeWindow();
    traceFetch({ kind: "video-range", url: "https://cdn.example.com/xtal_004.zmbc", rangeStart: 0, rangeEnd: 1048575, bytes: 1048576, status: 206 });
    traceFetch({ kind: "initial", url: "https://cdn.example.com/xtal_004.zmbc", rangeStart: 0, rangeEnd: 1048575, bytes: 1048576, status: 206 });
    expect(logSpy).toHaveBeenCalledTimes(2);
    const first = logSpy.mock.calls[0][0] as string;
    const second = logSpy.mock.calls[1][0] as string;
    expect(first).toContain("[zm-fetch] video-range bytes=0-1048575 → 1.0 MiB HTTP 206");
    expect(first).toContain("cdn.example.com/xtal_004.zmbc");
    // Running totals: first request → #1 · 1.0 MiB; second → #2 · 2.0 MiB.
    expect(first).toContain("#1 · 1.0 MiB");
    expect(second).toContain("#2 · 2.0 MiB");
  });

  it("reports cache-served reads at debug level WITHOUT touching network totals", () => {
    installFakeWindow();
    // One real network fetch, then two reads served from that same chunk.
    traceFetch({ kind: "video-range", url: "https://cdn/v.zmbc", rangeStart: 0, rangeEnd: 9, bytes: 10, status: 206 });
    traceFetch({ kind: "video-cache", url: "https://cdn/v.zmbc", rangeStart: 0, rangeEnd: 9, bytes: 10, fromCache: true });
    traceFetch({ kind: "video-cache", url: "https://cdn/v.zmbc", rangeStart: 0, rangeEnd: 9, bytes: 10, fromCache: true });
    expect(debugSpy).toHaveBeenCalledTimes(2);
    expect(logSpy).toHaveBeenCalledTimes(1);
    expect(debugSpy.mock.calls[0][0] as string).toContain("served from cache");
    // Cache reads do not advance the network request counter or volume.
    expect(debugSpy.mock.calls[0][0] as string).toContain("#1 · 10B · 1 cache-hit");
    expect(debugSpy.mock.calls[1][0] as string).toContain("#1 · 10B · 2 cache-hits");
  });

  it("traceReset starts a fresh session (counters restart, summary re-arms)", () => {
    installFakeWindow();
    traceFetch({ kind: "video-range", url: "https://cdn/a.zmbc", bytes: 100, status: 206 });
    traceReset("https://cdn/b.zmbc");
    traceFetch({ kind: "video-range", url: "https://cdn/b.zmbc", bytes: 200, status: 206 });
    const last = logSpy.mock.calls.at(-1)![0] as string;
    expect(last).toContain("#1 · 200B"); // not #2 · 300B
  });

  it("traceSummary prints once per session, network-only headline + per-kind breakdown", () => {
    installFakeWindow();
    traceReset("https://cdn/xtal_004.zmbc");
    traceFetch({ kind: "video-range", url: "https://cdn/xtal_004.zmbc", bytes: 1048576, status: 206 });
    traceFetch({ kind: "video-range", url: "https://cdn/xtal_004.zmbc", bytes: 524288, status: 206 });
    traceFetch({ kind: "initial", url: "https://cdn/xtal_004.zmbc", bytes: 1048576, status: 206 });
    traceFetch({ kind: "meta", url: "https://cdn/xtal_004.meta.json", status: 200 });
    // 5 reads served from the fetched chunk: counted as cache, not volume.
    traceFetch({ kind: "video-cache", url: "https://cdn/xtal_004.zmbc", bytes: 1048576, fromCache: true });
    traceSummary();
    traceSummary(); // second call is a no-op
    expect(infoSpy).toHaveBeenCalledTimes(1);
    const summary = infoSpy.mock.calls[0][0] as string;
    expect(summary).toContain("[zm-fetch] SUMMARY (cdn/xtal_004.zmbc)");
    // Headline stays network-only: 4 requests, 2.5 MiB, 1 cache hit.
    expect(summary).toContain("4 requests · 2.5 MiB · 1 cache hit");
    // Per-kind breakdown: video-range bytes = 1.0 MiB + 512 KiB.
    expect(summary).toContain("video-range 2×1.5 MiB");
    // Unknown-byte fetches count toward requests but not volume.
    expect(summary).toContain("meta 1×?");
    expect(summary).toContain("video-cache 1×1.0 MiB");
  });

  it("respects window.__zmbcFetchTraceDisabled", () => {
    installFakeWindow({ disabled: true });
    traceFetch({ kind: "video-range", url: "https://cdn/v.zmbc", bytes: 10, status: 206 });
    traceSummary();
    expect(logSpy).not.toHaveBeenCalled();
    expect(infoSpy).not.toHaveBeenCalled();
  });

  it("respects the ?no-fetch-trace URL query", () => {
    installFakeWindow({ search: "?no-fetch-trace" });
    traceFetch({ kind: "video-range", url: "https://cdn/v.zmbc", bytes: 10, status: 206 });
    expect(logSpy).not.toHaveBeenCalled();
  });

  it("installFetchTraceHook installs __zmbcFetchTrace and restores on dispose", () => {
    const fakeWin = installFakeWindow();
    const previous = vi.fn();
    fakeWin.__zmbcFetchTrace = previous;
    const dispose = installFetchTraceHook();
    expect(fakeWin.__zmbcFetchTrace).not.toBe(previous);
    traceFetch({ kind: "video-range", url: "https://cdn/v.zmbc", bytes: 10, status: 206 });
    fakeWin.__zmbcFetchTrace?.();
    expect(infoSpy).toHaveBeenCalledTimes(1);
    dispose();
    expect(fakeWin.__zmbcFetchTrace).toBe(previous);
  });
});
