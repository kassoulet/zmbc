/**
 * `#/encode` per-stream progress.
 *
 * The encode page used to report one blended percentage. A `.zmbc` transcode is
 * two passes at wildly different rates — the Opus pre-pass runs `AudioEncoder`
 * at roughly playback speed, the video pass recompresses every frame — so the
 * page now draws an audio bar and a video bar, each with its own percentage,
 * exactly like the upload portal's transcode.
 *
 * This spec drives the real `#/encode` flow with an audio-bearing AVI: the
 * audio bar fills while the video bar is still at 0%, then the video bar runs
 * with the audio pass already complete, and both readouts are gone once the
 * result card appears.
 *
 * Run:
 *   npx playwright test tests/encode-progress-streams.spec.ts
 */

import { test, expect } from "@playwright/test";
import { buildMultiFrameAviWithAudio } from "./_avi-fixtures";

/** 9 GOPs at the default 255-frame GOP size, with a PCM audio stream. */
const FRAME_COUNT = 2048;

test.describe("encode page per-stream progress", () => {
  test("audio and video report their own progress through an Opus encode", async ({ page }) => {
    test.setTimeout(120_000);

    await page.goto("/encode");
    await page.waitForLoadState("networkidle");
    await expect(page.locator("#encode-status")).toContainText("Drop an AVI file to begin", {
      timeout: 30_000,
    });

    // Record the two readouts as [audio, video] pairs.
    await page.evaluate(() => {
      const audioEl = document.getElementById("encode-stream-audio-pct") as HTMLElement | null;
      const videoEl = document.getElementById("encode-stream-video-pct") as HTMLElement | null;
      if (!audioEl || !videoEl) throw new Error("encode per-pass readouts not found");
      const num = (node: HTMLElement) => parseInt(node.textContent || "", 10);
      (window as any).__encodeStreams = [];
      const obs = new MutationObserver(() => {
        (window as any).__encodeStreams.push([num(audioEl), num(videoEl)]);
      });
      obs.observe(audioEl, { childList: true, characterData: true, subtree: true });
      obs.observe(videoEl, { childList: true, characterData: true, subtree: true });
      (window as any).__encodeStreamObserver = obs;
    });

    await page.locator("#file-input").setInputFiles({
      name: "withaudio.avi",
      mimeType: "video/x-msvideo",
      buffer: Buffer.from(buildMultiFrameAviWithAudio(FRAME_COUNT)),
    });
    await expect(page.locator("#encode-btn")).toBeEnabled({ timeout: 20_000 });

    // The page's code default is FLAC, whose audio is encoded inside the video
    // pass (no second pass to report) — select Opus, which is what a deployment
    // forcing the upload defaults uses anyway. The settings panel only appears
    // once a file is loaded, hence after the drop.
    await page.locator('#audio-toggle [data-value="opus"]').click();

    await page.locator("#encode-btn").click();

    await expect(page.locator("#encode-stream-audio-row")).toBeVisible({ timeout: 30_000 });
    await expect(page.locator("#encode-stream-audio-label")).toContainText("Opus");
    await expect(page.locator("#result-section")).toBeVisible({ timeout: 90_000 });

    const pairs = (await page.evaluate(() => (window as any).__encodeStreams ?? [])) as Array<
      [number, number]
    >;
    console.log(`[encode-progress] per-pass samples: ${pairs.length}`);

    // The audio pass owns the audio bar while the video pass has not begun.
    expect(
      pairs.some(([audio, video]) => audio > 0 && audio < 100 && video === 0),
      "the audio bar should fill while the video bar is still at 0%",
    ).toBe(true);

    // Then the video pass runs with the audio pass already finished.
    const midVideo = pairs.filter(([, video]) => video > 0 && video < 100);
    expect(midVideo.length, "the video bar should report mid-pass values").toBeGreaterThan(0);
    for (const [audio, video] of midVideo) {
      expect(audio, `audio should read 100% while video is at ${video}%`).toBe(100);
    }
    expect(pairs[pairs.length - 1][0]).toBe(100);
    expect(pairs[pairs.length - 1][1]).toBe(100);

    // Finished: the readouts describe the encode, not the result card.
    await expect(page.locator("#encode-stream-progress")).toBeHidden();
  });
});
