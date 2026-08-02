/**
 * Browser E2E test: browse → studio → edit metadata → save .meta.json.
 *
 * The test simulates an end-to-end flow:
 *   1. Sign in with mock auth, navigate to studio with a test .zmbc
 *   2. Studio page loads the .zmbc via WASM decoder, displays the form
 *   3. User edits the title and fills in metadata fields
 *   4. User clicks "Update" to upload .meta.json to S3 via presigned POST
 *   5. Verify success status is shown
 *
 * Requires the Vite dev server to be running (Playwright's `webServer` config
 * handles this automatically). Run with:
 *   npx playwright test tests/e2e-studio-edit-save.spec.ts
 *
 * The test uses the pre-built fixture at
 * `tests/fixtures/gop_3frames.zmbc` (3-frame pal8 capture).
 */

import { test, expect, type Route } from "@playwright/test";
import { createHmac } from "crypto";
import { readFileSync } from "fs";
import { resolve } from "path";
import { fileURLToPath } from "url";

const __dirname = fileURLToPath(new URL(".", import.meta.url));

/** Mock auth secret — must match the one in auth.ts. */
const MOCK_SECRET = "zmbc-mock-auth-dev-secret-2026";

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
  // Serve the test .zmbc for any .zmbc request. The web player streams via
  // HTTP Range requests, so the mock must answer them with 206 + Content-Range
  // slices — a full-body 200 for a bounded range makes the decoder's Range
  // verification throw ("server ignored the Range header").
  await page.route("**/*.zmbc", async (route: Route) => {
    const range = route.request().headers()["range"];
    if (range) {
      const m = range.match(/bytes=(\d+)-(\d*)/);
      if (m) {
        const start = parseInt(m[1], 10);
        const end = m[2] ? parseInt(m[2], 10) : ZMBC_BODY.length - 1;
        const slice = ZMBC_BODY.subarray(start, Math.min(end + 1, ZMBC_BODY.length));
        await route.fulfill({
          status: 206,
          contentType: "application/octet-stream",
          headers: {
            "Content-Range": `bytes ${start}-${start + slice.length - 1}/${ZMBC_BODY.length}`,
            "Accept-Ranges": "bytes",
            "Content-Length": String(slice.length),
          },
          body: slice,
        });
        return;
      }
    }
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

/**
 * Generate a valid HMAC-SHA256 mock JWT using Node's crypto (no browser APIs).
 * Must match the token format produced by auth.ts's generateMockToken().
 */
function generateMockToken(): string {
  const header = { alg: "HS256", typ: "JWT" };
  const now = Math.floor(Date.now() / 1000);
  const payload = {
    sub: "test_user",
    name: "Test User",
    preferred_username: "test",
    email: "test@zmbc.test",
    picture: "🧪",
    iat: now,
    exp: now + 86400,
  };
  const b64url = (s: string) =>
    Buffer.from(s, "utf-8")
      .toString("base64")
      .replace(/\+/g, "-")
      .replace(/\//g, "_")
      .replace(/=+$/, "");
  const hb = b64url(JSON.stringify(header));
  const pb = b64url(JSON.stringify(payload));
  const sig = createHmac("sha256", MOCK_SECRET)
    .update(`${hb}.${pb}`)
    .digest("base64")
    .replace(/\+/g, "-")
    .replace(/\//g, "_")
    .replace(/=+$/, "");
  return `${hb}.${pb}.${sig}`;
}

/**
 * Sign in a mock user so the studio auth gate passes during E2E tests.
 *
 * First navigates to the browse page to establish a localhost origin
 * (sessionStorage is denied on about:blank), then injects the token,
 * then navigates to the target studio URL.
 */
async function signInMockUserAndNavigate(
  page: import("@playwright/test").Page,
  studioUrl: string,
): Promise<void> {
  // Establish a localhost origin so sessionStorage is accessible.
  await page.goto("/#/");
  await page.waitForLoadState("domcontentloaded");

  // Inject the mock JWT token.
  const token = generateMockToken();
  await page.evaluate(
    (t) => sessionStorage.setItem("zmbc-auth-token", t),
    token,
  );

  // Now navigate to the studio — the auth gate will find the token.
  await page.goto(studioUrl);
}

// ═════════════════════════════════════════════════════════════════════════

test.describe("studio → edit → save E2E", () => {
  /**
   * Set up a mock S3 upload endpoint so the studio's saveMeta() can
   * complete its presigned-POST → upload flow without a real server.
   */
  async function setupS3UploadMock(page: import("@playwright/test").Page): Promise<void> {
    // Set the upload URL before the page loads — route handlers need it.
    await page.evaluate(() => {
      (window as any).ZMBC_S3_UPLOAD_URL = "/__test_upload";
    });

    // Mock the presigned POST request: return a relay URL + fields.
    await page.route("**/__test_upload", async (route, request) => {
      if (request.method() === "POST") {
        const body = request.postDataJSON();
        const filename = body?.filename || "test.zmbc";
        await route.fulfill({
          status: 200,
          contentType: "application/json",
          body: JSON.stringify({
            url: "/__test_upload_relay",
            fields: { key: `lowres-stream/${filename}` },
            bucket: "test-bucket",
            objectKey: `lowres-stream/${filename}`,
          }),
        });
      } else {
        await route.fulfill({ status: 405 });
      }
    });

    // Mock the relay upload endpoint (XHR POST with FormData).
    await page.route("**/__test_upload_relay", async (route) => {
      await route.fulfill({ status: 200, body: "OK" });
    });
  }

  test("loads studio, edits metadata, and saves .meta.json", async ({
    page,
  }) => {
    await setupRoutes(page);
    await setupS3UploadMock(page);

    // 1 — Sign in mock user and navigate to the studio page.
    await signInMockUserAndNavigate(page, "/#/studio?url=/gop_3frames.zmbc");

    // Set upload URL again after navigation (page reload clears window.*).
    await page.evaluate(() => {
      (window as any).ZMBC_S3_UPLOAD_URL = "/__test_upload";
    });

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

    // 4 — Click "Update" to save the .meta.json to S3.
    await page.locator("#studio-save-btn").click();

    // 5 — Verify save status shows success message (uploaded to S3).
    await expect(page.locator("#studio-save-status")).toContainText("uploaded", {
      timeout: 10_000,
    });
  });

  test("header and back button navigation work", async ({ page }) => {
    await setupRoutes(page);

    // Sign in mock user and navigate to studio
    await signInMockUserAndNavigate(page, "/#/studio?url=/gop_3frames.zmbc");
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

    await signInMockUserAndNavigate(page, "/#/studio?url=/missing.zmbc");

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

    await signInMockUserAndNavigate(page, "/#/studio?url=/gop_3frames.zmbc");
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
