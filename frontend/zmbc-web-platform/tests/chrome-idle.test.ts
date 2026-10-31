// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { attachChromeIdle } from "../src/chrome-idle";

describe("attachChromeIdle", () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  it("hides the chrome after idle while playing, and wakes on activity", () => {
    const root = document.createElement("div");
    let playing = true;
    const detach = attachChromeIdle(root, () => playing, 1000);

    vi.advanceTimersByTime(1500);
    expect(root.classList.contains("chrome-hidden")).toBe(true);

    document.dispatchEvent(new Event("mousemove"));
    expect(root.classList.contains("chrome-hidden")).toBe(false);

    vi.advanceTimersByTime(1500);
    expect(root.classList.contains("chrome-hidden")).toBe(true);

    detach();
    expect(root.classList.contains("chrome-hidden")).toBe(false);
    playing = false;
  });

  it("keeps the chrome up while paused", () => {
    const root = document.createElement("div");
    const detach = attachChromeIdle(root, () => false, 1000);
    vi.advanceTimersByTime(10_000);
    expect(root.classList.contains("chrome-hidden")).toBe(false);
    detach();
  });
});
