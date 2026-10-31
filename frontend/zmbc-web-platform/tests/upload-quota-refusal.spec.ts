/**
 * A rate-limited user is stopped BEFORE the work starts — in the built app.
 *
 * The encode can run for minutes and the PUT for as long as the link needs, so
 * being refused by `upload-complete` afterwards throws that time away. The
 * upload page therefore asks `/api/auth/upload-ok` first and refuses up front,
 * naming the limit that was hit and when it resets.
 *
 * These specs drive the real page against a mocked Worker and assert on what
 * did NOT happen (no presign request, no upload-complete) as well as on the
 * message the user sees. The unit suite covers the same path in jsdom
 * (`tests/upload-quota.test.ts`, `tests/upload-quota-transcode.test.ts`); this
 * one covers the built bundle, the mocked HTTP boundary and the real UI.
 *
 * The transcode case needs ffmpeg (ZMBV capture, as `upload-multi-avi.spec.ts`).
 * Run: `npx playwright test tests/upload-quota-refusal.spec.ts`
 */
import { test, expect, type Page } from "@playwright/test";
import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

/** The mocked host is outside the app's CSP connect-src. */
test.use({ bypassCSP: true });

const API = "https://api.example";
const R2 = "https://r2.example";

interface Calls {
  /** Quota pre-flight requests, with their bodies. */
  quota: Array<Record<string, unknown>>;
  /** Requests that would only happen AFTER the pre-flight allowed the work. */
  preset: number;
  complete: number;
}

/**
 * Mock the Worker API. `quota` answers the pre-flight, so a test can refuse,
 * allow, or change its mind between clicks.
 */
async function mockWorker(
  page: Page,
  quota: () => { status: number; body: unknown },
): Promise<Calls> {
  const calls: Calls = { quota: [], preset: 0, complete: 0 };

  await page.addInitScript((api: string) => {
    Object.defineProperty(window, "ZMBC_API_BASE_URL", {
      value: api,
      writable: false,
      configurable: false,
    });
    // The Playwright dev server runs with VITE_MOCK_AUTH=true, so identity
    // comes from this session slot and no `/api/auth/me` call is made. The
    // quota pre-flight still goes to the (mocked) Worker.
    sessionStorage.setItem(
      "zmbc-mock-user",
      JSON.stringify({
        id: "user_x",
        name: "Tester",
        username: "t@x.test",
        email: "t@x.test",
        avatar: "👤",
      }),
    );
  }, API);

  await page.route(`${API}/**`, async (route) => {
    const request = route.request();
    const path = new URL(request.url()).pathname;
    // The Worker's own CORS answer (index.ts): the mocked origin must grant
    // the page's origin, with credentials, or the browser drops the response
    // and the app reads every call as "signed out".
    const origin = request.headers()["origin"] ?? "";
    const cors = {
      "Access-Control-Allow-Origin": origin,
      "Access-Control-Allow-Credentials": "true",
      "Access-Control-Allow-Headers": "Authorization, Content-Type",
      "Access-Control-Allow-Methods": "GET, POST, PATCH, DELETE, OPTIONS",
    };
    const json = (status: number, body: unknown) =>
      route.fulfill({
        status,
        contentType: "application/json",
        headers: cors,
        body: JSON.stringify(body),
      });

    if (request.method() === "OPTIONS") return route.fulfill({ status: 204, headers: cors, body: "" });

    switch (path) {
      case "/api/auth/me":
        // Only reached when mock auth is off (a production-style build).
        return json(200, { id: "user_x", name: "Tester", email: "t@x.test", admin: false });
      case "/api/auth/upload-ok": {
        const body = (route.request().postDataJSON?.() ?? {}) as Record<string, unknown>;
        calls.quota.push(body);
        const q = quota();
        return json(q.status, q.body);
      }
      case "/api/presign-upload":
        calls.preset += 1;
        return json(200, {
          url: `${R2}/object`,
          method: "PUT",
          key: "lowres-stream/u/user_x/abc-clip.mkv",
          headers: { "Content-Type": "video/x-matroska" },
        });
      case "/api/upload-complete":
        calls.complete += 1;
        return json(200, {
          key: "lowres-stream/u/user_x/abc-clip.mkv",
          width: 320,
          height: 240,
          duration_ms: 1000,
          catalogued: true,
        });
      default:
        return json(404, { error: `unexpected request: ${path}` });
    }
  });

  await page.route(`${R2}/**`, (route) => route.fulfill({ status: 200, body: "" }));
  return calls;
}

/** An AV1 + Opus MKV as far as this page is concerned: the server checks it. */
function fakeMkv(): Buffer {
  return Buffer.concat([
    Buffer.from([0x1a, 0x45, 0xdf, 0xa3]), // EBML
    Buffer.alloc(64, 0),
  ]);
}

function makeAvi(dir: string): Buffer {
  const out = join(dir, "capture.avi");
  execFileSync("ffmpeg", [
    "-y", "-hide_banner", "-loglevel", "error",
    "-f", "lavfi", "-i", "smptebars=size=320x240:rate=10:duration=1",
    "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=44100:duration=1",
    "-c:v", "zmbv", "-pix_fmt", "bgr0", "-c:a", "pcm_s16le", "-ac", "2", "-shortest", out,
  ]);
  return readFileSync(out);
}

const HOUR = { status: 429, body: { error: "rate limit exceeded", limit: "hour", retry_after: 600 } };

test("an upload is refused before any bytes are sent", async ({ page }) => {
  const calls = await mockWorker(page, () => HOUR);

  await page.goto("/upload");
  await page.waitForLoadState("networkidle");
  await page.locator("#upload-file-input").setInputFiles({
    name: "clip.mkv",
    mimeType: "video/x-matroska",
    buffer: fakeMkv(),
  });

  await expect(page.locator("#upload-start-btn")).toBeEnabled({ timeout: 30_000 });
  await page.locator("#upload-start-btn").click();

  await expect(page.locator("#upload-result-detail")).toHaveText(
    "You have reached this hour's upload limit. It resets in about 10 minutes. Nothing was uploaded.",
  );
  expect(calls.quota).toEqual([{ action: "upload" }]);
  expect(calls.preset).toBe(0);
  expect(calls.complete).toBe(0);
});

test("a transcode is refused before the encoder starts", async ({ page }) => {
  test.setTimeout(120_000);
  const dir = mkdtempSync(join(tmpdir(), "zmbc-quota-"));
  const avi = makeAvi(dir);
  const calls = await mockWorker(page, () => HOUR);

  await page.goto("/upload");
  await page.waitForLoadState("networkidle");
  await page.locator("#upload-file-input").setInputFiles({
    name: "capture.avi",
    mimeType: "video/x-msvideo",
    buffer: avi,
  });

  // The AVI is fine — only the quota stops it.
  await expect(page.locator("#upload-transcode-btn")).toBeEnabled({ timeout: 30_000 });
  await page.locator("#upload-transcode-btn").click();

  await expect(page.locator("#upload-result-detail")).toHaveText(
    "You have reached this hour's upload limit. It resets in about 10 minutes. Nothing was uploaded.",
  );
  // Nothing was encoded: the progress line never appeared.
  await expect(page.locator("#upload-progress-section")).toBeHidden();
  expect(calls.preset).toBe(0);
  expect(calls.complete).toBe(0);
  // The control stays live, so the same file can go once the window resets.
  await expect(page.locator("#upload-transcode-btn")).toBeEnabled();
});

test("the same upload goes through once the window resets", async ({ page }) => {
  let refused = true;
  const calls = await mockWorker(page, () =>
    refused ? HOUR : { status: 200, body: { ok: true } },
  );

  await page.goto("/upload");
  await page.waitForLoadState("networkidle");
  await page.locator("#upload-file-input").setInputFiles({
    name: "clip.mkv",
    mimeType: "video/x-matroska",
    buffer: fakeMkv(),
  });

  await page.locator("#upload-start-btn").click();
  await expect(page.locator("#upload-result-detail")).toContainText("upload limit");
  expect(calls.preset).toBe(0);

  // The window rolls over; nothing else changes.
  refused = false;
  await page.locator("#upload-retry-btn").click();
  await expect(page.locator("#upload-start-btn")).toBeEnabled();
  await page.locator("#upload-start-btn").click();

  await expect(page.locator("#upload-result-title")).toContainText("uploaded", { timeout: 60_000 });
  expect(calls.preset).toBeGreaterThan(0);
  expect(calls.complete).toBe(1);
});
