/**
 * Browser E2E: a catalog load that fails AFTER the user left the browse view
 * must not paint the "Catalog offline" page over the new view.
 */
import { test, expect } from "@playwright/test";
import { useSameOriginApi } from "./e2e-helpers";

test("late catalog failure does not overwrite the view navigated to", async ({ page }) => {
  // Without this the SPA reads the static manifest through the Vite dev
  // proxy (a live RustFS backend) instead of the mocked `/api/catalog`.
  await useSameOriginApi(page);
  let failCatalog!: () => void;
  const failed = new Promise<void>((r) => (failCatalog = r));
  await page.route(
    (u) => u.pathname === "/api/catalog",
    async (route) => {
      // Hold the response until the test has navigated away, then fail it.
      await failed;
      await route.fulfill({ status: 500, body: "boom" });
    },
  );

  await page.goto("/");
  await expect(page.locator(".browse-grid .loading")).toBeVisible();

  // Client-side navigation away from browse (router listens to popstate).
  await page.evaluate(() => {
    history.pushState({}, "", "/about");
    window.dispatchEvent(new PopStateEvent("popstate"));
  });
  await expect(page).toHaveURL(/\/about$/);
  // The lazy About view must be on screen BEFORE the failure lands, or it
  // would re-render over the offline page and hide the bug.
  await expect(page.getByText("What is ZMBC?")).toBeVisible({ timeout: 30_000 });

  // Now let the catalog request fail and give its .catch time to run.
  failCatalog();
  await page.waitForTimeout(1000);

  await expect(page.getByText("Catalog offline")).toHaveCount(0);
});
