/**
 * Playwright E2E regression coverage for behaviors fixed by the
 * OPUS-REVIEW web player audit (commit `870ed9a`).
 *
 * Covered regressions:
 *   1. **Pause stops audio (finding 3)** — the watch player's primary pause
 *      path (Play/Pause button) must suspend the AudioContext, so a paused
 *      video doesn't keep playing out up to a full GOP of audio. Resuming
 *      must return the context to "running".
 *   2. **Filter-chip removal with HTML-special characters (finding 6)** —
 *      removing a browse filter chip whose value contains `&` / `'` must
 *      uncheck the corresponding dropdown checkbox. Previously the removal
 *      selector HTML-escaped the value, so it never matched the (raw) DOM
 *      attribute and the checkbox stayed checked — the dropdown and chip
 *      row silently desynced.
 *   3. **WebGL context disposal across watch visits (finding 2)** — without
 *      `Renderer.dispose()`, every watch visit leaked a live WebGL context
 *      until the browser force-lost the oldest (Chrome caps ~16). Navigating
 *      between watch URLs must release the previous context via
 *      `WEBGL_lose_context` and only the current one may remain live.
 *
 * Requires the Vite dev server (Playwright's `webServer` config starts it)
 * and the pre-built decoder WASM package. Run with:
 *   npx playwright test tests/audit-fixes.spec.ts
 */

import { test, expect } from "@playwright/test";
import { readFileSync } from "fs";
import { resolve } from "path";
import { fileURLToPath } from "url";
import { fixHeaderCrc } from "./e2e-helpers";

const __dirname = fileURLToPath(new URL(".", import.meta.url));

/** Path to the no-audio .zmbc fixture (3-frame pal8 GOP). */
const TEST_ZMBC = resolve(__dirname, "fixtures", "gop_3frames.zmbc");

/** Path to the .zmbc fixture with FLAC audio (16×16 pal8, 30 frames, mono 48 kHz). */
const TEST_ZMBC_AUDIO = resolve(__dirname, "fixtures", "tiny_audio.zmbc");

/** Read the fixtures for route interception. */
const ZMBC_BODY = readFileSync(TEST_ZMBC);
const ZMBC_AUDIO_BODY = readFileSync(TEST_ZMBC_AUDIO);

/**
 * Audio-fixture bytes with the header framerate patched from 60/1 to 6/1.
 * `tiny_audio.zmbc` is 30 frames, so at its real 60 fps it plays dry in
 * ~0.5 s and the end-of-video path auto-pauses (which also suspends the
 * AudioContext) — that makes the running/suspended assertions racy. At
 * 6 fps the same 30 frames give a ~5 s deterministic runway. Only
 * AudioContext *state* is asserted, never A/V sync, so the FLAC payload's
 * original timebase is irrelevant.
 *
 * Chunked layout (see decoder.ts `parseHeader`): 12-byte ZMBC chunk header,
 * then the 32-byte flat header minus magic. framerate_num is an LE u32 at
 * content offset 15 → file offset 27; framerate_den at content offset 19 →
 * file offset 31.
 */
const ZMBC_AUDIO_BODY_SLOW = (() => {
  const buf = Buffer.from(ZMBC_AUDIO_BODY);
  // Guard the chunked layout the offsets below depend on: if the fixture is
  // ever regenerated as flat format (36-byte header), patching offset 27
  // would silently corrupt frame_count instead of framerate_num and the
  // test would validate nothing. Fail loudly instead.
  if (buf.toString("ascii", 0, 4) !== "ZMBC" || buf.readUInt32LE(4) !== 32) {
    throw new Error(
      "tiny_audio.zmbc is not chunked-format ZMBC — header-patch offsets are wrong",
    );
  }
  buf.writeUInt32LE(6, 27);
  buf.writeUInt32LE(1, 31);
  // The player verifies the header chunk CRC — keep it valid after the patch.
  return fixHeaderCrc(buf);
})();

// The audio pause/resume test needs the AudioContext to actually run in
// headless Chromium (the context is created lazily, outside the click
// handler's user-gesture window). Playwright requires `test.use` with
// launchOptions at file top level — the flag is harmless for the other
// tests in this file.
test.use({
  launchOptions: { args: ["--autoplay-policy=no-user-gesture-required"] },
});

// ── Shared helper ─────────────────────────────────────────────────────

/**
 * Set up route interception for `.zmbc` files that properly handles HTTP
 * range requests (206 + Content-Range), so the streaming decoder path is
 * exercised end-to-end. Same pattern as memory-regression.spec.ts.
 */
async function serveZmbcWithRangeSupport(
  page: import("@playwright/test").Page,
  body: Buffer,
): Promise<void> {
  await page.route("**/*.zmbc", async (route) => {
    const req = route.request();
    const rangeHeader = req.headers()["range"];
    if (rangeHeader) {
      const match = rangeHeader.match(/bytes=(\d+)-(\d*)/);
      if (match) {
        const start = parseInt(match[1], 10);
        const end = match[2] ? parseInt(match[2], 10) : body.length - 1;
        const slice = body.subarray(start, end + 1);
        await route.fulfill({
          status: 206,
          contentType: "application/octet-stream",
          headers: {
            "Content-Range": `bytes ${start}-${end}/${body.length}`,
            "Content-Length": String(slice.length),
            "Accept-Ranges": "bytes",
          },
          body: slice,
        });
        return;
      }
    }
    await route.fulfill({
      status: 200,
      contentType: "application/octet-stream",
      body,
    });
  });
}

/** Wait for the watch page to finish loading a fixture. */
async function waitForWatchLoaded(
  page: import("@playwright/test").Page,
): Promise<void> {
  await page.waitForLoadState("networkidle");
  // The status bar is gone (replaced by an on-error popup); the watch
  // container's `data-state` is the readiness signal instead.
  await expect(page.locator("#app.watch")).toHaveAttribute("data-state", "streaming", {
    timeout: 20_000,
  });
  await expect(page.locator("#info")).toBeVisible({ timeout: 10_000 });
}

// ══════════════════════════════════════════════════════════════════════
//  1 — Pause stops audio (OPUS-REVIEW finding 3)
// ══════════════════════════════════════════════════════════════════════

test.describe("watch page — audio pause/resume (OPUS-REVIEW finding 3)", () => {
  test("pausing suspends the AudioContext; resuming restores it", async ({
    page,
  }) => {
    test.setTimeout(60_000);

    await serveZmbcWithRangeSupport(page, ZMBC_AUDIO_BODY_SLOW);
    await page.goto("/#/watch?url=/fixtures/tiny_audio.zmbc");
    await waitForWatchLoaded(page);

    // The details overlay exposes live AudioPlayer state in the "Audio ctx"
    // row — refreshed on every frame while open, and re-read on (re)open.
    // It is toggled with F1: the ℹ️ button sits directly under the open
    // overlay (fixed, top-right), so clicking it would be intercepted.
    const audioCtxValue = page
      .locator(".details-row", { hasText: "Audio ctx" })
      .locator(".details-value");

    // ── Start playback: AudioContext is created lazily on first play(). ──
    await page.keyboard.press("F1"); // open overlay (shows ctx null pre-play)
    await page.locator("#play").click();
    await expect(page.locator("#play")).toContainText("⏸ Pause");
    await expect(audioCtxValue).toContainText("running", { timeout: 15_000 });

    // ── Pause via the primary path (Play/Pause button): must suspend. ──
    await page.keyboard.press("F1"); // close overlay so it can't cover the button
    await page.locator("#play").click();
    await expect(page.locator("#play")).toContainText("▶ Play");

    await page.keyboard.press("F1"); // reopen → fresh state read
    await expect(audioCtxValue).toContainText("suspended", { timeout: 15_000 });

    // ── Resume: the context must come back to running. ──
    await page.keyboard.press("F1");
    await page.locator("#play").click();
    await expect(page.locator("#play")).toContainText("⏸ Pause");

    await page.keyboard.press("F1");
    await expect(audioCtxValue).toContainText("running", { timeout: 15_000 });

    // ── Pause once more: the cycle must repeat. ──
    await page.keyboard.press("F1");
    await page.locator("#play").click();
    await expect(page.locator("#play")).toContainText("▶ Play");

    await page.keyboard.press("F1");
    await expect(audioCtxValue).toContainText("suspended", { timeout: 15_000 });
  });
});

// ══════════════════════════════════════════════════════════════════════
//  2 — Filter-chip removal with HTML-special characters (finding 6)
// ══════════════════════════════════════════════════════════════════════

test.describe("browse page — filter chip removal (OPUS-REVIEW finding 6)", () => {
  test("removing a chip whose value contains & or ' unchecks its checkbox", async ({
    page,
  }) => {
    test.setTimeout(60_000);

    // Values containing HTML-special characters (the finding 6 trigger).
    // `thumbnail` is set so no WASM decoder is spun up for card previews.
    await page.route("**/manifest.json", async (route) => {
      await route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify({
          version: 1,
          entries: [
            {
              url: "a.zmbc",
              title: "A",
              platform: "D&B",
              thumbnail: "/thumbs/a.png",
            },
            {
              url: "b.zmbc",
              title: "B",
              platform: "O'Reilly",
              thumbnail: "/thumbs/b.png",
            },
          ],
        }),
      });
    });

    await page.goto("/#/");
    await page.waitForLoadState("networkidle");
    await expect(page.locator(".card").first()).toBeVisible({ timeout: 10_000 });

    // Open the platform dropdown and check both special-character values.
    await page.locator("#filter-platform .filter-dropdown-toggle").click();
    const menu = page.locator("#filter-platform-menu");
    await expect(menu).toBeVisible();

    const cbAmp = menu.locator(`input[value="D&B"]`);
    const cbQuote = menu.locator(`input[value="O'Reilly"]`);
    await cbAmp.check();
    await cbQuote.check();

    // Both filter chips appear in the active-filter row (they render on the
    // next animation frame after each checkbox change — the _chipDirty fix).
    const chipRow = page.locator("#filter-active");
    await expect(
      chipRow.locator(".filter-chip", { hasText: "D&B" }),
    ).toBeVisible();
    await expect(
      chipRow.locator(".filter-chip", { hasText: "O'Reilly" }),
    ).toBeVisible();

    // Close the dropdown: its absolutely-positioned menu overlays the chip
    // row, so the menu's option labels would intercept the remove clicks.
    await page.locator("#filter-platform .filter-dropdown-toggle").click();
    await expect(menu).not.toBeVisible();

    // ── Remove the D&B chip. The checkbox must become unchecked. ──
    await chipRow
      .locator(".filter-chip", { hasText: "D&B" })
      .locator(".filter-chip-remove")
      .click();
    await expect(cbAmp).not.toBeChecked();
    // The other checkbox is untouched by this removal.
    await expect(cbQuote).toBeChecked();

    // ── Remove the O'Reilly chip — same assertion. ──
    await chipRow
      .locator(".filter-chip", { hasText: "O'Reilly" })
      .locator(".filter-chip-remove")
      .click();
    await expect(cbQuote).not.toBeChecked();
  });
});

// ══════════════════════════════════════════════════════════════════════
//  3 — WebGL context disposal across watch visits (finding 2)
// ══════════════════════════════════════════════════════════════════════

test.describe("watch page — WebGL context disposal (OPUS-REVIEW finding 2)", () => {
  test("navigating between videos releases the previous WebGL context", async ({
    page,
  }) => {
    test.setTimeout(60_000);

    // Instrument WebGL2 context creation + loss BEFORE any app script runs.
    // `__glContexts` lives on window and survives SPA hash navigation (no
    // reload), so we can assert that the first visit's context was released
    // by the time the second visit's renderer is live.
    await page.addInitScript(() => {
      const records: { lost: boolean }[] = [];
      (window as any).__glContexts = records;
      const origGetContext = HTMLCanvasElement.prototype.getContext;
      HTMLCanvasElement.prototype.getContext = function (
        this: HTMLCanvasElement,
        type: string,
        ...args: any[]
      ) {
        const gl = origGetContext.call(this, type, ...args);
        if (type === "webgl2" && gl) {
          const record = { lost: false };
          records.push(record);
          this.addEventListener("webglcontextlost", () => {
            record.lost = true;
          });
        }
        return gl;
      };
    });

    await serveZmbcWithRangeSupport(page, ZMBC_BODY);

    // ── First watch visit ───────────────────────────────────────────
    await page.goto("/#/watch?url=/fixtures/one.zmbc");
    await waitForWatchLoaded(page);

    const contextsAfterFirst = await page.evaluate(
      () => (window as any).__glContexts.length,
    );
    // The watch renderer is the only WebGL2 user on this page.
    expect(contextsAfterFirst).toBe(1);

    // ── Second watch visit (same window — SPA hash navigation). ─────
    await page.evaluate(() => {
      window.location.hash = "#/watch?url=/fixtures/two.zmbc";
    });
    await waitForWatchLoaded(page);

    // The first visit's context must have been released via dispose() →
    // WEBGL_lose_context (fires `webglcontextlost` asynchronously), and a
    // new context created for the current page.
    await page.waitForFunction(
      () => {
        const ctx = (window as any).__glContexts;
        return (
          Array.isArray(ctx) && ctx.length >= 2 && ctx[0].lost === true
        );
      },
      undefined,
      { timeout: 15_000 },
    );

    const state = await page.evaluate(() => {
      const ctx = (window as any).__glContexts as { lost: boolean }[];
      return {
        total: ctx.length,
        firstLost: ctx[0].lost,
        currentLost: ctx[ctx.length - 1].lost,
      };
    });

    expect(state.total).toBeGreaterThanOrEqual(2);
    // The old context is gone (this is the regression the audit fixed).
    expect(state.firstLost).toBe(true);
    // The live one belongs to the current page.
    expect(state.currentLost).toBe(false);
  });
});
