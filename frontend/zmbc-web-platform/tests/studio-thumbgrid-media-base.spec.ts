/**
 * Browser E2E: the Studio fetches the thumbgrid from the MEDIA host. The
 * catalog's `thumbnail` is a bucket-relative key; resolving it against the
 * SPA origin returns the browse page instead of the AVIF.
 */
import { test, expect, type Route } from "@playwright/test";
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

test("studio requests the thumbgrid from the media host, not the SPA origin", async ({ page }) => {
  // The SPA origin from config, not hardcoded: the pre-push hook runs the dev
  // server on a different port to dodge a running `up.sh` stack.
  const SPA = new URL(test.info().project.use.baseURL!).origin;
  await useSameOriginApi(page);
  await page.addInitScript((m) => {
    (window as any).ZMBC_MEDIA_BASE_URL = m;
  }, MEDIA);
  await mockCatalog(page, [catalogEntry({ object_key: `${KEY}.zmbc`, thumbnail: `${KEY}-thumbgrid.avif` })]);

  // Range-aware .zmbc, same-origin (only the thumbnail lives on the media
  // host here — cross-origin Range mocking is not what this spec guards).
  await page.route((u) => u.origin === SPA && u.pathname.endsWith(".zmbc"), async (route: Route) => {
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
