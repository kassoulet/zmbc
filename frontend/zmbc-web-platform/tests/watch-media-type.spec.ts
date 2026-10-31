/**
 * The watch page mounts its player from the catalog's `media_type`, not from
 * the URL's extension.
 *
 * That is what makes a video's watch URL survive a recompression: the
 * rendition can be replaced with a different container (a `.zmbc` recompressed
 * to an AV1 `.mkv`) under the same video id, so the object key — and therefore
 * its suffix — is allowed to change. `#/watch?id=` and `#/watch?v=` are the
 * links that stay put, and both now carry the container with the URL.
 *
 * Every URL here is deliberately extension-less, which the suffix check could
 * never resolve; the media type alone decides. A bare media URL with no
 * catalog row still falls back to its `.mkv` suffix (covered by
 * `av1-player.spec.ts`'s direct-URL path).
 */

import { test, expect } from "@playwright/test";
import { useSameOriginApi } from "./e2e-helpers";

test.use({ bypassCSP: true });

const SHORT_ID = "q7Xk2p9a";
const VIDEO_ID = "zilog-a1b2";

/** A Worker catalog row (bucket-relative `object_key`, extension-less). */
function catalogEntry(over: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    id: VIDEO_ID,
    object_key: "lowres-stream/u/user_x/zilog-8f2a",
    status: "done",
    size: 1000,
    moderated: false,
    catalog_version: 1,
    title: "Zilog",
    featured: false,
    visibility: "public",
    media_type: "zmbc",
    ...over,
  };
}

/** The AV1 view's transport buttons; the `.zmbc` one uses `#play`. */
const AV1_ONLY = "#btn-play";
const ZMBC_ONLY = "#play";

test("a `?v=` link plays the AV1 view when the catalog says av1_mkv", async ({ page }) => {
  await useSameOriginApi(page);
  await page.route("**/api/resolve**", (route) =>
    route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify({
        key: "lowres-stream/u/user_x/zilog-8f2a",
        url: "https://media.example/u/user_x/zilog-8f2a",
        media_type: "av1_mkv",
      }),
    }),
  );
  await page.route("https://media.example/**", (route) => route.abort("failed"));

  await page.goto(`/watch?v=${SHORT_ID}`);

  await expect(page.locator(AV1_ONLY)).toBeVisible({ timeout: 15_000 });
  await expect(page.locator(ZMBC_ONLY)).toHaveCount(0);
});

test("a `?v=` link plays the .zmbc view when the catalog says zmbc", async ({ page }) => {
  await useSameOriginApi(page);
  await page.route("**/api/resolve**", (route) =>
    route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify({
        key: "lowres-stream/u/user_x/zilog-8f2a",
        url: "https://media.example/u/user_x/zilog-8f2a",
        media_type: "zmbc",
      }),
    }),
  );
  await page.route("https://media.example/**", (route) => route.abort("failed"));

  await page.goto(`/watch?v=${SHORT_ID}`);

  await expect(page.locator(ZMBC_ONLY)).toBeVisible({ timeout: 15_000 });
  await expect(page.locator(AV1_ONLY)).toHaveCount(0);
});

test("`?id=` resolves the video's current rendition and plays its type", async ({ page }) => {
  await useSameOriginApi(page);
  await page.route("**/api/catalog**", (route) =>
    route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify({
        entries: [catalogEntry({ media_type: "av1_mkv" })],
        total: 1,
        limit: 1,
        offset: 0,
        catalog_version: 1,
      }),
    }),
  );
  // The stable id is resolved through the catalog; the short-id endpoint is
  // not part of this link.
  let resolveCalls = 0;
  await page.route("**/api/resolve**", (route) => {
    resolveCalls++;
    return route.fulfill({ status: 500, body: "" });
  });
  await page.route("https://media.example/**", (route) => route.abort("failed"));

  await page.goto(`/watch?id=${VIDEO_ID}`);

  await expect(page.locator(AV1_ONLY)).toBeVisible({ timeout: 15_000 });
  await expect(page.locator(ZMBC_ONLY)).toHaveCount(0);
  expect(resolveCalls).toBe(0);
});

test("`?id=` says so when the catalog has no such video", async ({ page }) => {
  await useSameOriginApi(page);
  await page.route("**/api/catalog**", (route) =>
    route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify({ entries: [], total: 0, limit: 1, offset: 0, catalog_version: 1 }),
    }),
  );

  await page.goto(`/watch?id=gone-0000`);

  await expect(page.locator(".studio-status.error")).toContainText("Video not found: gone-0000", {
    timeout: 15_000,
  });
});
