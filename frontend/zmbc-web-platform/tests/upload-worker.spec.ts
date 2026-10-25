/**
 * Worker upload path: with ZMBC_API_BASE_URL set, `#/upload` must use the
 * Worker contract (W18) — POST /api/presign-upload → PUT the bytes to the
 * presigned R2 URL → presign + PUT the thumbgrid and card poster → POST /api/upload-complete
 * — and never touch the presigned-POST relay.
 *
 * Run:
 *   npx playwright test tests/upload-worker.spec.ts
 */

import { test, expect } from "@playwright/test";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

const FIXTURE_BYTES = readFileSync(
  fileURLToPath(new URL("./fixtures/tiny_opus_8gops.zmbc", import.meta.url)),
);
// The mocked hosts are outside the app's CSP connect-src.
test.use({ bypassCSP: true });

const KEY = "lowres-stream/u/user_x/abc-tiny_opus_8gops.zmbc";

test("uploads through the Worker presign + upload-complete API", async ({ page }) => {
  test.setTimeout(90_000);

  // Non-writable so a dev server's own injected value cannot override it
  // (see upload-direct-thumbgrid.spec.ts).
  await page.addInitScript(() => {
    Object.defineProperty(window as any, "ZMBC_API_BASE_URL", {
      value: "https://api.example",
      writable: false,
      configurable: false,
    });
  });

  // The dev server runs with VITE_MOCK_AUTH=true (playwright.config.ts), so
  // the signed-in identity comes from the mock session, not /api/auth/me.
  await page.addInitScript(() => {
    sessionStorage.setItem(
      "zmbc-mock-user",
      JSON.stringify({ id: "user_x", name: "Tester", username: "t@x.test", email: "t@x.test", avatar: "👤" }),
    );
  });

  const calls: string[] = [];
  await page.route("https://api.example/**", async (route) => {
    const req = route.request();
    const path = new URL(req.url()).pathname;
    const body = (req.postDataJSON?.() ?? {}) as Record<string, unknown>;
    if (path === "/api/presign-upload") {
      calls.push(`presign:${body.content_type}${body.kind ? `:${body.kind}` : ""}`);
      const avif = body.content_type === "image/avif";
      const target =
        !avif
          ? body.content_type === "application/json"
            ? "report"
            : "zmbc"
          : body.kind === "poster"
            ? "poster"
            : "grid";
      return route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify({
          url: `https://r2.example/${target}`,
          method: "PUT",
          key: KEY,
          headers: { "Content-Type": String(body.content_type) },
        }),
      });
    }
    // Signed-in session (F3/F-D): the HttpOnly cookie is the Worker's
    // business; the SPA learns who it is from /api/auth/me.
    if (path === "/api/auth/me") {
      return route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify({ id: "user_x", name: "Tester", email: "t@x.test", admin: false }),
      });
    }
    if (path === "/api/upload-complete") {
      calls.push(`complete:${body.key}`);
      return route.fulfill({ status: 200, contentType: "application/json", body: "{}" });
    }
    return route.fulfill({ status: 404, body: "" });
  });
  await page.route("https://r2.example/**", async (route) => {
    const req = route.request();
    calls.push(`${req.method()}:${new URL(req.url()).pathname}`);
    await route.fulfill({ status: 200, body: "" });
  });

  await page.goto("/upload");
  await page.waitForLoadState("networkidle");
  await page.locator("#upload-file-input").setInputFiles({
    name: "tiny_opus_8gops.zmbc",
    mimeType: "application/octet-stream",
    buffer: FIXTURE_BYTES,
  });
  await expect(page.locator("#upload-start-btn")).toBeEnabled({ timeout: 10_000 });
  await page.locator("#upload-start-btn").click();

  await expect(page.locator("#upload-result-card")).toBeVisible({ timeout: 60_000 });
  await expect(page.locator("#upload-result-title")).toContainText("Upload complete!");
  expect(calls).toEqual([
    "presign:application/octet-stream",
    "PUT:/zmbc",
    "presign:image/avif",
    "PUT:/grid",
    // the 320×240 card poster rides the same grant.
    "presign:image/avif:poster",
    "PUT:/poster",
    // The encoding report rides it too (kind: 'report', application/json).
    "presign:application/json:report",
    "PUT:/report",
    `complete:${KEY}`,
  ]);
});
