/**
 * Browser E2E test: encode AVI → save to collection → verify card on browse page.
 *
 * Requires the Vite dev server to be running (Playwright's `webServer` config
 * handles this automatically). Run with:
 *   npx playwright test tests/e2e-encode-save-browse.spec.ts
 *
 * The test uses a pre-built minimal ZMBV-in-AVI fixture at
 * `tests/fixtures/minimal.avi` (pal8, 4×1 px, single uncompressed keyframe).
 */

import { test, expect } from "@playwright/test";
import { resolve } from "path";
import { fileURLToPath } from "url";

const __dirname = fileURLToPath(new URL(".", import.meta.url));
const TEST_AVI = resolve(__dirname, "fixtures", "minimal.avi");

// ── Helpers ──────────────────────────────────────────────────────────────

/** Navigate to the encode page and wait for the wasm encoder to be ready. */
async function goToEncode(page: import("@playwright/test").Page) {
  await page.goto("/#/encode");
  // The status element shows "Drop an AVI file to begin" once the wasm
  // encoder is loaded and ready.
  await expect(page.locator("#encode-status")).toContainText(
    "Drop an AVI file to begin",
    { timeout: 20_000 },
  );
}

/** Upload an AVI file via the hidden file input and wait for validation. */
async function uploadAvi(
  page: import("@playwright/test").Page,
  filePath: string,
) {
  // The file input is hidden but Playwright's setInputFiles handles that.
  await page.locator("#file-input").setInputFiles(filePath);
  // After upload, the file is read, validated, and the encode button enables.
  await expect(page.locator("#encode-btn")).toBeEnabled({ timeout: 15_000 });
}

/** Click Encode and wait for the result section to appear. */
async function encodeAndWait(page: import("@playwright/test").Page) {
  await page.locator("#encode-btn").click();
  // The result section appears when encoding is done.
  await expect(page.locator("#result-section")).toBeVisible({
    timeout: 60_000,
  });
  await expect(page.locator("#result-section")).toContainText(
    "Encoding complete!",
  );
}

/** Click "Save to Collection" and wait for confirmation. */
async function saveToCollection(page: import("@playwright/test").Page) {
  // Wait for the result section to fully appear (including its 0.4s
  // fadeSlideIn animation). The save button is at the bottom of the
  // result section — Playwright auto-scrolls to make it visible.
  await page.locator("#result-section").waitFor({ state: "visible", timeout: 10_000 });

  // Wait for the save button to be visible and enabled before clicking.
  await page.locator("#save-to-collection-btn").waitFor({ state: "visible", timeout: 10_000 });
  await page.locator("#save-to-collection-btn").click();

  // The button text changes to "Saved ✓" and the save-status shows success.
  await expect(
    page.locator("#save-to-collection-btn .download-text"),
  ).toContainText("Saved ✓", { timeout: 15_000 });
  await expect(page.locator("#save-status")).toBeVisible();
  await expect(page.locator("#save-status")).toHaveClass(/success/);
}

/** Navigate to browse and verify at least one local card with the given title exists. */
async function verifyBrowseCard(
  page: import("@playwright/test").Page,
  expectedTitle: string,
) {
  await page.goto("/#/");
  // Wait for cards to render (cards load asynchronously from IndexedDB).
  await expect(page.locator(".card.local")).toBeVisible({ timeout: 15_000 });
  // Find the card with the matching title.
  const card = page.locator(".card.local", {
    has: page.locator(".card-title", { hasText: expectedTitle }),
  });
  await expect(card).toBeVisible({ timeout: 10_000 });
}

// ═════════════════════════════════════════════════════════════════════════

test.describe("encode → save → browse E2E", () => {
  test("encodes an AVI, saves to collection, and shows card on browse", async ({
    page,
  }) => {
    // 1 — Navigate to encode page, wait for encoder ready.
    await goToEncode(page);

    // 2 — Upload the test AVI fixture.
    await uploadAvi(page, TEST_AVI);

    // Verify file info card is visible.
    await expect(page.locator("#file-info")).toBeVisible();
    await expect(page.locator("#file-name")).toContainText("minimal.avi");

    // 3 — Click Encode and wait for completion.
    await encodeAndWait(page);

    // 4 — Click Save to Collection and wait for confirmation.
    await saveToCollection(page);

    // 5 — Navigate to browse and verify the card appears.
    await verifyBrowseCard(page, "minimal");
  });

  test("browse page shows empty state when collection is empty", async ({
    page,
  }) => {
    // Intercept manifest fetch and return empty entries so the test is
    // deterministic regardless of whether the encode farm is running or
    // has entries in its manifest.
    await page.route("**/manifest.json", async (route) => {
      await route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify({ version: 1, entries: [] }),
      });
    });

    // Navigate directly to browse — no videos stored in this isolated context.
    await page.goto("/#/");
    // The empty state should be visible.
    await expect(page.locator(".empty")).toBeVisible({ timeout: 10_000 });
    await expect(page.locator(".empty")).toContainText(
      "Your collection is empty",
    );
  });

  test("encode page shows error when uploading a non-AVI file", async ({
    page,
  }) => {
    await goToEncode(page);

    // Upload a non-AVI file — probe_avi_details will throw, and the
    // handleFile catch-block shows "Could not parse this file as AVI."
    await page.locator("#file-input").setInputFiles(
      resolve(__dirname, "fixtures", "write-test-avi.mjs"),
    );

    // Should show an error that the file couldn't be parsed as AVI.
    await expect(page.locator("#encode-status")).toContainText(
      /Could not parse|cannot read/i,
      { timeout: 10_000 },
    );
  });
});
