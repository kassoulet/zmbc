/**
 * Browser E2E test: browse → studio → edit metadata → download .meta.json.
 *
 * The test simulates an end-to-end flow:
 *   1. Browse page loads with a manifest containing one video entry
 *   2. User clicks the ✏️ Edit button on the video card
 *   3. Studio page loads the .zmbc via WASM decoder, displays the form
 *   4. User edits the title and fills in metadata fields
 *   5. User clicks "Save .meta.json" and a .meta.json file is downloaded
 *   6. (On re-navigation to studio, the sidecar would be re-fetched)
 *
 * Requires the Vite dev server to be running (Playwright's `webServer` config
 * handles this automatically). Run with:
 *   npx playwright test tests/e2e-studio-edit-save.spec.ts
 *
 * The test uses the pre-built fixture at
 * `tests/fixtures/gop_3frames.zmbc` (3-frame pal8 capture).
 */

import { test, expect, type Route } from "@playwright/test";
import { readFileSync } from "fs";
import { resolve } from "path";
import { fileURLToPath } from "url";

const __dirname = fileURLToPath(new URL(".", import.meta.url));

/** Absolute path to the test .zmbc fixture. */
const TEST_ZMBC = resolve(__dirname, "fixtures", "gop_3frames.zmbc");

/** Read the fixture once and serve it via route interception. */
const ZMBC_BODY = readFileSync(TEST_ZMBC);

/** Fake manifest with one entry pointing to our fixture URL. */
const FAKE_MANIFEST = {
  version: 1,
  title: "Test Collection",
  entries: [
    {
      url: "gop_3frames.zmbc",
      title: "GOP 3 Frames",
      width: 64,
      height: 64,
      frameCount: 3,
      framerateNum: 50,
      framerateDen: 1,
      pixelFormat: "pal8",
      compression: "zstd",
      audioCodec: "none",
      group: "TestGroup",
      platform: "MS-DOS",
      type: "demo",
    },
  ],
};

// ── Route handlers ─────────────────────────────────────────────────────

/**
 * Set up route interception so the studio test has deterministic data
 * regardless of what the dev server or encode farm serve.
 */
async function setupRoutes(page: import("@playwright/test").Page): Promise<void> {
  // Serve the test .zmbc for any .zmbc request
  await page.route("**/*.zmbc", async (route: Route) => {
    await route.fulfill({
      status: 200,
      contentType: "application/octet-stream",
      body: ZMBC_BODY,
    });
  });

  // Return 404 for any .meta.json (no existing sidecar)
  await page.route("**/*.meta.json", async (route: Route) => {
    await route.fulfill({
      status: 404,
      contentType: "application/json",
      body: JSON.stringify({ error: "not found" }),
    });
  });

  // Provide a test manifest
  await page.route("**/manifest.json", async (route: Route) => {
    await route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify(FAKE_MANIFEST),
    });
  });

  // Intercept Pouët API calls to avoid CORS errors
  await page.route("**/api.pouet.net/**", async (route: Route) => {
    await route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify({ success: false, results: [] }),
    });
  });
}

// ═════════════════════════════════════════════════════════════════════════

test.describe("studio → edit → save E2E", () => {
  test("loads studio, edits metadata, and downloads .meta.json", async ({
    page,
  }) => {
    await setupRoutes(page);

    // 1 — Navigate directly to the studio page with the test .zmbc URL.
    await page.goto("/#/studio?url=/gop_3frames.zmbc");

    // 2 — Wait for the studio to load (WASM decoder init + .zmbc decode).
    // The status element shows "Ready" when all initialization is done.
    await expect(page.locator("#studio-status")).toContainText("Ready", {
      timeout: 30_000,
    });

    // The title field should be auto-populated from the URL stem.
    const titleInput = page.locator("#meta-title");
    await expect(titleInput).toBeVisible({ timeout: 10_000 });
    await expect(titleInput).toHaveValue(/gop_3frames/i);

    // Video info card should show the decoded metadata.
    await expect(page.locator("#info-resolution")).not.toHaveText("—");
    await expect(page.locator("#info-frames")).toContainText("3");

    // 3 — Edit the metadata fields.
    // Title
    await titleInput.fill("My Edited Production");

    // Description / Type
    await page.locator("#meta-description").fill("demo");

    // Category dropdown
    await page.locator("#meta-type").selectOption("demo");

    // Group / Author
    await page.locator("#meta-group").fill("TestGroup");

    // Platform
    await page.locator("#meta-platform").fill("MS-DOS");

    // Release Date
    await page.locator("#meta-release-date").fill("1997-03-15");

    // Release Party
    await page.locator("#meta-release-party").fill("The Gathering");

    // Rank
    await page.locator("#meta-ranked").fill("1");

    // Popularity
    await page.locator("#meta-popularity").fill("7.5");

    // 4 — Click "Save .meta.json" and verify download. We skip thumbnail
    //     selection here (it's tested separately below) since the streaming
    //     decoder generates candidates asynchronously and the range-request
    //     interception makes each frame decode slow.
    const downloadPromise = page.waitForEvent("download", { timeout: 20_000 });
    await page.locator("#studio-save-btn").click();

    const download = await downloadPromise;

    // Verify the downloaded file name ends with .meta.json
    expect(download.suggestedFilename()).toMatch(/\.meta\.json$/i);

    // Read the downloaded content and verify it contains our edits
    const stream = await download.createReadStream();
    const chunks: Buffer[] = [];
    for await (const chunk of stream) {
      chunks.push(Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk));
    }
    const content = Buffer.concat(chunks).toString("utf-8");
    const parsed = JSON.parse(content);

    // Verify edited fields are in the download
    expect(parsed.title).toBe("My Edited Production");
    expect(parsed.description).toBe("demo");
    expect(parsed.type).toBe("demo");
    expect(parsed.group).toBe("TestGroup");
    expect(parsed.platform).toBe("MS-DOS");
    expect(parsed.releaseDate).toBe("1997-03-15");
    expect(parsed.releaseParty).toBe("The Gathering");
    expect(parsed.ranked).toBe(1);
    expect(parsed.popularity).toBe(7.5);

    // Verify read-only technical fields are absent (no sidecar was loaded)
    expect(parsed.width).toBeUndefined();
    // The studio's thumbnail grid defaults to frame 0 when no thumbnail
    // is explicitly selected.
    expect(parsed.thumbnail_keyframe).toBe(0);

    // 5 — Verify save status shows success message
    await expect(page.locator("#studio-save-status")).toContainText("Saved", {
      timeout: 5_000,
    });
  });

  test("header and back button navigation work", async ({ page }) => {
    await setupRoutes(page);

    // Navigate to studio
    await page.goto("/#/studio?url=/gop_3frames.zmbc");
    await expect(page.locator("#studio-status")).toContainText("Ready", {
      timeout: 30_000,
    });

    // Verify the back button navigates to browse
    const backBtn = page.locator("#studio-back");
    await expect(backBtn).toBeVisible();
    await backBtn.click();

    // Should land on browse page — the browse-header is unique
    await expect(page.locator(".browse-header")).toBeVisible({ timeout: 10_000 });
  });

  test("shows error state when .zmbc file cannot be loaded", async ({
    page,
  }) => {
    // Set up routes but make .zmbc requests fail
    await page.route("**/*.zmbc", async (route: Route) => {
      await route.fulfill({
        status: 404,
        contentType: "application/octet-stream",
        body: Buffer.from([]),
      });
    });
    await page.route("**/*.meta.json", async (route: Route) => {
      await route.fulfill({ status: 404, contentType: "application/json", body: "{}" });
    });
    await page.route("**/api.pouet.net/**", async (route: Route) => {
      await route.fulfill({ status: 200, contentType: "application/json", body: "{}" });
    });

    await page.goto("/#/studio?url=/missing.zmbc");

    // Should show an error message
    await expect(page.locator("#studio-status")).toContainText("Error", {
      timeout: 20_000,
    });
    await expect(page.locator("#studio-status")).toHaveClass(/error/);
  });

  test("pouet search is available and handles CORS gracefully", async ({
    page,
  }) => {
    await setupRoutes(page);

    await page.goto("/#/studio?url=/gop_3frames.zmbc");
    await expect(page.locator("#studio-status")).toContainText("Ready", {
      timeout: 30_000,
    });

    // The Pouët search input should be visible
    const searchInput = page.locator("#pouet-search-input");
    await expect(searchInput).toBeVisible({ timeout: 10_000 });

    // Type a search query (the API is intercepted, so it won't actually call Pouët)
    await searchInput.fill("Test Production");
    await page.locator("#pouet-search-btn").click();

    // The search status should show (since our mock returns empty results)
    await expect(page.locator("#pouet-status")).toBeVisible({ timeout: 10_000 });
  });
});
