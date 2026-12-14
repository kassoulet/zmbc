/**
 * Browser E2E: the browse card follows the GOP picked in the studio.
 *
 * The card's cell comes from the manifest `thumbnailGop` (`browse.ts`
 * `thumbnailSelection` → `defaultCell`), which is what the studio writes on
 * save. This drives the whole loop in one browser session — browse → studio →
 * pick a cell → select → save → browse again — and asserts the card's
 * background-position moves to the picked cell's column.
 *
 * The at-rest poster (`<stem>.thumb.avif`) is also served as 404 here, so the
 * assertion exercises the sheet path (the app's own mapping) even while the
 * card paints its first frame.
 *
 * Run with: npx playwright test tests/e2e-browse-thumbnail-follows-pick.spec.ts
 */

import { test, expect, type Page, type Route } from "@playwright/test";
import { readFileSync } from "fs";
import { resolve } from "path";
import { fileURLToPath } from "url";

const __dirname = fileURLToPath(new URL(".", import.meta.url));

const ZMBC = readFileSync(resolve(__dirname, "fixtures", "far_seek_8gops.zmbc"));
const KEY = "lowres-stream/u/x/demo.zmbc";
const GOP_COUNT = 8;

/** 1×1 PNG stand-in for the sheet: geometry comes from `gopCount`, not pixels. */
const GRID_PNG = Buffer.from(
  "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==",
  "base64",
);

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

/** Routes for the whole loop. The catalog is stateful: a PATCH is folded into
 *  the row the next listing returns, as the Worker does. */
async function setup(page: Page): Promise<{ patches: Record<string, unknown>[]; row: Record<string, unknown> }> {
  const row = entry();
  const patches: Record<string, unknown>[] = [];

  await page.addInitScript(() => {
    (window as any).ZMBC_API_BASE_URL = location.origin;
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
    for (const field of ["thumbnail_gop", "thumbnail_keyframe"]) {
      if (body[field] !== undefined) row[field] = Number(body[field]);
    }
    row.catalog_version = Number(row.catalog_version ?? 1) + 1;
    await route.fulfill({ status: 200, contentType: "application/json", body: '{"ok":true}' });
  });
  await page.route((u) => u.pathname === "/api/admin/thumbgrid/regenerate", (route: Route) =>
    route.fulfill({ status: 200, contentType: "application/json", body: '{"ok":true}' }),
  );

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
  // No at-rest poster: the card then paints the sheet's default cell, which is
  // the app's own mapping (the poster is rendered server-side by the catalog poller).
  await page.route((u) => u.pathname.endsWith(".thumb.avif"), (route: Route) =>
    route.fulfill({ status: 404, body: "" }),
  );
  await page.route("**/*.meta.json", (route: Route) => route.fulfill({ status: 404, body: "{}" }));
  await page.route("**/api.pouet.net/**", (route: Route) =>
    route.fulfill({ status: 200, contentType: "application/json", body: '{"success":false,"results":[]}' }),
  );

  return { patches, row };
}

const cellPosition = (page: Page) =>
  page.locator(".card-thumb").first().evaluate((el) => (el as HTMLElement).style.backgroundPosition);

test("the browse card moves to the GOP picked in the studio", async ({ page }) => {
  const { patches } = await setup(page);

  // 1 — Before any pick: the card shows the first cell.
  await page.goto("/");
  await expect(page.locator(".card-thumb").first()).toBeVisible({ timeout: 20_000 });
  await expect.poll(() => cellPosition(page), { timeout: 15_000 }).toContain("0%");

  // 2 — Pick the 6th cell (GOP 5) in the studio and save it.
  await page.goto(`/studio?url=${encodeURIComponent(`/${KEY}`)}`);
  await expect(page.locator("#studio-status")).toContainText("Ready", { timeout: 30_000 });
  const box = (await page.locator(".studio-thumb-grid-wrap").boundingBox())!;
  await page.mouse.click(box.x + box.width * (5.5 / 8), box.y + box.height / 2);
  await expect(page.locator("#studio-thumb-gop-label")).toHaveText(`GOP 6 / ${GOP_COUNT}`);
  await page.locator("#studio-thumb-select-btn").click();
  await page.locator("#studio-save-btn").click();
  await expect(page.locator("#studio-save-status")).toContainText("saved", { timeout: 10_000 });
  expect(patches[0].thumbnail_gop).toBe(5);

  // 3 — Back on browse, the card's default cell is the one that was picked:
  //     column 5 of 8 → 5/7 ≈ 71.4286% horizontally, first row.
  await page.goto("/");
  await expect(page.locator(".card-thumb").first()).toBeVisible({ timeout: 20_000 });
  await expect.poll(() => cellPosition(page), { timeout: 15_000 }).toContain("71.42");
});
