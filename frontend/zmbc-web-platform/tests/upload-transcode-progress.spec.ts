/**
 * Upload transcode progress regression test.
 *
 * The WASM encoder used to fire progress events only after each GOP
 * completed, but its content-zoom probe pass decodes ~5/6 of the stream
 * BEFORE the first GOP — so the progress bar sat frozen for minutes on
 * large captures (the-wild-bunch.avi: 194 s to the first tick).
 *
 * The probe pass was then removed entirely (`63a2be8`: per-GOP integer-zoom
 * detection from ALL frames), and with it the frozen-bar risk: `encoder.rs`
 * now fires an immediate initial tick (`cb(0.01)`) before any work, then one
 * tick per GOP sealing, spanning the whole bar (`cb(gop_idx / total_gops)`
 * ending at exactly 1.0). The `#/upload` route consumes that via
 * `encode-worker.ts` (shared with `#/encode`).
 *
 * This spec drives a 2048-frame synthetic AVI (9 GOPs at the default
 * 255-frame GOP size) through the real `#/upload` transcode flow
 * (drop → probe → Transcode → worker) and asserts the progress contract on
 * the upload progress UI:
 *   - the first displayed tick is small (≤10%) — proving the immediate
 *     pre-work tick (the pre-fix behavior showed the first GOP's 50% as
 *     the very first tick)
 *   - the displayed percentage sequence is monotonic non-decreasing
 *   - at least one tick per GOP plus the initial tick fires (per-GOP
 *     reporting, not a single lump at the end)
 *   - the bar ends at 100% and the transcode result shows the correct
 *     frame count (end-to-end sanity)
 *
 * Requires the Vite dev server (Playwright's `webServer` starts it). Run:
 *   npx playwright test tests/upload-transcode-progress.spec.ts
 */

import { test, expect } from "@playwright/test";
import { buildMultiFrameAvi } from "./_avi-fixtures";

/** Frames in the synthetic AVI — 9 GOPs at the default 255-frame GOP size, so
 *  the per-GOP progress contract yields 1 initial + 9 GOP ticks. */
const FRAME_COUNT = 2048;

/** Expected ticks: the immediate pre-work tick plus one per sealed GOP. */
const MIN_TICKS = 1 + Math.ceil(FRAME_COUNT / 255);

/** Synthetic many-frame AVI built at spec-load time (no disk fixture needed). */
const AVI_BUFFER = Buffer.from(buildMultiFrameAvi(FRAME_COUNT));

test.describe("upload AVI transcode progress", () => {
  test("progress fires early and monotonically through the #/upload transcode path", async ({
    page,
  }) => {
    test.setTimeout(120_000);

    // `#/upload` is a signed-in view now (the Worker refuses an unauthenticated
    // presign), so give the page a mock session before it loads.
    await page.addInitScript(() => {
      sessionStorage.setItem(
        "zmbc-mock-user",
        JSON.stringify({ id: "user_x", name: "Tester", username: "t@x.test", email: "t@x.test", avatar: "👤" }),
      );
    });

    await page.goto("/upload");
    await page.waitForLoadState("networkidle");

    // Wait for the encoder WASM to be ready (status text is set after
    // encoderInit() resolves on the main thread).
    await expect(page.locator("#upload-status")).toContainText(
      "Drop a .zmbc, .avi or .mkv file to begin",
      { timeout: 30_000 },
    );

    // Install a progress recorder on the pct readout BEFORE starting the
    // transcode. Records every textContent change of #upload-progress-pct
    // (driven by the worker's progress messages) into window.__recordedProgress.
    await page.evaluate(() => {
      const el = document.getElementById("upload-progress-pct") as HTMLElement | null;
      if (!el) throw new Error("#upload-progress-pct not found");
      (window as any).__recordedProgress = [];
      const obs = new MutationObserver(() => {
        (window as any).__recordedProgress.push(el.textContent);
      });
      obs.observe(el, { childList: true, characterData: true, subtree: true });
      (window as any).__progressObserver = obs;
    });

    // Drop the synthetic many-frame AVI.
    await page.locator("#upload-file-input").setInputFiles({
      name: "manyframes.avi",
      mimeType: "video/x-msvideo",
      buffer: AVI_BUFFER,
    });

    // Wait for the probe to complete and the Transcode button to appear.
    await expect(page.locator("#upload-transcode-btn")).toBeVisible({ timeout: 20_000 });
    await expect(page.locator("#upload-transcode-btn")).toBeEnabled({ timeout: 20_000 });

    // Start the transcode.
    const t0 = Date.now();
    await page.locator("#upload-transcode-btn").click();

    // Progress section should appear immediately.
    await expect(page.locator("#upload-progress-section")).toBeVisible({ timeout: 10_000 });

    // First progress tick should arrive quickly (probe-phase reporting).
    await expect(page.locator("#upload-progress-pct")).not.toHaveText("0%", { timeout: 30_000 });
    const timeToFirstTickMs = Date.now() - t0;

    // Wait for the transcode to finish (progress text shows "Transcode complete!")
    await expect(page.locator("#upload-progress-text")).toContainText(
      "Transcode complete!",
      { timeout: 90_000 },
    );
    const timeToCompleteMs = Date.now() - t0;

    // Regression fence: the download result card must appear once the
    // transcode finishes. `showTranscodeResult()` early-returns when
    // #upload-transcode-result is missing from the DOM, silently leaving
    // the progress section on screen forever with no way to download or
    // continue — this assertion catches that exact regression.
    await expect(page.locator("#upload-transcode-result")).toBeVisible({ timeout: 10_000 });
    await expect(page.locator("#upload-download-btn")).toBeVisible();

    // The result must report the correct frame count (end-to-end sanity).
    // The detail area renders it via `toLocaleString()` (e.g. "2,048").
    await expect(page.locator("#upload-progress-detail")).toContainText(
      FRAME_COUNT.toLocaleString(),
    );

    // ── Progress contract assertions ──────────────────────────────────
    const recorded = await page.evaluate(() => (window as any).__recordedProgress ?? []);
    const values = recorded
      .map((s: unknown) => parseInt(String(s), 10))
      .filter((v: number) => Number.isFinite(v));

    // Log a truncated view for diagnosability in CI output.
    const seqPreview =
      values.length > 16
        ? `${values.slice(0, 8).join(",")},…,${values.slice(-8).join(",")}`
        : values.join(",");
    console.log(
      `[upload-progress] ${values.length} ticks, first=${values[0] ?? "?"}%, ` +
        `last=${values[values.length - 1] ?? "?"}%, ` +
        `t_first=${timeToFirstTickMs}ms, t_done=${timeToCompleteMs}ms, ` +
        `sequence=${seqPreview}`,
    );

    // Disconnect the recorder — no longer needed past this point.
    await page.evaluate(() => {
      const obs = (window as any).__progressObserver as MutationObserver | undefined;
      if (obs) obs.disconnect();
    });

    // 1. Immediate pre-work reporting: the first displayed tick must be
    //    small (encoder.rs fires `cb(0.01)` before any work). The old
    //    behavior showed the first GOP's 50% as the very first tick — this
    //    assertion is the regression fence.
    expect(values[0], "first tick should be small (pre-work tick)").toBeGreaterThanOrEqual(1);
    expect(values[0], "first tick should be ≤10%").toBeLessThanOrEqual(10);

    // 2. The encoder guarantees monotonic progress — the displayed sequence
    //    must never regress.
    for (let i = 1; i < values.length; i++) {
      expect(
        values[i],
        `tick ${i} regressed below tick ${i - 1} (${values[i - 1]} → ${values[i]})`,
      ).toBeGreaterThanOrEqual(values[i - 1]);
    }

    // 3. One tick per sealed GOP plus the immediate pre-work tick — the
    //    per-GOP contract (2048 frames ÷ 255-frame GOP = 9 GOPs → ≥ 10
    //    distinct percentages). A single lump at the end regresses the
    //    frozen-bar fix this test exists to fence.
    expect(
      values.length,
      `expected ≥ ${MIN_TICKS} progress ticks (per-GOP reporting)`,
    ).toBeGreaterThanOrEqual(MIN_TICKS);

    // 4. Ends at 100%.
    expect(values[values.length - 1]).toBe(100);
  });
});
