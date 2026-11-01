/**
 * Transport keys, in both players: ←/→ seek 5 s, Space pauses, F toggles
 * fullscreen.
 *
 * These are the three things a viewer presses without looking at the page, so
 * they are checked where a viewer presses them — on `document`, against a real
 * decode — rather than by calling the handler. Both views bind their keys at
 * the document level, which is what makes the picture need no focus.
 *
 * The step is the assertion that matters. `←`/`→` used to jump a whole GOP
 * (up to 255 frames, seconds of footage), so a fix that merely moved the
 * position would pass a "did it move" test. The watch case therefore pins the
 * target frame exactly, and both cases bound the step to ~5 s of media.
 *
 * @probe chromium: AV1 through WebCodecs `VideoDecoder` (software dav1d). The
 *   other engines run only `browser-matrix.spec.ts` (see playwright.config.ts).
 */
import { expect, test, type Page } from "@playwright/test";
import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

import { loadMediaFixture, serveZmbcWithRangeSupport } from "./e2e-helpers";

/** `andropolis.zmbc` — a real Opus stereo multi-GOP capture at 50 fps, so one
 *  ←/→ press is exactly 250 frames. */
const ZMBC_BODY = loadMediaFixture(
  "andropolis.zmbc",
  "This is a real capture from the catalog media dir (operator tooling, not part of this repo).",
);
const FPS = 50;
const STEP_FRAMES = 5 * FPS;

const AV1_DIR = path.join(
  path.dirname(fileURLToPath(import.meta.url)),
  "..",
  "..",
  "..",
  "testdata",
  "av1",
);
/** 20 s, a keyframe every second: ±5 s lands well inside it, so a clamped seek
 *  cannot pass for a 5 s step. */
const RENDITION = readFileSync(path.join(AV1_DIR, "av1-seek-indexed.mkv"));
const RENDITION_PATH = "/fixtures/av1-transport.mkv";

/** Serve the rendition with real `Range` semantics, as the AV1 player expects. */
async function serveRendition(page: Page): Promise<void> {
  await page.route(
    (url) => url.pathname === RENDITION_PATH,
    async (route) => {
      const header = route.request().headers()["range"];
      if (!header) {
        await route.fulfill({ status: 200, body: RENDITION });
        return;
      }
      const match = header.match(/bytes=(\d+)-(\d*)/);
      if (!match) {
        await route.fulfill({ status: 416, body: "" });
        return;
      }
      const start = parseInt(match[1], 10);
      const end = match[2] ? parseInt(match[2], 10) : RENDITION.length - 1;
      const slice = RENDITION.subarray(start, end + 1);
      await route.fulfill({
        status: 206,
        contentType: "video/x-matroska",
        headers: {
          "Content-Range": `bytes ${start}-${end}/${RENDITION.length}`,
          "Content-Length": String(slice.length),
          "Accept-Ranges": "bytes",
        },
        body: slice,
      });
    },
  );
}

test.describe("player transport keys", () => {
  test("watch: ←/→ seek 5 s, Space pauses, F toggles fullscreen", async ({ page }) => {
    test.setTimeout(180_000);
    await serveZmbcWithRangeSupport(page, ZMBC_BODY);
    await page.goto("/watch?url=/media/andropolis.zmbc");
    await expect(page.locator("#app.watch")).toHaveAttribute("data-state", "streaming", {
      timeout: 30_000,
    });

    /** The exact position: `data-frame` tracks every frame, the timecode does not. */
    const frame = () =>
      page.evaluate(() => Number(document.getElementById("info")?.dataset.frame ?? "-1"));
    /** Which element is fullscreen (`watch` fullscreens the whole app, so the
     *  header and transport stay available over the picture). */
    const fullscreen = () => page.evaluate(() => document.fullscreenElement?.id ?? null);

    // Space starts playback… (this player's playing label is `⏸ Pause`; the AV1
    // view's is `❚❚ Pause`.)
    await page.keyboard.press("Space");
    await expect(page.locator("#play")).toContainText("⏸ Pause");
    await expect.poll(frame, { timeout: 30_000 }).toBeGreaterThan(0);

    // …and Space again is the pause. The position settles a frame or two after
    // the pause, so the seek baseline is read once it has.
    await page.keyboard.press("Space");
    await expect(page.locator("#play")).toContainText("▶ Play");
    await page.waitForTimeout(500);
    const before = await frame();

    // → is 5 s of media, not a GOP: at 50 fps exactly 250 frames, give or take
    // the frame the readout trails the player's own position by (`seekBy`
    // counts from `currentFrame`, which can be one ahead of the frame on
    // screen). A GOP-sized step would move hundreds of frames, so a couple of
    // frames of slack still pins the step.
    const stepFrom = (baseline: number) =>
      Math.abs(baseline - before) <= 2 ? baseline : NaN;
    await page.keyboard.press("ArrowRight");
    await expect
      .poll(async () => stepFrom((await frame()) - STEP_FRAMES), { timeout: 30_000 })
      .not.toBeNaN();
    const forward = await frame();
    expect(forward - before).toBeGreaterThanOrEqual(STEP_FRAMES - 2);
    expect(forward - before).toBeLessThanOrEqual(STEP_FRAMES + 2);

    // ← is the same step back.
    await page.keyboard.press("ArrowLeft");
    await expect.poll(async () => Math.abs((await frame()) - before), { timeout: 30_000 }).toBeLessThanOrEqual(2);

    await page.keyboard.press("f");
    await expect.poll(fullscreen, { timeout: 10_000 }).toBe("watch-app");
    await page.keyboard.press("f");
    await expect.poll(fullscreen, { timeout: 10_000 }).toBeNull();
  });

  test("AV1 player: ←/→ seek 5 s, Space pauses, F toggles fullscreen", async ({ page }) => {
    test.setTimeout(120_000);
    await serveRendition(page);
    await page.goto(`/player?url=${RENDITION_PATH}`);
    await expect(page.locator("#status-text")).toContainText("AV1 in WebCodecs");
    // The view leaves a focused control its own keys, so the page is the
    // focused element here — which is how a viewer arrives at it.
    await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());

    /** The scrubber carries the position in milliseconds. */
    const position = () =>
      page.evaluate(() => Number((document.getElementById("scrubber") as HTMLInputElement).value));
    const fullscreen = () => page.evaluate(() => document.fullscreenElement?.id ?? null);

    await page.keyboard.press("Space");
    await expect(page.locator("#btn-play")).toContainText("❚❚ Pause");
    await expect.poll(position, { timeout: 30_000 }).toBeGreaterThan(0);

    await page.keyboard.press("Space");
    await expect(page.locator("#btn-play")).toContainText("▶ Play");
    await page.waitForTimeout(500);
    const before = await position();

    await page.keyboard.press("ArrowRight");
    await expect.poll(position, { timeout: 30_000 }).toBeGreaterThan(before + 4_500);
    const after = await position();
    // ~5 s forward — not the end of the 20 s rendition, which a GOP-sized or
    // unclamped step would land on.
    expect(after).toBeLessThan(before + 5_600);

    await page.keyboard.press("ArrowLeft");
    await expect.poll(position, { timeout: 30_000 }).toBeLessThan(after - 4_500);

    // Fullscreen the canvas while WebCodecs draws (the `<video>` once it has
    // taken over), and back out of it.
    await page.keyboard.press("f");
    await expect.poll(fullscreen, { timeout: 10_000 }).toBe("canvas");
    await page.keyboard.press("f");
    await expect.poll(fullscreen, { timeout: 10_000 }).toBeNull();
  });
});
