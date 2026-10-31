import { describe, expect, it } from "vitest";

import { EtaTracker, formatEta } from "../src/eta";

describe("formatEta", () => {
  it("formats seconds, minutes and hours", () => {
    expect(formatEta(0)).toBe("0s");
    expect(formatEta(8.4)).toBe("8s");
    expect(formatEta(59.6)).toBe("1m 00s");
    expect(formatEta(80)).toBe("1m 20s");
    expect(formatEta(3600 + 5 * 60)).toBe("1h 05m");
  });

  it("says nothing rather than inventing a value", () => {
    expect(formatEta(Number.NaN)).toBe("?");
    expect(formatEta(-5)).toBe("?");
  });
});

describe("EtaTracker", () => {
  it("stays silent until it has watched enough of the phase", () => {
    let now = 0;
    const tracker = new EtaTracker(() => now);

    expect(tracker.update(0.05)).toBeNull();
    now = 400; // inside the warm-up window
    expect(tracker.update(0.1)).toBeNull();
  });

  it("estimates the remaining time from a steady rate", () => {
    let now = 0;
    const tracker = new EtaTracker(() => now);

    expect(tracker.update(0)).toBeNull();
    now = 1000;
    expect(tracker.update(0.1)).toBeCloseTo(9, 5); // 10% in 1 s → 9 s left
    now = 3000;
    expect(tracker.update(0.3)).toBeCloseTo(7, 5);
    now = 5000;
    expect(tracker.text(0.5)).toMatch(/^~\d+s left$/);
  });

  it("ignores a stalled fraction instead of reporting infinity", () => {
    let now = 0;
    const tracker = new EtaTracker(() => now);
    tracker.update(0);
    now = 1000;
    const first = tracker.update(0.2);
    now = 4000;
    expect(tracker.update(0.2)).toBe(first);
  });

  it("restarts its window when a new phase begins", () => {
    let now = 0;
    const tracker = new EtaTracker(() => now);
    tracker.update(0);
    now = 1000;
    tracker.update(0.6);
    now = 2000;
    // Encode reached 100% and the upload started: 5%, not a step backwards.
    expect(tracker.update(0.05)).toBeNull();
    now = 3000;
    expect(tracker.update(0.15)).toBeCloseTo((1 - 0.15) / 0.1, 5);
  });

  it("reports completion without an estimate", () => {
    let now = 0;
    const tracker = new EtaTracker(() => now);
    tracker.update(0.5);
    now = 1000;
    expect(tracker.update(1)).toBe(0);
    expect(tracker.text(1)).toBe("almost done");
  });

  it("says 'almost done' for a sub-second estimate", () => {
    let now = 0;
    const tracker = new EtaTracker(() => now);
    tracker.update(0);
    now = 1000;
    tracker.update(0.99);
    now = 2000;
    const eta = tracker.update(0.999);
    expect(eta).not.toBeNull();
    expect(eta).toBeLessThan(3);
    expect(tracker.text(0.999)).toBe("almost done");
  });
});
