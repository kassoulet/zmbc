/**
 * Browser E2E: the studio thumbnail selector picks a **GOP** (one thumbgrid
 * cell), not an exact frame.
 *
 * Uses the 3-frame fixture (1 GOP) with mocked routes so it runs anywhere.
 * Verifies:
 *   1. The preview label reads "GOP 1 / 1 · Frame 1 / 3" (GOP semantics)
 *   2. The scrubber's range is GOP-counted (max = gopCount - 1 = 0)
 *   3. Selecting stores the GOP ("Selected: GOP #0")
 *   4. The saved .meta.json carries `thumbnail_gop` (+ `thumbnail_keyframe`
 *      in sync with the GOP's keyframe for older consumers)
 *   5. The thumbgrid strip stays hidden when no grid file exists (fixture)
 *
 * Run with: npx playwright test tests/e2e-studio-gop-selector.spec.ts
 */

import { test, expect, type Route } from "@playwright/test";
import { createHmac } from "crypto";
import { readFileSync } from "fs";
import { resolve } from "path";
import { fileURLToPath } from "url";

const __dirname = fileURLToPath(new URL(".", import.meta.url));

/** Mock auth secret — must match the one in auth.ts. */
const MOCK_SECRET = "zmbc-mock-auth-dev-secret-2026";

/** Absolute path to the test .zmbc fixture (1 GOP, 3 frames). */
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

// ── Route handlers (deterministic fixture data) ────────────────────────

async function setupRoutes(page: import("@playwright/test").Page): Promise<void> {
  // Serve the fixture for any .zmbc request, honouring HTTP Range so the
  // streaming decoder's Range verification passes.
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

  // No existing .meta.json sidecar.
  await page.route("**/*.meta.json", async (route: Route) => {
    await route.fulfill({ status: 404, contentType: "application/json", body: "{}" });
  });

  // Test manifest.
  await page.route("**/manifest.json", async (route: Route) => {
    await route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify(FAKE_MANIFEST),
    });
  });

  // Pouët API calls (avoid CORS noise).
  await page.route("**/api.pouet.net/**", async (route: Route) => {
    await route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify({ success: false, results: [] }),
    });
  });

  // The derived thumbgrid URL (<stem>-thumbgrid.avif) must 404 — no grid
  // exists for the fixture, so the strip stays hidden.
  await page.route("**/*-thumbgrid.avif", async (route: Route) => {
    await route.fulfill({ status: 404, body: "" });
  });
}

/** Set the upload URL on the CURRENT document (must run after the page's
 *  first real navigation — a hash-only navigation keeps window properties). */
async function setUploadUrl(page: import("@playwright/test").Page): Promise<void> {
  await page.evaluate(() => {
    (window as any).ZMBC_S3_UPLOAD_URL = "/__test_upload";
  });
}

/** Capture the .meta.json multipart upload so tests can assert its JSON.
 *  The XHR body is captured via a request listener (postData() on the route
 *  handler comes back empty for multipart/form-data). */
async function setupS3UploadMock(
  page: import("@playwright/test").Page,
  onRelayBody: (body: string) => void,
): Promise<void> {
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
        }),
      });
    } else {
      await route.fulfill({ status: 405 });
    }
  });

  await page.route("**/__test_upload_relay", async (route) => {
    await route.fulfill({ status: 200, body: "OK" });
  });

  // Capture the uploaded body from the request event (fires for routed
  // requests too, and exposes the multipart body that the route handler's
  // postData() reports as empty).
  page.on("request", (req) => {
    if (req.method() === "POST" && req.url().includes("__test_upload_relay")) {
      try {
        onRelayBody(req.postData() ?? "");
      } catch {
        onRelayBody("");
      }
    }
  });
}

// ── Mock auth helpers ──────────────────────────────────────────────────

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

async function signInMockUserAndNavigate(
  page: import("@playwright/test").Page,
  studioUrl: string,
): Promise<void> {
  await page.goto("/#/");
  await page.waitForLoadState("domcontentloaded");
  await page.evaluate(
    (t) => sessionStorage.setItem("zmbc-auth-token", t),
    generateMockToken(),
  );
  await page.goto(studioUrl);
}

// ── Tests ──────────────────────────────────────────────────────────────

test.describe("studio thumbnail selector — GOP-based", () => {
  test("previews and selects a GOP (thumbgrid cell), not a frame", async ({
    page,
  }) => {
    await setupRoutes(page);
    await signInMockUserAndNavigate(page, "/#/studio?url=gop_3frames.zmbc");

    await expect(page.locator("#studio-status")).toContainText("Ready", {
      timeout: 30_000,
    });

    // 1 — The preview label reports GOP + its keyframe frame.
    const label = page.locator("#studio-thumb-frame-label");
    await expect(label).toHaveText("GOP 1 / 1 · Frame 1 / 3", { timeout: 15_000 });

    // 2 — The scrubber range is GOP-counted (1 GOP → max 0).
    await expect(page.locator("#studio-thumb-scrubber")).toHaveAttribute("max", "0");

    // 3 — Next/prev cannot step past the single GOP.
    await page.locator("#studio-thumb-next").click();
    await expect(label).toHaveText("GOP 1 / 1 · Frame 1 / 3");

    // 4 — Selecting stores the GOP.
    await page.locator("#studio-thumb-select-btn").click();
    const badge = page.locator(".thumbnail-current-badge");
    await expect(badge).toHaveText("Selected: GOP #0", { timeout: 5_000 });

    // 5 — No thumbgrid file for the fixture → strip stays hidden.
    await expect(page.locator("#studio-thumb-grid")).toBeHidden();
  });

  test("saved .meta.json carries thumbnail_gop (+ thumbnail_keyframe in sync)", async ({
    page,
  }) => {
    let relayBody = "";
    await setupS3UploadMock(page, (b) => {
      relayBody = b;
    });
    await setupRoutes(page);

    // Sign in manually: the upload URL is a window property, so it must be
    // set AFTER the first real navigation (the studio hop is a hash-only
    // same-document navigation and preserves it).
    await page.goto("/#/");
    await page.waitForLoadState("domcontentloaded");
    await page.evaluate(
      (t) => sessionStorage.setItem("zmbc-auth-token", t),
      generateMockToken(),
    );
    await setUploadUrl(page);
    await page.goto("/#/studio?url=gop_3frames.zmbc");

    await expect(page.locator("#studio-status")).toContainText("Ready", {
      timeout: 30_000,
    });

    // Save (GOP 0 is the default selection).
    await page.locator("#studio-save-btn").click();
    await expect(page.locator("#studio-save-status")).toContainText("uploaded", {
      timeout: 10_000,
    });

    // The uploaded multipart body is the .meta.json — assert both fields.
    // (The payload is pretty-printed, so tolerate whitespace around the colon.)
    expect(relayBody).toMatch(/"thumbnail_gop"\s*:\s*0/);
    expect(relayBody).toMatch(/"thumbnail_keyframe"\s*:\s*0/);
  });
});
