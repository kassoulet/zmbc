/**
 * Browser E2E: a thumbnail picked in the studio survives a reload.
 *
 * The operator's report was "selecting a GOP does nothing": the studio sent
 * `thumbnail_gop` on save, the PATCH answered 200, and the page came back with
 * the previous thumbnail. This spec drives the whole visible loop —
 *
 *   1. click a cell in the 8-GOP grid strip
 *   2. "Select current GOP as thumbnail"
 *   3. "Update" (PATCH)
 *   4. reload
 *
 * — and asserts the reloaded page shows the GOP that was picked. The catalog
 * route here is stateful: the PATCH body is folded into the entry, so a studio
 * that stopped sending `thumbnail_gop` (or read it from somewhere else) fails
 * the last assertions instead of passing on a canned response.
 *
 * Run with: npx playwright test tests/e2e-studio-gop-save-reload.spec.ts
 */

import { test, expect, type Page, type Route } from "@playwright/test";
import { readFileSync } from "fs";
import { resolve } from "path";
import { fileURLToPath } from "url";

const __dirname = fileURLToPath(new URL(".", import.meta.url));

/** 8 GOPs, so the strip has real cells to pick from. */
const ZMBC = readFileSync(resolve(__dirname, "fixtures", "far_seek_8gops.zmbc"));
const KEY = "lowres-stream/u/x/demo.zmbc";
const GOP_COUNT = 8;

/** A 1×1 PNG stand-in for the AVIF sheet: the strip's geometry comes from
 *  `gopCount` (8 columns × N rows of 160×120 cells), not from the image. */
const GRID_PNG = Buffer.from(
  "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==",
  "base64",
);

/** The catalog row the Worker would hold for this video. */
function entry(): Record<string, unknown> {
  return {
    id: "demo-7f3a",
    object_key: KEY,
    status: "done",
    media_type: "zmbc",
    size: ZMBC.length,
    moderated: false,
    catalog_version: 1,
    title: "Demo",
    featured: false,
    visibility: "public",
    frame_count: 240,
    gop_count: GOP_COUNT,
    thumbnail: "lowres-stream/u/x/demo-thumbgrid.avif",
  };
}

/** Serve the fixture with Range support, the grid, and a **stateful** catalog:
 *  a PATCH folds its body into the row the next GET returns. */
async function setup(page: Page): Promise<{
  patches: Record<string, unknown>[];
  row: Record<string, unknown>;
  regenerations: string[];
}> {
  const row = entry();
  const patches: Record<string, unknown>[] = [];
  const regenerations: string[] = [];

  // The browse card's at-rest poster is rendered server-side per thumbnail, so
  // a changed pick has to queue a re-render; the studio must ask for one.
  await page.route((u) => u.pathname === "/api/admin/thumbgrid/regenerate", async (route: Route) => {
    if (route.request().method() !== "POST") return route.fallback();
    const body = route.request().postDataJSON() as Record<string, unknown>;
    regenerations.push(String(body?.key ?? ""));
    await route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify({ ok: true, message: "Thumbgrid regeneration queued" }),
    });
  });

  await page.addInitScript(() => {
    (window as any).ZMBC_API_BASE_URL = location.origin;
    // Mock auth is dev-only (VITE_MOCK_AUTH): the studio requires a session.
    sessionStorage.setItem(
      "zmbc-mock-user",
      JSON.stringify({
        id: "user_editor_1",
        name: "Editor User",
        username: "editor",
        email: "editor@zmbc.test",
        avatar: "✏️",
      }),
    );
  });

  await page.route((u) => u.pathname === "/api/catalog", (route: Route) =>
    route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify({
        entries: [row],
        total: 1,
        limit: 200,
        offset: 0,
        catalog_version: Number(row.catalog_version ?? 1),
      }),
    }),
  );
  await page.route((u) => u.pathname.startsWith("/api/catalog/"), async (route: Route) => {
    if (route.request().method() !== "PATCH") return route.fallback();
    const body = route.request().postDataJSON() as Record<string, unknown>;
    patches.push(body);
    // Exactly what the Worker does with the fields this spec cares about.
    for (const field of ["thumbnail_gop", "thumbnail_keyframe"]) {
      if (body[field] !== undefined) row[field] = Number(body[field]);
    }
    row.catalog_version = Number(row.catalog_version ?? 1) + 1;
    await route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify({ ok: true }) });
  });

  await page.route((u) => !u.pathname.startsWith("/api/") && u.pathname.endsWith(".zmbc"), async (route: Route) => {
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
  await page.route((u) => u.pathname.endsWith("-thumbgrid.avif"), (route: Route) =>
    route.fulfill({ status: 200, contentType: "image/avif", body: GRID_PNG }),
  );
  await page.route("**/*.meta.json", (route: Route) => route.fulfill({ status: 404, body: "{}" }));
  await page.route("**/api.pouet.net/**", (route: Route) =>
    route.fulfill({ status: 200, contentType: "application/json", body: '{"success":false,"results":[]}' }),
  );

  return { patches, row, regenerations };
}

/** Open the studio and wait for it to be usable. */
async function openStudio(page: Page): Promise<void> {
  await page.goto("/");
  await page.goto(`/studio?url=${encodeURIComponent(`/${KEY}`)}`);
  await expect(page.locator("#studio-status")).toContainText("Ready", { timeout: 30_000 });
  await expect(page.locator(".studio-thumb-grid-wrap")).toBeVisible({ timeout: 20_000 });
}

/** The preview cell's crop for a GOP in an 8-column, single-row sheet. */
const COLUMN_POSITION = (cell: number) => `${(cell / (GOP_COUNT - 1)) * 100}% 0%`;

test("a GOP picked in the studio survives a reload", async ({ page }) => {
  const { patches, row, regenerations } = await setup(page);
  await openStudio(page);

  // Pick the 6th cell (GOP 5) by clicking it, not via the arrows.
  const box = (await page.locator(".studio-thumb-grid-wrap").boundingBox())!;
  await page.mouse.click(box.x + box.width * (5.5 / 8), box.y + box.height / 2);
  await expect(page.locator("#studio-thumb-gop-label")).toHaveText(`GOP 6 / ${GOP_COUNT}`);

  await page.locator("#studio-thumb-select-btn").click();
  await expect(page.locator(".thumbnail-current-badge")).toHaveText("Selected: GOP #5");

  await page.locator("#studio-save-btn").click();
  await expect(page.locator("#studio-save-status")).toContainText("saved", { timeout: 10_000 });

  // The save carried the pick, with the keyframe older consumers read.
  expect(patches).toHaveLength(1);
  expect(patches[0].thumbnail_gop).toBe(5);
  expect(patches[0].thumbnail_keyframe).toBeGreaterThanOrEqual(0);
  expect(row.thumbnail_gop).toBe(5);

  // The card's at-rest poster follows the pick only if the server re-renders
  // it, so the save queues that for this video.
  expect(regenerations).toEqual([KEY]);
  await expect(page.locator("#studio-save-status")).toContainText("re-rendering");

  // Reload: the studio prefills from GET /api/catalog?key=…, so it must come
  // back on the same GOP — the symptom this pins was landing on GOP 1 again.
  await page.reload();
  await expect(page.locator("#studio-status")).toContainText("Ready", { timeout: 30_000 });
  await expect(page.locator("#studio-thumb-gop-label")).toHaveText(`GOP 6 / ${GOP_COUNT}`);
  await expect(page.locator(".thumbnail-current-badge")).toHaveText("Selected: GOP #5");
  await expect
    .poll(async () =>
      page.locator("#studio-thumb-cell").evaluate((el) => (el as HTMLElement).style.backgroundPosition),
    )
    .toContain("71.42");
  expect(COLUMN_POSITION(5)).toContain("71.42");
});
