/**
 * Pixel aspect + display controls — player e2e.
 *
 * The header's `display_aspect_ratio` byte (offset 32, PAR_4_3 = 0x01)
 * used to be parsed but never applied, so 320×200 played at 16:10. This
 * spec patches a fixture to PAR_4_3 and checks, in the real `#/player`:
 *
 *   - the canvas box follows the 4:3 pixel aspect (rows × 1.2);
 *   - the aspect button toggles to square pixels and back;
 *   - the keyboard shortcuts (A aspect, C CRT) drive the same controls;
 *   - the choices survive a reload (they are persisted preferences).
 *
 * Run with:
 *   npx playwright test tests/aspect.spec.ts
 */

import { test, expect, type Page } from "@playwright/test";
import { readFileSync } from "fs";
import { resolve } from "path";
import { fileURLToPath } from "url";
import { fixHeaderCrc } from "./e2e-helpers";

const __dirname = fileURLToPath(new URL(".", import.meta.url));
const FIXTURE = readFileSync(resolve(__dirname, "fixtures", "gop_3frames.zmbc"));

/** The fixture with its header PAR byte set to PAR_4_3. */
function withPar43(src: Buffer): Buffer {
  const b = Buffer.from(src);
  // Chunked layout: 12-byte chunk header ("ZMBC", len, CRC-32C), then the
  // flat header minus its magic — flat offset 32 is file offset 40. The
  // player verifies the header CRC, so it is recomputed over bytes 12..44.
  b[40] = 0x01;
  return fixHeaderCrc(b);
}

async function serve(page: Page, body: Buffer): Promise<void> {
  await page.route((u) => !u.pathname.startsWith("/api/") && u.pathname.endsWith(".zmbc"), async (route) => {
    const range = route.request().headers()["range"];
    const m = range?.match(/bytes=(\d+)-(\d*)/);
    if (m) {
      const start = parseInt(m[1], 10);
      const end = m[2] ? Math.min(parseInt(m[2], 10), body.length - 1) : body.length - 1;
      await route.fulfill({
        status: 206,
        contentType: "application/octet-stream",
        headers: {
          "Content-Range": `bytes ${start}-${end}/${body.length}`,
          "Content-Length": String(end - start + 1),
          "Accept-Ranges": "bytes",
        },
        body: body.subarray(start, end + 1),
      });
      return;
    }
    await route.fulfill({ status: 200, contentType: "application/octet-stream", body });
  });
}

async function load(page: Page): Promise<{ w: number; h: number }> {
  await page.goto("/player");
  await page.waitForLoadState("networkidle");
  await page.locator("#url-input").fill("/fixtures/par43.zmbc");
  await page.locator("#btn-load-url").click();
  await expect(page.locator("#status-text")).not.toContainText("Loading", { timeout: 20_000 });
  await expect(page.locator("#status-text")).not.toContainText("Error");
  const res = await page.locator("#res-info").textContent();
  const m = res!.match(/(\d+)×(\d+)/)!;
  return { w: parseInt(m[1], 10), h: parseInt(m[2], 10) };
}

async function canvasRatio(page: Page): Promise<number> {
  return page.evaluate(() => {
    const c = document.getElementById("canvas") as HTMLCanvasElement;
    return c.width / c.height;
  });
}

test.describe("pixel aspect", () => {
  test("PAR_4_3 content is shown 4:3, toggles to square, and remembers it", async ({ page }) => {
    test.setTimeout(90_000);
    await serve(page, withPar43(FIXTURE));
    const { w, h } = await load(page);

    const aspect = page.locator("#btn-aspect");
    await expect(aspect).toBeVisible();
    await expect(aspect).toHaveText("4:3");
    expect(await canvasRatio(page)).toBeCloseTo(w / (h * 1.2), 1);

    await aspect.click();
    await expect(aspect).toHaveText("1:1");
    expect(await canvasRatio(page)).toBeCloseTo(w / h, 1);

    // Keyboard A toggles back.
    await page.locator("body").press("a");
    await expect(aspect).toHaveText("4:3");
    expect(await canvasRatio(page)).toBeCloseTo(w / (h * 1.2), 1);

    // Square pixels persist across a reload.
    await aspect.click();
    await load(page);
    await expect(aspect).toHaveText("1:1");
    expect(await canvasRatio(page)).toBeCloseTo(w / h, 1);
  });

  test("square-pixel content hides the aspect toggle", async ({ page }) => {
    test.setTimeout(60_000);
    await serve(page, FIXTURE);
    await load(page);
    await expect(page.locator("#btn-aspect")).toBeHidden();
  });

  test("C cycles the CRT and the choice survives a reload", async ({ page }) => {
    test.setTimeout(90_000);
    await serve(page, withPar43(FIXTURE));
    await load(page);
    const crt = page.locator("#sel-crt");
    test.skip((await crt.count()) === 0, "CRT disabled in this build");
    await expect(crt).toHaveValue("off");
    await page.locator("body").press("c");
    await expect(crt).toHaveValue("scanline");
    await load(page);
    await expect(crt).toHaveValue("scanline");

    // A Deluxe preset shows its settings button.
    await crt.selectOption("deluxe:crt-33");
    await expect(page.locator("#btn-crt-settings")).toBeVisible();
    await page.locator("#btn-crt-settings").click();
    await expect(page.locator("#s-crt-panel")).toBeVisible();
  });
});
