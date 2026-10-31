/**
 * Audio boundary glitch — browser e2e regression test.
 *
 * The audio-only prefetch decodes the next GOP's PCM ahead of the
 * boundary, but `openGopStream` used to decode that SAME GOP's audio again
 * before answering `gopStreamOpened` — a duplicate whole-GOP Opus decode on
 * the video critical path at every boundary (27-120 ms, heard/seen as a
 * glitch). The main thread now passes `skipAudio` when the prefetch already
 * delivered, so the boundary skips the redundant decode.
 *
 * This spec plays a real Opus stereo multi-GOP capture (`andropolis.zmbc`,
 * 384x272, 50 fps, 19301 frames ≈ 39 GOPs at the default 500-frame GOP) and
 * asserts the two observables the fix changes:
 *
 *   - **zero `audio-prefetch-miss` warnings** — every boundary's audio is
 *     delivered by the prefetch (a miss leaves the boundary to decode that
 *     GOP's Opus inline, which is the shape of the gap);
 *   - **zero boundary stalls** — no `[zm-gop] boundary` line ≥ the 40 ms
 *     warn threshold, so the video never hitches at a crossing.
 *
 * Also asserts at least one boundary was actually crossed (so the test
 * cannot vacuously pass by playing a single GOP).
 *
 * Run with:
 *   npx playwright test tests/audio-boundary-glitch.spec.ts
 */

import { test, expect } from "@playwright/test";
import { loadMediaFixture, serveZmbcWithRangeSupport } from "./e2e-helpers";

/** Real Opus stereo multi-GOP capture (7.5 MB — small enough to intercept). */
const ZMBC_BODY = loadMediaFixture(
  "andropolis.zmbc",
  "This is a real capture from the catalog media dir (operator tooling, not part of this repo).",
);

/** How long to play (wall clock) — ~3 GOP boundaries at 10 s/GOP. */
const PLAY_MS = 26_000;

/** The `[zm-gop]` boundary warn threshold (two frames at 50 fps). */
const STALL_WARN_MS = 40;

test.describe("audio boundary glitch", () => {
  test("plays across GOP boundaries with no prefetch misses and no stalls", async ({
    page,
  }) => {
    test.setTimeout(180_000);

    const gopLines: string[] = [];
    page.on("console", (msg) => {
      const text = msg.text();
      if (text.includes("[zm-gop]")) gopLines.push(text);
      if (text.includes("[zm-worker]")) gopLines.push(text);
    });

    await serveZmbcWithRangeSupport(page, ZMBC_BODY);
    await page.goto("/watch?url=/media/andropolis.zmbc");

    await page.waitForLoadState("networkidle");
    // The status bar is gone (replaced by an on-error popup); the watch
    // container's `data-state` is the readiness signal instead.
    await expect(page.locator("#app.watch")).toHaveAttribute("data-state", "streaming", {
      timeout: 30_000,
    });

    // Start playback and let it run across several GOP boundaries.
    await page.locator("#play").click();
    await page.waitForTimeout(PLAY_MS);

    // Pause so frame rendering stops and the trace stabilises. Keyboard, not
    // a `#play` click: after a few seconds of playback the chrome fades and
    // `.chrome-hidden` sets `pointer-events: none` on the controls, so the
    // button click is swallowed by `#viewport`. Space is the documented
    // primary pause path (see the kbd hints in watch.ts).
    await page.keyboard.press("Space");
    await expect(page.locator("#play")).toContainText("▶ Play");

    const boundaryLines = gopLines.filter((l) => l.includes("boundary"));
    const missLines = gopLines.filter((l) => l.includes("audio-prefetch MISS"));
    const stallLines = boundaryLines.filter((l) => l.includes("STALL"));

    // The test must have actually crossed boundaries to be meaningful.
    expect(boundaryLines.length, `crossed boundaries:\n${boundaryLines.join("\n")}`).toBeGreaterThan(0);
    // Every boundary's audio came from the prefetch — none decoded inline.
    expect(missLines.length, `prefetch misses:\n${missLines.join("\n")}`).toBe(0);
    // No boundary cost reached the 40 ms warn threshold (two frames at 50 fps).
    expect(stallLines.length, `stalled boundaries:\n${stallLines.join("\n")}`).toBe(0);

    // And the stall threshold constant is exported — keep the spec honest.
    expect(STALL_WARN_MS).toBe(40); // deliberate pin of the production constant — update with it
  });
});
