/**
 * Upload transcode progress regression test.
 *
 * The WASM encoder used to fire progress events only after each GOP
 * completed, but its content-zoom probe pass decodes ~5/6 of the stream
 * BEFORE the first GOP — so the progress bar sat frozen for minutes on
 * large captures (the-wild-bunch.avi: 194 s to the first tick).
 *
 * `encoder.rs` now reports progress during the probe phase (initial tick at
 * ~1%, throttled probe ticks, park at 42%, then per-GOP ticks to 100%).
 * The `#/upload` route consumes that via `encode-worker.ts` (shared with
 * `#/encode`) and floors the displayed percentage at 5% (`upload.ts`) to
 * soften the jump from the indeterminate pulse.
 *
 * This spec drives a 320-frame synthetic AVI through the real `#/upload`
 * transcode flow (drop → probe → Transcode → worker) and asserts the
 * progress contract on the upload progress UI:   *   - the first displayed tick is small (≤10%) — proving probe-phase
     *     reporting (the pre-fix behavior showed the first GOP's 50% as the
     *     very first tick)
 *   - the displayed percentage sequence is monotonic non-decreasing
 *   - far more than a handful of ticks fire (probe phase, not just per-GOP)
 *   - the bar ends at 100% and the transcode result shows the correct
 *     frame count (end-to-end sanity)
 *
 * Requires the Vite dev server (Playwright's `webServer` starts it). Run:
 *   npx playwright test tests/upload-transcode-progress.spec.ts
 */

import { test, expect } from "@playwright/test";
import { buildMultiFrameAvi } from "./_avi-fixtures";

/** Frames in the synthetic AVI — enough for a multi-GOP probe phase. */
const FRAME_COUNT = 320;

/** Synthetic many-frame AVI built at spec-load time (no disk fixture needed). */
const AVI_BUFFER = Buffer.from(buildMultiFrameAvi(FRAME_COUNT));

test.describe("upload AVI transcode progress", () => {
  test("progress fires early and monotonically through the #/upload transcode path", async ({
    page,
  }) => {
    test.setTimeout(120_000);

    await page.goto("/#/upload");
    await page.waitForLoadState("networkidle");

    // Wait for the encoder WASM to be ready (status text is set after
    // encoderInit() resolves on the main thread).
    await expect(page.locator("#upload-status")).toContainText(
      "Drop a .zmbc or .avi file to begin",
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
    // The frame count is shown in the progress detail area.
    await expect(page.locator("#upload-progress-detail")).toContainText(String(FRAME_COUNT));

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

    // 1. Early probe-phase reporting: the first displayed tick must be
    //    small (the probe phase reports the first tick at ~1%).
    //    The old per-GOP-only behavior showed the first GOP's 50% as the
    //    first tick — this assertion is the regression fence.
    expect(values[0], "first tick should be small (probe-phase reporting)").toBeGreaterThanOrEqual(1);
    expect(values[0], "first tick should be ≤10%").toBeLessThanOrEqual(10);

    // 2. The encoder guarantees monotonic progress and the 5% floor clamp
    //    cannot decrease it — the displayed sequence must never regress.
    for (let i = 1; i < values.length; i++) {
      expect(
        values[i],
        `tick ${i} regressed below tick ${i - 1} (${values[i - 1]} → ${values[i]})`,
      ).toBeGreaterThanOrEqual(values[i - 1]);
    }

    // 3. Far more ticks than the 2 GOP completions — the throttled probe
    //    phase contributes ~80 intermediate ticks.
    expect(values.length).toBeGreaterThan(5);

    // 4. Ends at 100%.
    expect(values[values.length - 1]).toBe(100);
  });
});
