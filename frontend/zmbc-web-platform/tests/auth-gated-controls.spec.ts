/**
 * Browser E2E: controls that need a sign-in (edit-metadata pencil on cards,
 * Studio/Upload links) are hidden until the user is signed in. auth.ts
 * mirrors the session onto `<html data-signed-in>`; `.requires-auth` is
 * hidden by CSS without it.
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
