/**
 * E2E: forced transcode settings hide the settings UI on `#/encode`.
 *
 * Operators can force transcode settings via `ZMBC_TRANSCODE_FORCED` (a JSON
 * blob: `{"compression":"zstd","zstdLevel":19,"gopSize":256}`), set either at
 * build time or at runtime as `window.ZMBC_TRANSCODE_FORCED` before the app
 * loads. When ANY forced field is present, `encode.ts` hides the transcode
 * settings options (`.encode-settings-options`) and shows a locked note
 * (`.encode-settings-locked-note`) describing the effective settings.
 *
 * This spec:
 *   - injects `window.ZMBC_TRANSCODE_FORCED` via `addInitScript` so it is
 *     present BEFORE the app bundle runs (the serve-time `config.js` path);
 *   - drops a valid synthetic ZMBV AVI so the settings panel becomes visible
 *     (it only renders after a valid file is probed);
 *   - asserts the options are hidden and the locked note describes the forced
 *     settings, while the Encode button itself remains usable;
 *   - a control test asserts the options ARE shown when nothing is forced.
 *
 * Requires the Vite dev server (Playwright's `webServer` starts it). Run:
 *   npx playwright test tests/encode-forced-settings.spec.ts
 */

import { test, expect } from "@playwright/test";
import { buildMinimalAvi } from "./_avi-fixtures";

/** Synthetic minimal ZMBV AVI, built at spec-load time (no disk fixture). */
const AVI_BUFFER = Buffer.from(buildMinimalAvi());

/** The forced config used in the locked-note text assertions. */
const FORCED_TEXT =
  "Settings locked by the operator: Zstd · level 19 · 256 frames · FLAC level 5";

test.describe("encode page — forced transcode settings", () => {
  test("hides the transcode options when ZMBC_TRANSCODE_FORCED is set before load", async ({
    page,
  }) => {
    test.setTimeout(120_000);

    // Inject the forced config BEFORE any page script runs — this is the
    // runtime config.js / inline <script> path documented in DOWNSTREAM §2.2.
    await page.addInitScript(() => {
      (window as any).ZMBC_TRANSCODE_FORCED = {
        compression: "zstd",
        zstdLevel: 19,
        gopSize: 256,
      };
    });

    await page.goto("/#/encode");
    await page.waitForLoadState("networkidle");

    // Wait for the encoder WASM to be ready (status set after init()).
    await expect(page.locator("#encode-status")).toContainText(
      "Drop an AVI file to begin",
      { timeout: 30_000 },
    );

    // Drop a valid ZMBV AVI — the settings panel only appears once the file
    // probes as a valid ZMBV stream.
    await page.locator("#file-input").setInputFiles({
      name: "minimal.avi",
      mimeType: "video/x-msvideo",
      buffer: AVI_BUFFER,
    });

    // The settings panel becomes visible once the file is valid.
    await expect(page.locator("#settings-panel")).toBeVisible({ timeout: 20_000 });

    // 1. The transcode OPTIONS are hidden (forced settings present).
    await expect(page.locator(".encode-settings-options")).toBeHidden();

    // 2. A locked note describes what will actually be used.
    const note = page.locator(".encode-settings-locked-note");
    await expect(note).toBeVisible();
    await expect(note).toHaveText(FORCED_TEXT);

    // 3. The Encode button itself stays usable — only the options are hidden.
    await expect(page.locator("#encode-btn")).toBeEnabled();
  });

  test("shows the transcode options when nothing is forced", async ({ page }) => {
    test.setTimeout(120_000);

    // No forced config — the control case must keep the options visible.
    await page.goto("/#/encode");
    await page.waitForLoadState("networkidle");

    await expect(page.locator("#encode-status")).toContainText(
      "Drop an AVI file to begin",
      { timeout: 30_000 },
    );

    await page.locator("#file-input").setInputFiles({
      name: "minimal.avi",
      mimeType: "video/x-msvideo",
      buffer: AVI_BUFFER,
    });

    await expect(page.locator("#settings-panel")).toBeVisible({ timeout: 20_000 });

    // Options are visible and no locked note is shown.
    await expect(page.locator(".encode-settings-options")).toBeVisible();
    await expect(page.locator(".encode-settings-locked-note")).toBeHidden();
  });
});
