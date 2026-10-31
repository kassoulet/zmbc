/**
 * Upload thumbgrid preview regression test.
 *
 * The transcode flow renders the per-GOP AVIF contact sheet INSIDE the
 * encode worker (`render_zmbc_thumbgrid` — Rust ravif in the encoder
 * wasm, real AVIF in every browser, no canvas-AVIF dependency) before
 * posting the result, and the upload page shows it as an on-page preview
 * (`#upload-thumbgrid-preview`) while uploading it as
 * `<stem>-thumbgrid.avif`.
 *
 * This spec drives the real `#/upload` transcode flow and asserts:
 *   - the preview appears together with the transcode result card
 *   - the preview image is a blob URL the browser actually DECODES
 *     (naturalWidth > 0 — the real AVIF decode path)
 *   - the blob is genuinely AVIF (ftyp box with the avif brand) — never a
 *     canvas PNG fallback
 *   - the caption mirrors the fixed server geometry (9 GOPs → 9 cells)
 *
 * Run:
 *   npx playwright test tests/upload-thumbgrid-preview.spec.ts
 */

import { test, expect } from "@playwright/test";
import { buildMultiFrameAvi } from "./_avi-fixtures";

/** Frames in the synthetic AVI — 9 GOPs at the default 255-frame GOP size. */
const FRAME_COUNT = 2048;

test.describe("upload thumbgrid preview (real AVIF from the encode worker)", () => {
  test("transcode result shows the client-rendered AVIF contact sheet", async ({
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

    // Wait for the encoder WASM to be ready.
    await expect(page.locator("#upload-status")).toContainText(
      "Drop a .zmbc, .avi or .mkv file to begin",
      { timeout: 30_000 },
    );

    // Drop the synthetic many-frame AVI and start the transcode.
    await page.locator("#upload-file-input").setInputFiles({
      name: "manyframes.avi",
      mimeType: "video/x-msvideo",
      buffer: Buffer.from(buildMultiFrameAvi(FRAME_COUNT)),
    });
    await expect(page.locator("#upload-transcode-btn")).toBeVisible({ timeout: 20_000 });
    await expect(page.locator("#upload-transcode-btn")).toBeEnabled({ timeout: 20_000 });
    await page.locator("#upload-transcode-btn").click();

    // The grid renders inside the worker before the result is posted, so
    // the preview appears together with the download result card.
    await expect(page.locator("#upload-transcode-result")).toBeVisible({ timeout: 90_000 });
    await expect(page.locator("#upload-thumbgrid-preview")).toBeVisible({ timeout: 10_000 });

    // The preview is a blob URL that the browser must actually decode —
    // exercising the real AVIF decode path (not a canvas PNG fallback).
    const img = page.locator("#upload-thumbgrid-img");
    await expect(img).toHaveAttribute("src", /^blob:/);
    await page.waitForFunction(() => {
      const el = document.getElementById("upload-thumbgrid-img") as HTMLImageElement | null;
      return el !== null && el.naturalWidth > 0 && el.naturalHeight > 0;
    }, { timeout: 10_000 });

    // Caption mirrors the fixed server geometry: 2048/255 → 9 GOPs →
    // 9 cells, stride 1 ("9 GOP thumbnails").
    await expect(page.locator("#upload-thumbgrid-caption")).toContainText("9 GOP thumbnail");

    // Prove the blob is a real AVIF (ftyp box carrying the avif brand) —
    // the regression fence against canvas exporting PNG on Chromium.
    const isAvif = await page.evaluate(async () => {
      const el = document.getElementById("upload-thumbgrid-img") as HTMLImageElement | null;
      if (!el || !el.src.startsWith("blob:")) return false;
      const buf = new Uint8Array(await (await fetch(el.src)).arrayBuffer());
      if (buf.length < 12) return false;
      const ascii = (off: number, n: number) =>
        String.fromCharCode(...buf.slice(off, off + n));
      return ascii(4, 4) === "ftyp" && ascii(8, 4) === "avif";
    });
    expect(isAvif).toBe(true);
  });
});