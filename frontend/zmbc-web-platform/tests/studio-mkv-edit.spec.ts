/**
 * Browser E2E: the studio opens an AV1 `.mkv` rendition.
 *
 * The studio is built on the `.zmbc` wasm decoder, so a catalogued `av1_mkv`
 * entry used to be refused outright ("only edits videos hosted on this site").
 * Its header now comes from the container's own `Info`/`Tracks` — one 256 KiB
 * range read — and its GOP count from the catalog row. This drives that path
 * against the real rendition fixture, with the catalog, the admin check and
 * the media intercepted, and pins the operator-only rows staying hidden for a
 * non-admin.
 */
import { test, expect, type Route } from "@playwright/test";
import { readFileSync } from "fs";
import { resolve } from "path";
import { fileURLToPath } from "url";
import { MOCK_USER, catalogEntry, mockCatalog, useSameOriginApi } from "./e2e-helpers";

const __dirname = fileURLToPath(new URL(".", import.meta.url));
/** The rendition fixtures live in the shared player package, not in this one. */
const MKV = readFileSync(resolve(__dirname, "../../../testdata/av1/av1-opus-indexed.mkv"));

const KEY = "lowres-stream/u/x/demo.mkv";

test("studio opens an AV1 .mkv rendition and reads its header", async ({ page }) => {
  await useSameOriginApi(page);
  await mockCatalog(page, [
    catalogEntry({
      object_key: KEY,
      title: "Xtal 004",
      media_type: "av1_mkv",
      // An MKV has no ZIDX to count these from: the studio takes them off the
      // catalog row, which is what the thumbnail picker needs.
      gop_count: 3,
      frame_count: 30,
    }),
  ]);
  // Not an admin: the encoding-parameter rows are operator detail.
  await page.route(
    (u) => u.pathname === "/api/admin/check",
    (route) => route.fulfill({ status: 403, contentType: "application/json", body: "{}" }),
  );

  // A range-aware MKV, the way the media host answers (the studio's header
  // read refuses a whole-file 200).
  await page.route((u) => u.pathname.endsWith(".mkv"), async (route: Route) => {
    const range = route.request().headers()["range"]?.match(/bytes=(\d+)-(\d*)/);
    const start = range ? parseInt(range[1], 10) : 0;
    const end =
      range && range[2] ? Math.min(parseInt(range[2], 10), MKV.length - 1) : MKV.length - 1;
    const slice = MKV.subarray(start, end + 1);
    await route.fulfill({
      status: range ? 206 : 200,
      headers: {
        "Accept-Ranges": "bytes",
        "Content-Range": `bytes ${start}-${end}/${MKV.length}`,
        "Content-Type": "video/x-matroska",
      },
      body: slice,
    });
  });
  // This rendition has neither sidecar nor grid, like the catalogued one.
  await page.route("**/*.meta.json", (route) => route.fulfill({ status: 404, body: "{}" }));
  await page.route("**/*-thumbgrid.avif", (route) => route.fulfill({ status: 404, body: "" }));

  await page.goto("/");
  await page.evaluate((u) => sessionStorage.setItem("zmbc-mock-user", JSON.stringify(u)), MOCK_USER);
  await page.goto(`/studio?url=${encodeURIComponent(`/${KEY}`)}`);

  // The gate opens it: no refusal card, and the page reaches Ready.
  await expect(page.locator("#studio-status")).toContainText("Ready", { timeout: 30_000 });
  await expect(page.locator(".studio-status.error")).toHaveCount(0);

  // Header read from the container itself. The fixture is 320×240; its rate
  // is rational from `DefaultDuration`, so assert the shape, not the digits.
  await expect(page.locator("#info-resolution")).toHaveText("320 × 240");
  await expect(page.locator("#info-framerate")).toHaveText(/^\d+\/\d+ \([0-9.]+ Hz\)$/);
  await expect(page.locator("#info-audio")).not.toHaveText("Unknown");
  // Frames and GOPs come from the catalog row (no ZIDX in a Matroska file).
  await expect(page.locator("#info-frames")).toHaveText("30");
  await expect(page.locator("#studio-thumb-gop-label")).toHaveText("GOP 1 / 3");

  // Operator-only rows stay hidden for a non-admin, even on a rendition.
  await expect(page.locator("#info-pixel-format")).toBeHidden();
  await expect(page.locator("#info-compression")).toBeHidden();
});
