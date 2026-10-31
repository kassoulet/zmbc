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
 * the upload progress UI; it also fences the per-pass readouts (the Opus
 * pre-pass fills the audio bar while the video bar sits at 0%, and the video
 * pass then runs with the audio bar already at 100% — the two passes used to
 * share one misleading bar):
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
import { buildMultiFrameAvi, buildMultiFrameAviWithAudio } from "./_avi-fixtures";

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
    // (driven by the worker's progress messages) into window.__recordedProgress,
    // and every change of either per-pass readout as an [audio, video] pair.
    await page.evaluate(() => {
      const el = document.getElementById("upload-progress-pct") as HTMLElement | null;
      if (!el) throw new Error("#upload-progress-pct not found");
      const audioEl = document.getElementById("upload-stream-audio-pct") as HTMLElement | null;
      const videoEl = document.getElementById("upload-stream-video-pct") as HTMLElement | null;
      if (!audioEl || !videoEl) throw new Error("per-pass readouts not found");
      (window as any).__recordedProgress = [];
      (window as any).__recordedStreams = [];
      const num = (node: HTMLElement | null) => parseInt(node?.textContent || "", 10);
      // Only a mutation of the main readout is a progress tick; the per-pass
      // readouts are reset to 0% when the transcode starts, which would
      // otherwise record a tick (0%) before the worker's first message.
      const obs = new MutationObserver((records) => {
        for (const rec of records) {
          if (rec.target === el) (window as any).__recordedProgress.push(el.textContent);
          (window as any).__recordedStreams.push([num(audioEl), num(videoEl)]);
        }
      });
      obs.observe(el, { childList: true, characterData: true, subtree: true });
      obs.observe(audioEl, { childList: true, characterData: true, subtree: true });
      obs.observe(videoEl, { childList: true, characterData: true, subtree: true });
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

    // Progress section should appear immediately, with the per-pass readouts.
    await expect(page.locator("#upload-progress-section")).toBeVisible({ timeout: 10_000 });
    await expect(page.locator("#upload-stream-video-pct")).toBeVisible({ timeout: 10_000 });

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

    // 5. The per-pass readouts separate the two passes. While the video pass
    //    is under way the audio pass is already finished — one bar could not
    //    say that, which is why an even split (audio = the first half) made a
    //    multi-minute encode look half done after a couple of seconds.
    const pairs = (await page.evaluate(() => (window as any).__recordedStreams ?? [])) as Array<
      [number, number]
    >;
    const videoSeries = pairs.map(([, video]) => video).filter((v) => Number.isFinite(v));
    const audioRowVisible = await page.locator("#upload-stream-audio-row").isVisible();
    console.log(
      `[upload-progress] ${pairs.length} stream samples, audio row ${audioRowVisible ? "on" : "off"}, ` +
        `video samples=${videoSeries.slice(0, 6).join(",")}…${videoSeries.slice(-4).join(",")}`,
    );

    // The video readout is the pass's own fraction, so it must move through
    // several values (per-GOP), not jump 0 → 100 at the end.
    expect(new Set(videoSeries).size, "video readout should report per-GOP").toBeGreaterThan(1);
    expect(videoSeries[videoSeries.length - 1]).toBe(100);
    if (audioRowVisible) {
      const midVideo = pairs.filter(([, video]) => video > 0 && video < 100);
      expect(midVideo.length).toBeGreaterThan(0);
      for (const [audio, video] of midVideo) {
        expect(audio, `audio readout should hold at 100% while video is at ${video}%`).toBe(100);
      }
    }

    // 6. Both readouts are done with by the time the transcode is: they
    //    describe the transcode, not the upload that follows.
    await expect(page.locator("#upload-stream-progress")).toBeHidden();
  });

  test("audio and video report their own progress through an Opus transcode", async ({ page }) => {
    test.setTimeout(180_000);

    await page.addInitScript(() => {
      sessionStorage.setItem(
        "zmbc-mock-user",
        JSON.stringify({ id: "user_x", name: "Tester", username: "t@x.test", email: "t@x.test", avatar: "👤" }),
      );
    });
    await page.goto("/upload");
    await page.waitForLoadState("networkidle");
    await expect(page.locator("#upload-status")).toContainText(
      "Drop a .zmbc, .avi or .mkv file to begin",
      { timeout: 30_000 },
    );

    // Without a WebCodecs `AudioEncoder` the portal loads FLAC instead, whose
    // audio is encoded inside the video pass — there is no second pass to
    // report, so this test has nothing to drive.
    const selected = await page
      .locator("#upload-audio-toggle .toggle-btn.active")
      .getAttribute("data-value");
    test.skip(
      selected !== "opus",
      "browser has no WebCodecs AudioEncoder — the portal falls back to FLAC",
    );

    await page.evaluate(() => {
      const audioEl = document.getElementById("upload-stream-audio-pct") as HTMLElement | null;
      const videoEl = document.getElementById("upload-stream-video-pct") as HTMLElement | null;
      if (!audioEl || !videoEl) throw new Error("per-pass readouts not found");
      const num = (node: HTMLElement) => parseInt(node.textContent || "", 10);
      (window as any).__recordedStreams = [];
      const obs = new MutationObserver(() => {
        (window as any).__recordedStreams.push([num(audioEl), num(videoEl)]);
      });
      obs.observe(audioEl, { childList: true, characterData: true, subtree: true });
      obs.observe(videoEl, { childList: true, characterData: true, subtree: true });
      (window as any).__progressObserver = obs;
    });

    // A capture with an audio stream: the Opus pre-pass has real work to do.
    await page.locator("#upload-file-input").setInputFiles({
      name: "withaudio.avi",
      mimeType: "video/x-msvideo",
      buffer: Buffer.from(buildMultiFrameAviWithAudio(2048)),
    });
    await expect(page.locator("#upload-transcode-btn")).toBeEnabled({ timeout: 20_000 });
    await page.locator("#upload-transcode-btn").click();

    // The Opus pass owns the audio bar, and it runs FIRST: the video bar stays
    // at 0% until the audio pass has finished.
    await expect(page.locator("#upload-stream-audio-row")).toBeVisible({ timeout: 30_000 });
    await expect(page.locator("#upload-progress-text")).toContainText("Transcode complete!", {
      timeout: 150_000,
    });

    const pairs = (await page.evaluate(() => (window as any).__recordedStreams ?? [])) as Array<
      [number, number]
    >;
    console.log(`[upload-progress] per-pass samples: ${pairs.length}`);

    // Audio advanced while the video pass had not started.
    expect(
      pairs.some(([audio, video]) => audio > 0 && audio < 100 && video === 0),
      "the audio bar should fill while the video bar is still at 0%",
    ).toBe(true);

    // The video pass then runs with the audio pass already complete — the two
    // bars are sequential, not a single blended percentage.
    const midVideo = pairs.filter(([, video]) => video > 0 && video < 100);
    expect(midVideo.length, "the video bar should report mid-pass values").toBeGreaterThan(0);
    for (const [audio, video] of midVideo) {
      expect(audio, `audio should read 100% while video is at ${video}%`).toBe(100);
    }
    expect(pairs[pairs.length - 1][0]).toBe(100);
    expect(pairs[pairs.length - 1][1]).toBe(100);
    await expect(page.locator("#upload-stream-progress")).toBeHidden();
  });
});
