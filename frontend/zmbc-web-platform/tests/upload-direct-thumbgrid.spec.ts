/**
 * Direct-upload thumbgrid regression test.
 *
 * A DIRECT `.zmbc` upload (no transcode step) must still ship a client
 * thumbgrid: the upload page reads the file, hands it to a one-off encode
 * worker (`{ type: "thumbgrid" }` → Rust `render_zmbc_thumbgrid` in the
 * encoder wasm), and uploads the resulting real-AVIF contact sheet as
 * `<stem>-thumbgrid.avif` right after the `.zmbc` POST — overwriting the
 * relay's lower-quality grid so the studio has thumbnails the moment the
 * upload lands.
 *
 * This spec drives the real `#/upload` flow against a fixture .zmbc with
 * mocked presign-relay + S3 endpoints, and asserts the client grid was
 * rendered AND uploaded under the `-thumbgrid.avif` key.
 *
 * Run:
 *   npx playwright test tests/upload-direct-thumbgrid.spec.ts
 */

import { test, expect } from "@playwright/test";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

const FIXTURE_PATH = fileURLToPath(
  new URL("./fixtures/tiny_opus_8gops.zmbc", import.meta.url),
);
const FIXTURE_BYTES = readFileSync(FIXTURE_PATH);

/** Filename of the file part in the S3 multipart POST body. */
function uploadedFileParts(raw: string | null): string[] {
  if (!raw) return [];
  const names: string[] = [];
  const re = /name="file"; filename="([^"]+)"/g;
  let m: RegExpExecArray | null;
  while ((m = re.exec(raw)) !== null) names.push(m[1]);
  return names;
}

// The mocked hosts are outside the app's CSP connect-src.
test.use({ bypassCSP: true });

test.describe("direct .zmbc upload thumbgrid", () => {
  test("renders and uploads the client AVIF grid alongside the .zmbc", async ({
    page,
  }) => {
    test.setTimeout(90_000);

    // Configure the presign relay before the app boots.
    //
    // Define the global as NON-WRITABLE: a Vite dev server started with
    // ZMBC_S3_UPLOAD_URL set (e.g. `up.sh` injects http://localhost:8001/)
    // emits its own `window.ZMBC_S3_UPLOAD_URL = …` assignment from a
    // head-prepended script that runs AFTER this init script — a plain
    // assignment here would silently lose to it and the page would upload
    // to the REAL relay instead of the mocks below. The injection script is
    // sloppy-mode, so its assignment against a non-writable property is a
    // no-op and this mock always wins.
    await page.addInitScript(() => {
      Object.defineProperty(window as any, "ZMBC_S3_UPLOAD_URL", {
        value: "https://relay.example/presign",
        writable: false,
        configurable: false,
      });
      // Same non-writable trick for the relay's bearer token: the write
      // routes are gated (`PRESIGN_API_TOKEN`), and the value a deployment
      // supplies reaches the page as this runtime global.
      Object.defineProperty(window as any, "ZMBC_S3_UPLOAD_TOKEN", {
        value: "test-relay-token",
        writable: false,
        configurable: false,
      });
    });

    // Every request that reached each host, with its Authorization header —
    // the relay must be given the token, S3 must NOT be (an unexpected header
    // there breaks the presigned POST policy).
    const relayAuth: (string | null)[] = [];
    const s3Auth: (string | null)[] = [];

    // Presign relay: hand out a (fake) presigned S3 POST for any filename.
    await page.route("https://relay.example/**", async (route) => {
      const req = route.request();
      relayAuth.push(req.headers()["authorization"] ?? null);
      if (req.method() !== "POST") {
        return route.fulfill({ status: 404, body: "not found" });
      }
      const body = (req.postDataJSON?.() ?? {}) as Record<string, unknown>;
      const filename = String(body.filename ?? "file.zmbc");
      await route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify({
          url: "https://s3.example/upload",
          fields: {
            key: `lowres-stream/${filename}`,
            policy: "fake-policy",
            "x-amz-signature": "fake-sig",
          },
        }),
      });
    });

    // S3 POST target: record the uploaded file parts and accept.
    const uploadedParts: string[] = [];
    await page.route("https://s3.example/**", async (route) => {
      const raw = route.request().postData();
      s3Auth.push(route.request().headers()["authorization"] ?? null);
      const parts = uploadedFileParts(raw);
      if (parts.length > 0) uploadedParts.push(...parts);
      await route.fulfill({ status: 200, body: "" });
    });

    await page.goto("/upload");
    await page.waitForLoadState("networkidle");
    await expect(page.locator("#upload-status")).toContainText(
      "Drop a .zmbc, .avi or .mkv file to begin",
      { timeout: 30_000 },
    );

    // Drop the fixture .zmbc — a DIRECT upload, no transcode step.
    await page.locator("#upload-file-input").setInputFiles({
      name: "tiny_opus_8gops.zmbc",
      mimeType: "application/octet-stream",
      buffer: FIXTURE_BYTES,
    });
    await expect(page.locator("#upload-start-btn")).toBeVisible({ timeout: 10_000 });
    await expect(page.locator("#upload-start-btn")).toBeEnabled({ timeout: 10_000 });

    // Start the upload (grid render runs in a one-off worker in parallel).
    await page.locator("#upload-start-btn").click();

    // Upload must complete (result card).
    await expect(page.locator("#upload-result-card")).toBeVisible({ timeout: 60_000 });
    await expect(page.locator("#upload-result-title")).toContainText("Upload complete!", {
      timeout: 10_000,
    });

    // The client thumbgrid must have been uploaded as the
    // `<stem>-thumbgrid.avif` sidecar — proving the direct-upload worker
    // path rendered it. (The .meta.json sidecar rides along afterwards.)
    expect(uploadedParts).toContain("tiny_opus_8gops.zmbc");
    expect(uploadedParts).toContain("tiny_opus_8gops-thumbgrid.avif");
    expect(uploadedParts).toContain("tiny_opus_8gops.meta.json");

    // The relay's write routes are bearer-gated: every request that hit it
    // (the .zmbc presign, then one per sidecar) carries the configured
    // token, and nothing sent to the object store does.
    expect(relayAuth.length).toBeGreaterThan(0);
    expect([...new Set(relayAuth)]).toEqual(["Bearer test-relay-token"]);
    expect([...new Set(s3Auth)]).toEqual([null]);
  });
});