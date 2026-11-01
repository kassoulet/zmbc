/**
 * Browser E2E: the Studio fetches the thumbgrid from the MEDIA host. The
 * catalog's `thumbnail` is a bucket-relative key; resolving it against the
 * SPA origin returns the browse page instead of the AVIF.
 */
import { test, expect, type Page, type Route } from "@playwright/test";
import { readFileSync } from "fs";
import { resolve } from "path";
import { fileURLToPath } from "url";
import { MOCK_USER, catalogEntry, mockCatalog, useSameOriginApi } from "./e2e-helpers";

const __dirname = fileURLToPath(new URL(".", import.meta.url));
const ZMBC = readFileSync(resolve(__dirname, "fixtures", "gop_3frames.zmbc"));

const MEDIA = "https://media.test";
const KEY = "lowres-stream/u/x/demo";
const CORS = {
  "Access-Control-Allow-Origin": "*",
  "Access-Control-Allow-Headers": "*",
  "Access-Control-Expose-Headers": "Content-Range, Content-Length, Accept-Ranges",
};

/** Range-aware `.zmbc` on the SPA origin: only the thumbnail lives on the
 *  media host in these specs, and cross-origin Range mocking is not what they
 *  guard. */
async function mockZmbcOnSpaOrigin(page: Page, spaOrigin: string): Promise<void> {
  await page.route((u) => u.origin === spaOrigin && u.pathname.endsWith(".zmbc"), async (route: Route) => {
    const m = route.request().headers()["range"]?.match(/bytes=(\d+)-(\d*)/);
    const start = m ? parseInt(m[1], 10) : 0;
    const end = m && m[2] ? Math.min(parseInt(m[2], 10), ZMBC.length - 1) : ZMBC.length - 1;
    const slice = ZMBC.subarray(start, end + 1);
    await route.fulfill({
      status: m ? 206 : 200,
      headers: {
        "Accept-Ranges": "bytes",
        "Content-Range": `bytes ${start}-${start + slice.length - 1}/${ZMBC.length}`,
      },
      body: slice,
    });
  });
}

test("studio requests the thumbgrid from the media host, not the SPA origin", async ({ page }) => {
  // The SPA origin from config, not hardcoded: the pre-push hook runs the dev
  // server on a different port to dodge a running `up.sh` stack.
  const SPA = new URL(test.info().project.use.baseURL!).origin;
  await useSameOriginApi(page);
  await page.addInitScript((m) => {
    (window as any).ZMBC_MEDIA_BASE_URL = m;
  }, MEDIA);
  await mockCatalog(page, [catalogEntry({ object_key: `${KEY}.zmbc`, thumbnail: `${KEY}-thumbgrid.avif` })]);

  await mockZmbcOnSpaOrigin(page, SPA);
  await page.route(`${MEDIA}/**/*.avif`, (route) => route.fulfill({ status: 404, headers: CORS, body: "" }));
  await page.route("**/*.meta.json", (route) => route.fulfill({ status: 404, body: "{}" }));

  const grid: string[] = [];
  page.on("request", (r) => {
    if (r.url().includes("-thumbgrid.avif")) grid.push(r.url());
  });

  await page.goto("/");
  await page.evaluate((u) => sessionStorage.setItem("zmbc-mock-user", JSON.stringify(u)), MOCK_USER);
  await page.goto(`/studio?url=${encodeURIComponent(`/${KEY}.zmbc`)}`);
  await expect(page.locator("#studio-status")).toContainText("Ready", { timeout: 30_000 });

  await expect.poll(() => grid.length, { timeout: 10_000 }).toBeGreaterThan(0);
  expect(grid.every((u) => u.startsWith(`${MEDIA}/${KEY}-thumbgrid.avif`))).toBe(true);
});

/**
 * A queued regeneration is not a rendered one: the sync service answers its
 * queue a few seconds later. The strip must say "rendering" until the sheet is
 * really there, instead of painting nothing (or the stale sheet) as if the
 * button had worked.
 */
test("the strip spins until the regenerated grid actually lands", async ({ page }) => {
  const SPA = new URL(test.info().project.use.baseURL!).origin;
  await useSameOriginApi(page);
  let regenerated = false;
  const regenerateCalls: string[] = [];

  // No media base here, on purpose: the dev server's CSP allows
  // `connect-src 'self'` and blocks an off-origin host, which would fail the
  // grid probe for a reason unrelated to the pending state. Where the grid is
  // fetched from is the test above's subject.
  await mockCatalog(page, [catalogEntry({ object_key: `${KEY}.zmbc`, thumbnail: `${KEY}-thumbgrid.avif` })]);
  await mockZmbcOnSpaOrigin(page, SPA);

  // The sheet does not exist until the regenerate request has been answered.
  await page.route((u) => u.origin === SPA && u.pathname.endsWith("-thumbgrid.avif"), (route) =>
    route.fulfill({ status: regenerated ? 200 : 404, headers: CORS, body: regenerated ? "avif" : "" }),
  );
  await page.route("**/api/admin/thumbgrid/regenerate", async (route) => {
    regenerateCalls.push(route.request().url());
    regenerated = true;
    await route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify({ ok: true, message: "Thumbgrid regeneration queued" }),
    });
  });
  await page.route("**/*.meta.json", (route) => route.fulfill({ status: 404, body: "{}" }));

  await page.goto("/");
  await page.evaluate((u) => sessionStorage.setItem("zmbc-mock-user", JSON.stringify(u)), MOCK_USER);
  await page.goto(`/studio?url=${encodeURIComponent(`/${KEY}.zmbc`)}`);
  await expect(page.locator("#studio-status")).toContainText("Ready", { timeout: 30_000 });

  await expect(page.locator("#studio-thumb-regen-btn")).toBeVisible({ timeout: 15_000 });
  await page.locator("#studio-thumb-regen-btn").click();

  // Requested, not rendered: a spinner, and no sheet to click on yet.
  const strip = page.locator("#studio-thumb-grid");
  await expect(strip.locator(".studio-thumb-grid-spinner")).toBeVisible({ timeout: 10_000 });
  await expect(strip.locator(".studio-thumb-grid-img")).toHaveCount(0);
  expect(regenerateCalls).toHaveLength(1);

  // The next poll finds the regenerated sheet and the strip replaces the
  // spinner — the only thing that ends the pending state.
  await expect(strip.locator(".studio-thumb-grid-img")).toBeVisible({ timeout: 25_000 });
  await expect(strip.locator(".studio-thumb-grid-spinner")).toHaveCount(0);
  await expect(page.locator("#studio-save-status")).toContainText("Thumbgrid regenerated");
});
