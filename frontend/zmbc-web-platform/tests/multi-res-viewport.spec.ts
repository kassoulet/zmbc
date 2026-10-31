/**
 * Multi-resolution viewport regression test.
 *
 * Verifies that the player's viewport stays pinned to the header's max
 * dimensions when playing a multi-res .zmbc file where GOPs have
 * different resolutions.
 *
 * The test fixture (multi_res_2gops.zmbc) is a two-input `--multi-res`
 * concat:
 *   GOP 1: 32×32, 1 frame
 *   GOP 2: 16×16, 1 frame
 *   Header dims: 32×32 (max across both inputs)
 *   Total frames: 2
 *
 * Before the `setViewport()` fix, the canvas would resize when switching
 * from GOP 1 (32×32) to GOP 2 (16×16). After the fix, the canvas stays
 * at the header's max dimensions (32×32, integer-scaled) regardless of
 * the current GOP's frame size.
 *
 * Run with:
 *   npx playwright test tests/multi-res-viewport.spec.ts
 */

import { test, expect } from "@playwright/test";
import { readFileSync } from "fs";
import { resolve } from "path";
import { fileURLToPath } from "url";

const __dirname = fileURLToPath(new URL(".", import.meta.url));

/** Path to the multi-resolution .zmbc fixture. */
const MULTI_RES_ZMBC = resolve(
  __dirname,
  "fixtures",
  "multi_res_2gops.zmbc",
);

/** Read the fixture for route interception. */
const ZMBC_BODY = readFileSync(MULTI_RES_ZMBC);

/** Header max dimensions of the fixture (stored in the file). */
const HEADER_WIDTH = 32;
const HEADER_HEIGHT = 32;

/** Total frames in the fixture. */
const TOTAL_FRAMES = 2;

// ── Helper ────────────────────────────────────────────────────────────────

/**
 * Set up route interception for `.zmbc` files with proper HTTP range
 * request support (same pattern as memory-regression.spec.ts).
 */
async function serveZmbcWithRangeSupport(
  page: import("@playwright/test").Page,
  body: Buffer,
): Promise<void> {
  await page.route((u) => !u.pathname.startsWith("/api/") && u.pathname.endsWith(".zmbc"), async (route) => {
    const req = route.request();
    const rangeHeader = req.headers()["range"];
    if (rangeHeader) {
      const match = rangeHeader.match(/bytes=(\d+)-(\d*)/);
      if (match) {
        const start = parseInt(match[1], 10);
        const end = match[2] ? parseInt(match[2], 10) : body.length - 1;
        const slice = body.subarray(start, end + 1);
        await route.fulfill({
          status: 206,
          contentType: "application/octet-stream",
          headers: {
            "Content-Range": `bytes ${start}-${end}/${body.length}`,
            "Content-Length": String(slice.length),
            "Accept-Ranges": "bytes",
          },
          body: slice,
        });
        return;
      }
    }
    await route.fulfill({
      status: 200,
      contentType: "application/octet-stream",
      body,
    });
  });
}

/** Seek the player to a specific frame via the scrubber.
 *
 *  The frame counter element differs per page:
 *    - Player page: `#frame-info` still shows "Frame X / Y" text.
 *    - Watch page:  `#info` shows time (M:SS) and carries the exact
 *      position in `data-frame`.
 *  Detect which page we're on and assert accordingly.
 */
async function seekToFrame(
  page: import("@playwright/test").Page,
  frame: number,
  totalFrames: number,
): Promise<void> {
  await page.evaluate((f) => {
    const s = document.getElementById("scrubber") as HTMLInputElement | null;
    if (!s) throw new Error("scrubber not found");
    s.value = String(f);
    s.dispatchEvent(new Event("input", { bubbles: true }));
  }, frame);

  // The watch page's `#info` shows time, not frames — assert the exact
  // position via `data-frame`.
  const isWatch = (await page.locator("#info").count()) > 0;
  if (isWatch) {
    await expect(page.locator(`#info[data-frame="${frame}"]`)).toBeVisible({
      timeout: 15_000,
    });
  } else {
    const expectedText = `Frame ${frame + 1} / ${totalFrames}`;
    await expect(page.getByText(expectedText).first()).toBeVisible({
      timeout: 15_000,
    });
  }
  // Allow a brief settling period after seek + decode.
  await page.waitForTimeout(1000);
}

/** Read the canvas dimensions from the player page. */
async function getCanvasDims(
  page: import("@playwright/test").Page,
): Promise<{ width: number; height: number; styleWidth: string; styleHeight: string }> {
  return page.evaluate(() => {
    const canvas = document.getElementById("canvas") as HTMLCanvasElement | null;
    if (!canvas) throw new Error("canvas not found");
    return {
      width: canvas.width,
      height: canvas.height,
      styleWidth: canvas.style.width,
      styleHeight: canvas.style.height,
    };
  });
}

// ═══════════════════════════════════════════════════════════════════════════
//  Multi-resolution viewport test
// ═══════════════════════════════════════════════════════════════════════════

test.describe("multi-resolution viewport", () => {
  test("player page — viewport stays fixed when switching between GOPs of different sizes", async ({ page }) => {
    test.setTimeout(60_000);

    // ── 1. Set up route interception and load the player page ──────
    await serveZmbcWithRangeSupport(page, ZMBC_BODY);

    await page.goto("/player");
    await page.waitForLoadState("networkidle");
    await page.waitForTimeout(1000);

    // ── 2. Load the multi-res fixture via URL input ────────────────
    await page.locator("#url-input").fill("/fixtures/multi_res_2gops.zmbc");
    await page.locator("#btn-load-url").click();

    // ── 3. Wait for the video to load and verify streaming mode ────
    await expect(page.locator("#status-text")).not.toContainText("Loading", {
      timeout: 20_000,
    });
    await expect(page.locator("#status-text")).not.toContainText("Error", {
      timeout: 10_000,
    });
    await expect(page.locator("#status-text")).toContainText("Streaming", {
      timeout: 5_000,
    });
    await expect(page.locator("#frame-info")).toBeVisible({
      timeout: 10_000,
    });

    // ── 4. Verify header resolution is displayed (32×32 = max dims) ──
    await expect(page.locator("#res-info")).toContainText(
      `${HEADER_WIDTH}×${HEADER_HEIGHT}`,
      { timeout: 5_000 },
    );

    // ── 5. Capture canvas dimensions after frame 0 (GOP 1, 32×32) ──
    const dimsAfterGop1 = await getCanvasDims(page);

    // Sanity: the canvas should be at HEADER × integer scale (not 0).
    expect(dimsAfterGop1.width).toBeGreaterThan(0);
    expect(dimsAfterGop1.height).toBeGreaterThan(0);

    // ── 6. Seek to frame 1 (GOP 2, 16×16) ─────────────────────────
    await seekToFrame(page, 1, TOTAL_FRAMES);

    // ── 7. Verify canvas dimensions and style haven't changed ──────
    const dimsAfterGop2 = await getCanvasDims(page);

    // The header readout follows the mode on screen (GOP 2 is 16×16).
    await expect(page.locator("#res-info")).toContainText("16×16");

    // This is the core assertion: the canvas must NOT resize when the
    // GOP size changes. The viewport is pinned to the header's max
    // dimensions by `Renderer.setViewport()`.
    expect(dimsAfterGop2.width).toBe(dimsAfterGop1.width);
    expect(dimsAfterGop2.height).toBe(dimsAfterGop1.height);
    expect(dimsAfterGop2.styleWidth).toBe(dimsAfterGop1.styleWidth);
    expect(dimsAfterGop2.styleHeight).toBe(dimsAfterGop1.styleHeight);

    // ── 8. Seek back to frame 0 and verify canvas still unchanged ──
    await seekToFrame(page, 0, TOTAL_FRAMES);
    await expect(page.locator("#res-info")).toContainText(`${HEADER_WIDTH}×${HEADER_HEIGHT}`);

    const dimsAfterReturn = await getCanvasDims(page);
    expect(dimsAfterReturn.width).toBe(dimsAfterGop1.width);
    expect(dimsAfterReturn.height).toBe(dimsAfterGop1.height);
  });

  test("watch page — viewport stays fixed when switching between GOPs of different sizes", async ({ page }) => {
    test.setTimeout(60_000);

    await serveZmbcWithRangeSupport(page, ZMBC_BODY);

    await page.goto("/watch?url=/fixtures/multi_res_2gops.zmbc");
    await page.waitForLoadState("networkidle");

    // Wait for the video to finish loading. The status bar is gone
    // (replaced by an on-error popup) — the watch container's `data-state`
    // is the readiness signal instead.
    await expect(page.locator("#app.watch")).toHaveAttribute("data-state", "streaming", {
      timeout: 20_000,
    });
    await expect(page.locator("#info")).toBeVisible({
      timeout: 10_000,
    });
    await page.waitForTimeout(2000);

    // Capture canvas dimensions after frame 0 (GOP 1, 32×32).
    const dimsAfterGop1 = await getCanvasDims(page);
    expect(dimsAfterGop1.width).toBeGreaterThan(0);
    expect(dimsAfterGop1.height).toBeGreaterThan(0);

    // Seek to frame 1 (GOP 2, 16×16) via the watch page scrubber.
    await seekToFrame(page, 1, TOTAL_FRAMES);

    // Verify canvas dimensions and style haven't changed.
    const dimsAfterGop2 = await getCanvasDims(page);
    expect(dimsAfterGop2.width).toBe(dimsAfterGop1.width);
    expect(dimsAfterGop2.height).toBe(dimsAfterGop1.height);
    expect(dimsAfterGop2.styleWidth).toBe(dimsAfterGop1.styleWidth);
    expect(dimsAfterGop2.styleHeight).toBe(dimsAfterGop1.styleHeight);

    // Seek back to frame 0 and verify canvas still unchanged.
    await seekToFrame(page, 0, TOTAL_FRAMES);

    const dimsAfterReturn = await getCanvasDims(page);
    expect(dimsAfterReturn.width).toBe(dimsAfterGop1.width);
    expect(dimsAfterReturn.height).toBe(dimsAfterGop1.height);
  });
});
