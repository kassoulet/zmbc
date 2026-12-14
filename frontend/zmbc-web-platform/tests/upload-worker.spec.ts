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
/** What `/api/presign-upload` names in `headers`; the page must send it. */
const MEDIA_CACHE_CONTROL = "public, max-age=86400";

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
  /** The `Cache-Control` each presigned PUT actually carried. */
  const putCacheControl: Record<string, string | undefined> = {};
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
          headers: {
            "Content-Type": String(body.content_type),
            // Signed by the Worker; the browser is the only party that can set
            // it now that nothing is copied server-side.
            "Cache-Control": MEDIA_CACHE_CONTROL,
          },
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
    const path = new URL(req.url()).pathname;
    calls.push(`${req.method()}:${path}`);
    if (req.method() === "PUT") putCacheControl[path] = req.headers()["cache-control"];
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
    // The 320×240 card poster rides the same grant.
    "presign:image/avif:poster",
    "PUT:/poster",
    // The encoding report rides it too (kind: 'report', application/json).
    "presign:application/json:report",
    "PUT:/report",
    `complete:${KEY}`,
  ]);

  // Every PUT sends exactly the Cache-Control the grant signed. The presigned
  // PUT is the only place that metadata can be set (see presign.ts), and R2
  // rejects the request outright if a signed header is absent — so a page that
  // dropped it would fail every upload, not just lose the cache policy.
  expect(putCacheControl).toEqual({
    "/zmbc": MEDIA_CACHE_CONTROL,
    "/grid": MEDIA_CACHE_CONTROL,
    "/poster": MEDIA_CACHE_CONTROL,
    "/report": MEDIA_CACHE_CONTROL,
  });
});

// ── Failure reporting ───────────────────────────────────────────────────

/**
 * The failure half of the same contract: an upload app talks to two origins
 * (the API and the storage host the presign names), and when it dies it must
 * say WHICH one and HOW — a bare "network error" sends the operator to debug
 * their own connection while the API sits there answering fine.
 *
 * These are the three shapes the browser can produce:
 *   - no response at all (`xhr.onerror`, status 0) — a host that does not
 *     resolve here, a closed port, or a CORS refusal;
 *   - an HTTP refusal from a host that did answer (expired/mis-signed URL);
 *   - the API itself unreachable before any bytes move.
 */
test.describe("upload failures name the host that failed", () => {
  const MOCK_USER = { id: "user_x", name: "Tester", username: "t@x.test", email: "t@x.test", avatar: "👤" };

  /** Open `#/upload` signed in, pointed at a mocked API origin. */
  async function openUpload(page: import("@playwright/test").Page): Promise<void> {
    await page.addInitScript((user) => {
      Object.defineProperty(window as any, "ZMBC_API_BASE_URL", {
        value: "https://api.example",
        writable: false,
        configurable: false,
      });
      sessionStorage.setItem("zmbc-mock-user", JSON.stringify(user));
    }, MOCK_USER);
    await page.goto("/upload");
    await page.waitForLoadState("networkidle");
    await page.locator("#upload-file-input").setInputFiles({
      name: "tiny_opus_8gops.zmbc",
      mimeType: "application/octet-stream",
      buffer: FIXTURE_BYTES,
    });
    await expect(page.locator("#upload-start-btn")).toBeEnabled({ timeout: 10_000 });
  }

  /** Presign answers with `storageUrl`; `/api/upload-complete` is recorded. */
  async function mockPresign(
    page: import("@playwright/test").Page,
    storageUrl: string,
  ): Promise<{ completed: () => boolean }> {
    let completed = false;
    await page.route("https://api.example/**", async (route) => {
      const path = new URL(route.request().url()).pathname;
      if (path === "/api/presign-upload") {
        return route.fulfill({
          status: 200,
          contentType: "application/json",
          body: JSON.stringify({
            url: storageUrl,
            method: "PUT",
            key: KEY,
            headers: { "Content-Type": "application/octet-stream" },
          }),
        });
      }
      if (path === "/api/upload-complete") {
        completed = true;
        return route.fulfill({ status: 200, contentType: "application/json", body: "{}" });
      }
      if (path === "/api/auth/me") {
        return route.fulfill({
          status: 200,
          contentType: "application/json",
          body: JSON.stringify({ id: "user_x", name: "Tester", email: "t@x.test", admin: false }),
        });
      }
      return route.fulfill({ status: 200, contentType: "application/json", body: "{}" });
    });
    return { completed: () => completed };
  }

  test("a presigned host that never answers is named, with what to check", async ({ page }) => {
    test.setTimeout(60_000);
    const state = await mockPresign(page, "https://storage.invalid:9444/lowres-stream/x.zmbc");
    // Nothing listens there: the browser reports this as an XHR error with
    // status 0 — the exact symptom a `PUBLIC_HOST` that resolves nowhere gives.
    await page.route("https://storage.invalid:9444/**", (route) => route.abort("connectionrefused"));

    await openUpload(page);
    await page.locator("#upload-start-btn").click();

    await expect(page.locator("#upload-result-title")).toHaveText("Upload failed", { timeout: 30_000 });
    const detail = page.locator("#upload-result-detail");
    await expect(detail).toContainText("No response from the storage host storage.invalid:9444");
    // The cause the operator can act on, not "check your internet".
    await expect(detail).toContainText(/does not resolve|refuses the connection|does not allow this page's origin/);
    // The old wording must not come back.
    await expect(detail).not.toContainText("Network error");
    // Nothing was catalogued, and the upload stays retryable.
    expect(state.completed()).toBe(false);
    await expect(page.locator("#upload-retry-btn")).toBeVisible();
  });

  test("a storage host that answers and refuses reports its HTTP status", async ({ page }) => {
    test.setTimeout(60_000);
    await mockPresign(page, "https://storage.invalid:9444/lowres-stream/x.zmbc");
    await page.route("https://storage.invalid:9444/**", (route) =>
      route.fulfill({ status: 403, contentType: "text/plain", body: "denied" }),
    );

    await openUpload(page);
    await page.locator("#upload-start-btn").click();

    await expect(page.locator("#upload-result-title")).toHaveText("Upload failed", { timeout: 30_000 });
    const detail = page.locator("#upload-result-detail");
    await expect(detail).toContainText("storage.invalid:9444 rejected the upload (HTTP 403");
    await expect(detail).not.toContainText("No response");
  });

  test("an unreachable API is reported as the API, not as the storage", async ({ page }) => {
    test.setTimeout(60_000);
    // Every API call dies: the presign never even mints a URL.
    await page.route("https://api.example/**", (route) => route.abort("connectionrefused"));

    await openUpload(page);
    await page.locator("#upload-start-btn").click();

    await expect(page.locator("#upload-result-title")).toHaveText("Upload failed", { timeout: 30_000 });
    const detail = page.locator("#upload-result-detail");
    await expect(detail).toContainText("/api/presign-upload got no response from the API at api.example");
    await expect(detail).not.toContainText("storage host");
  });
});
