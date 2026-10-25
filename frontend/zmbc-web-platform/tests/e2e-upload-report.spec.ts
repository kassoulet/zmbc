/**
 * End to end: dropping a `.zmbc` on `#/upload` leaves two things behind — the
 * video, and its `<stem>.report.json` encoding report.
 *
 * The API here is a stateful stand-in for the Worker (presign → PUT →
 * upload-complete), so the assertions are about the artifacts a real upload
 * produces rather than about how the page talks: the catalog row the Worker
 * would write, the uploaded object, and the report's own contents — schema,
 * source, settings and one entry per GOP.
 *
 * Run:
 *   npx playwright test tests/e2e-upload-report.spec.ts
 */

import { test, expect } from "@playwright/test";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

const FIXTURE_BYTES = readFileSync(
  fileURLToPath(new URL("./fixtures/tiny_opus_8gops.zmbc", import.meta.url)),
);
/** The fixture's GOP count (see its name and the report's own `gop_count`). */
const FIXTURE_GOPS = 8;

// The mocked hosts are outside the app's CSP connect-src.
test.use({ bypassCSP: true });

const VIDEO_KEY = "lowres-stream/u/user_x/abc-tiny_opus_8gops.zmbc";
const STEM = VIDEO_KEY.replace(/\.zmbc$/, "");

test("uploading a .zmbc catalogues it and writes its report.json", async ({ page }) => {
  test.setTimeout(120_000);

  await page.addInitScript(() => {
    // Non-writable so a dev server's own injected value cannot override it.
    Object.defineProperty(window as any, "ZMBC_API_BASE_URL", {
      value: "https://api.example",
      writable: false,
      configurable: false,
    });
    // The dev server runs with VITE_MOCK_AUTH=true (playwright.config.ts).
    sessionStorage.setItem(
      "zmbc-mock-user",
      JSON.stringify({ id: "user_x", name: "Tester", username: "t@x.test", email: "t@x.test", avatar: "👤" }),
    );
  });

  /** What the page PUT, keyed by bucket key. */
  const objects = new Map<string, { bytes: Buffer; contentType: string }>();
  /** The rows upload-complete would write. */
  const catalog: Array<{ key: string; title: string }> = [];

  await page.route("https://api.example/**", async (route) => {
    const req = route.request();
    const path = new URL(req.url()).pathname;
    const body = (req.postDataJSON?.() ?? {}) as Record<string, unknown>;

    if (path === "/api/auth/me") {
      return route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify({ id: "user_x", name: "Tester", email: "t@x.test", admin: false }),
      });
    }

    if (path === "/api/presign-upload") {
      const contentType = String(body.content_type);
      const key =
        contentType === "image/avif"
          ? body.kind === "poster"
            ? `${STEM}.thumb.avif`
            : `${STEM}-thumbgrid.avif`
          : contentType === "application/json"
            ? `${STEM}.report.json`
            : VIDEO_KEY;
      return route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify({
          url: `https://r2.example/put?key=${encodeURIComponent(key)}`,
          method: "PUT",
          key,
          headers: { "Content-Type": contentType },
        }),
      });
    }

    if (path === "/api/upload-complete") {
      catalog.push({ key: String(body.key), title: String(body.title ?? "") });
      return route.fulfill({ status: 200, contentType: "application/json", body: "{}" });
    }

    return route.fulfill({ status: 404, body: "" });
  });

  await page.route("https://r2.example/**", async (route) => {
    const req = route.request();
    const key = new URL(req.url()).searchParams.get("key") ?? "";
    if (req.method() === "PUT") {
      objects.set(key, {
        bytes: req.postDataBuffer() ?? Buffer.alloc(0),
        contentType: req.headers()["content-type"] ?? "",
      });
    }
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
  await expect(page.locator("#upload-result-card")).toBeVisible({ timeout: 90_000 });
  await expect(page.locator("#upload-result-title")).toContainText("Upload complete!");

  // ── The video and the catalog row ──────────────────────────────────
  expect(catalog).toHaveLength(1);
  expect(catalog[0].key).toBe(VIDEO_KEY);
  expect(catalog[0].title.length).toBeGreaterThan(0);

  const video = objects.get(VIDEO_KEY);
  expect(video, "the .zmbc was PUT to its key").toBeDefined();
  expect(video!.bytes.subarray(0, 4).toString("latin1")).toBe("ZMBC");
  // The META chunk the page stamps on makes it at least the fixture's size.
  expect(video!.bytes.length).toBeGreaterThanOrEqual(FIXTURE_BYTES.length);

  // ── The encoding report ────────────────────────────────────────────
  const reportObject = objects.get(`${STEM}.report.json`);
  expect(reportObject, "the report was PUT beside the video").toBeDefined();
  expect(reportObject!.contentType).toBe("application/json");

  const report = JSON.parse(reportObject!.bytes.toString("utf8"));
  expect(report.schema).toBe("zmbc-encoding-report/1");
  expect(report.source.kind).toBe("zmbc");
  expect(report.source.width).toBeGreaterThan(0);
  expect(report.source.height).toBeGreaterThan(0);
  // A direct `.zmbc` upload was encoded elsewhere: the page documents it as-is.
  expect(report.encoding.path).toBe("passthrough");
  expect(report.output.name).toBe("tiny_opus_8gops.zmbc");
  expect(report.output.media_type).toBe("zmbc");
  expect(report.output.size_bytes).toBe(video!.bytes.length);

  expect(report.output.gop_count).toBe(FIXTURE_GOPS);
  expect(report.gops).toHaveLength(FIXTURE_GOPS);
  for (const gop of report.gops) {
    expect(gop.bytes).toBeGreaterThan(0);
    expect(gop.frames).toBeGreaterThan(0);
    expect(gop.offset_bytes).toBeGreaterThan(0);
  }
  // The GOP entries account for the file: their sizes plus the header/index.
  expect(report.gop_summary.count).toBe(FIXTURE_GOPS);
  expect(report.gop_summary.total_bytes).toBe(
    report.gops.reduce((n: number, g: { bytes: number }) => n + g.bytes, 0),
  );
  const share = report.gops.reduce((n: number, g: { share_pct: number }) => n + g.share_pct, 0);
  expect(share).toBeGreaterThan(90);
  expect(share).toBeLessThanOrEqual(100.5);
});
