/**
 * Encode-page thumbgrid preview regression test.
 *
 * The encode worker renders the per-GOP AVIF contact sheet (Rust
 * `render_zmbc_thumbgrid` in the encoder wasm) before posting the result —
 * the same real-AVIF grid an upload ships as `<stem>-thumbgrid.avif`. The
 * `#/encode` result card now previews it and offers a "Download thumbgrid
 * .avif" button.
 *
 * This spec drives the real `#/encode` flow against a synthetic AVI and
 * asserts:
 *   - the result card previews the grid (blob URL the browser decodes —
 *     the real AVIF decode path, never a canvas PNG fallback)
 *   - the caption mirrors the fixed server geometry (3 GOPs → 3 cells)
 *   - the download button produces `<stem>-thumbgrid.avif` whose bytes are
 *     genuinely AVIF (ftyp box with the avif brand)
 *
 * Run:
 *   npx playwright test tests/encode-thumbgrid-preview.spec.ts
 */

import { test, expect } from "@playwright/test";
import { buildMultiFrameAvi } from "./_avi-fixtures";

/** Frames in the synthetic AVI — 3 GOPs at the default 255-frame GOP size. */
const FRAME_COUNT = 600;

test.describe("encode page thumbgrid preview (real AVIF from the worker)", () => {
  test("result card previews the grid and downloads it as <stem>-thumbgrid.avif", async ({
    page,
  }) => {
    test.setTimeout(120_000);

    await page.goto("/#/encode");
    await page.waitForLoadState("networkidle");

    // Wait for the encoder WASM to be ready.
    await expect(page.locator("#encode-status")).toContainText(
      "Drop an AVI file to begin",
      { timeout: 30_000 },
    );

    // Drop the synthetic AVI and start the encode.
    await page.locator("#file-input").setInputFiles({
      name: "manyframes.avi",
      mimeType: "video/x-msvideo",
      buffer: Buffer.from(buildMultiFrameAvi(FRAME_COUNT)),
    });
    await expect(page.locator("#encode-btn")).toBeEnabled({ timeout: 20_000 });
    await page.locator("#encode-btn").click();

    // The grid renders inside the worker before the result is posted, so
    // the preview appears together with the result card.
    await expect(page.locator("#result-section")).toBeVisible({ timeout: 90_000 });
    await expect(page.locator("#encode-thumbgrid-preview")).toBeVisible({ timeout: 10_000 });

    // The preview is a blob URL that the browser must actually decode —
    // exercising the real AVIF decode path (not a canvas PNG fallback).
    const img = page.locator("#encode-thumbgrid-img");
    await expect(img).toHaveAttribute("src", /^blob:/);
    await page.waitForFunction(() => {
      const el = document.getElementById("encode-thumbgrid-img") as HTMLImageElement | null;
      return el !== null && el.naturalWidth > 0 && el.naturalHeight > 0;
    }, { timeout: 10_000 });

    // Caption mirrors the fixed server geometry: 600/255 → 3 GOPs →
    // 3 cells, stride 1 ("3 GOP thumbnails").
    await expect(page.locator("#encode-thumbgrid-caption")).toContainText("3 GOP thumbnail");

    // Prove the preview blob is a real AVIF (ftyp box carrying the avif
    // brand) — the regression fence against canvas PNG fallbacks.
    const isAvif = await page.evaluate(async () => {
      const el = document.getElementById("encode-thumbgrid-img") as HTMLImageElement | null;
      if (!el || !el.src.startsWith("blob:")) return false;
      const buf = new Uint8Array(await (await fetch(el.src)).arrayBuffer());
      if (buf.length < 12) return false;
      const ascii = (off: number, n: number) =>
        String.fromCharCode(...buf.slice(off, off + n));
      return ascii(4, 4) === "ftyp" && ascii(8, 4) === "avif";
    });
    expect(isAvif).toBe(true);

    // The download button produces <stem>-thumbgrid.avif with the same
    // real-AVIF bytes.
    const downloadBtn = page.locator("#download-thumbgrid-btn");
    await expect(downloadBtn).toBeVisible();
    const downloadPromise = page.waitForEvent("download");
    await downloadBtn.click();
    const download = await downloadPromise;
    expect(download.suggestedFilename()).toBe("manyframes-thumbgrid.avif");
    const stream = await download.createReadStream();
    const chunks: Buffer[] = [];
    await new Promise<void>((resolve, reject) => {
      stream.on("data", (c: Buffer) => chunks.push(c));
      stream.on("end", () => resolve());
      stream.on("error", reject);
    });
    const bytes = Buffer.concat(chunks);
    expect(bytes.length).toBeGreaterThan(12);
    expect(bytes.subarray(4, 8).toString("latin1")).toBe("ftyp");
    expect(bytes.subarray(8, 12).toString("latin1")).toBe("avif");
  });
});