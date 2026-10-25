/**
 * Browser E2E: controls and views that need a sign-in are gated until the
 * user is signed in. auth.ts mirrors the session onto `<html data-signed-in>`;
 * `.requires-auth` is hidden by CSS without it, and `#/upload` asks for the
 * sign-in before it renders the portal (the Worker refuses an unauthenticated
 * presign, so letting a guest drop a file only wastes the transcode).
 */
import { test, expect } from "@playwright/test";
import { MOCK_USER, catalogEntry, mockCatalog, useSameOriginApi } from "./e2e-helpers";

test("edit controls are hidden signed out, shown signed in, hidden after logout", async ({
  page,
}) => {
  await useSameOriginApi(page);
  await mockCatalog(page, [catalogEntry()]);

  await page.goto("/");
  await expect(page.locator(".card").first()).toBeVisible({ timeout: 30_000 });

  // Signed out.
  await expect(page.locator("html")).not.toHaveAttribute("data-signed-in", /.*/);
  await expect(page.locator(".card-edit")).toBeHidden();

  // Signed in (dev mock session).
  await page.evaluate((u) => sessionStorage.setItem("zmbc-mock-user", JSON.stringify(u)), MOCK_USER);
  await page.reload();
  await expect(page.locator(".card").first()).toBeVisible({ timeout: 30_000 });
  await expect(page.locator("html")).toHaveAttribute("data-signed-in", "");
  await expect(page.locator(".card-edit")).toBeVisible();

  // Logged out again.
  await page.evaluate(() => sessionStorage.removeItem("zmbc-mock-user"));
  await page.reload();
  await expect(page.locator(".card").first()).toBeVisible({ timeout: 30_000 });
  await expect(page.locator(".card-edit")).toBeHidden();
});

test("the upload portal asks for a sign-in before it renders", async ({ page }) => {
  await useSameOriginApi(page);
  await mockCatalog(page, [catalogEntry()]);
  // Signed out: no session to return.
  await page.route(
    (u) => u.pathname === "/api/auth/me",
    (route) => route.fulfill({ status: 401, contentType: "application/json", body: '{"error":"not signed in"}' }),
  );

  await page.goto("/upload");
  // The gate, and no drop zone behind it — a guest cannot pick a file and
  // spend the encode before the Worker refuses the presign.
  await expect(page.locator("#auth-gate-signin-btn")).toBeVisible({ timeout: 30_000 });
  await expect(page.locator("#upload-drop-zone")).toHaveCount(0);
  await expect(page.locator("#upload-start-btn")).toHaveCount(0);

  // "Back" leaves the empty portal behind and returns to browsing (the
  // catalog serialises its filters into the query, so assert the path).
  await page.locator("#auth-gate-skip-btn").click();
  await expect(page).not.toHaveURL(/\/upload/);
  await expect(page.locator(".card").first()).toBeVisible({ timeout: 30_000 });

  // With a session the same URL renders the portal.
  await page.evaluate((u) => sessionStorage.setItem("zmbc-mock-user", JSON.stringify(u)), MOCK_USER);
  await page.goto("/upload");
  await expect(page.locator("#upload-drop-zone")).toBeVisible({ timeout: 30_000 });
});
