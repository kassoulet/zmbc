/**
 * Deferred backward-seek optimization — browser e2e regression test.
 *
 * With per-GOP frame counts in the index (current at-start ZIDX 5-byte
 * "ZIDX" entries), a far backward seek maps the target
 * frame to its containing GOP and jumps straight there, decoding only that
 * one block (+ one background prefetch) instead of linearly re-decoding
 * every GOP from block 0.
 *
 * This spec drives the watch page's scrubber across the whole 8-GOP
 * fixture and asserts the *decode-block count* (surfaced in the details
 * overlay as `#dov-blocks-decoded`) stays flat: each far seek decodes a
 * bounded number of GOP blocks (~2), not one per GOP crossed.
 *
 * The fixture (`far_seek_8gops.zmbc`) is a 16×16 RGB565, 32-frame,
 * `--keyframe-interval 4` encode: 8 GOPs of 4 frames each, index built
 * with the at-start ZIDX 5-byte entries. The count delta is the observable the
 * optimization changes — the bytes are tiny (single batch-fetch caches
 * everything), so HTTP request counting would not discriminate.
 *
 * Run with:
 *   npx playwright test tests/far-backward-seek.spec.ts
 */

import { test, expect } from "@playwright/test";
import { readFileSync } from "fs";
import { resolve } from "path";
import { fileURLToPath } from "url";

const __dirname = fileURLToPath(new URL(".", import.meta.url));

/** Path to the 8-GOP fixture. */
const MULTI_GOP_ZMBC = resolve(__dirname, "fixtures", "far_seek_8gops.zmbc");

/** Read the fixture for route interception. */
const ZMBC_BODY = readFileSync(MULTI_GOP_ZMBC);

/** Fixture properties (see header comment). */
const TOTAL_FRAMES = 32;
const GOP_COUNT = 8;
/** The frame the test seeks back to (block 3 of 8). */
const FAR_BACK_FRAME = 12;
const FAR_BACK_BLOCK = 3;

/**
 * Set up route interception for `.zmbc` files with proper HTTP range
 * request support (206 + Content-Range), so the streaming decoder path is
 * exercised end-to-end. Same pattern as multi-res-viewport.spec.ts.
 */
async function serveZmbcWithRangeSupport(
  page: import("@playwright/test").Page,
  body: Buffer,
): Promise<void> {
  await page.route((u) => !u.pathname.startsWith("/api/") && u.pathname.endsWith(".zmbc"), async (route) => {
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

/** Seek the watch page's scrubber to `frame` and wait for it to render. */
async function seekToFrame(
  page: import("@playwright/test").Page,
  frame: number,
): Promise<void> {
  await page.evaluate((f) => {
    const s = document.getElementById("scrubber") as HTMLInputElement | null;
    if (!s) throw new Error("scrubber not found");
    s.value = String(f);
    s.dispatchEvent(new Event("input", { bubbles: true }));
  }, frame);

  // The watch page shows time (M:SS), not frame numbers — `#info` carries
  // the exact position in `data-frame` for assertions.
  await expect(page.locator(`#info[data-frame="${frame}"]`)).toBeVisible({
    timeout: 15_000,
  });
}

/**
 * Read the live decode-block count from the details overlay, waiting for
 * it to stabilise. The overlay is refreshed synchronously by `showFrame`
 * when visible, so each read is a snapshot at a frame-render boundary.
 * A background prefetch decode landing after the target frame renders is
 * not reflected until the next frame render — the wide assertion bounds
 * below accommodate that. Polling until two reads agree guards against
 * racing an in-flight sync decode that is still settling.
 */
async function readStableBlocksDecoded(
  page: import("@playwright/test").Page,
): Promise<number> {
  const locator = page.locator("#dov-blocks-decoded");
  await expect(locator).toBeVisible({ timeout: 10_000 });

  let prev = -1;
  for (let i = 0; i < 10; i++) {
    const text = await locator.textContent();
    const n = parseInt(text ?? "", 10);
    if (Number.isNaN(n)) {
      throw new Error(`#dov-blocks-decoded is not a number: "${text}"`);
    }
    if (n === prev) return n;
    prev = n;
    await page.waitForTimeout(250);
  }
  return prev;
}

// ══════════════════════════════════════════════════════════════════════
//  Far backward seek — decode-block count stays flat
// ══════════════════════════════════════════════════════════════════════

test.describe("far backward seek", () => {
  test("seeking far backward decodes only the target GOP block, not every block from 0", async ({
    page,
  }) => {
    test.setTimeout(120_000);

    await serveZmbcWithRangeSupport(page, ZMBC_BODY);
    await page.goto("/watch?url=/fixtures/far_seek_8gops.zmbc");
    await waitForWatchLoaded(page);

    // Open the details overlay and switch to the Cache tab, where the live
    // decode-block counter renders (the overlay opens on the Video tab).
    await page.keyboard.press("F1");
    await page.locator('.details-tab[data-tab="cache"]').click();
    await expect(page.locator("#dov-blocks-decoded")).toBeVisible({
      timeout: 10_000,
    });

    // Sanity: the overlay's GOP section proves the fixture is multi-GOP
    // (the section only renders when totalGopBlocks > 1).
    await expect(page.locator("#details-overlay")).toContainText("Block");

    const baseline = await readStableBlocksDecoded(page);
    // Initial load decodes block 0 (+ one background prefetch of block 1).
    // The upper bound is deliberately loose to absorb any prefetch-pipeline
    // advance that settles before this read on a slow machine.
    expect(baseline).toBeGreaterThanOrEqual(1);
    expect(baseline).toBeLessThanOrEqual(3);

    // ── Far forward seek: block 0 → block 7 (last frame). ───────────
    await seekToFrame(page, TOTAL_FRAMES - 1);
    const afterForward = await readStableBlocksDecoded(page);
    const forwardDelta = afterForward - baseline;
    // The far-forward jump decodes only the target block — a linear walk
    // across 8 GOPs would decode ~8 blocks.
    expect(forwardDelta).toBeGreaterThanOrEqual(1);
    expect(forwardDelta).toBeLessThanOrEqual(3);

    // ── Far backward seek: block 7 → block 3 (FAR_BACK_FRAME). ──────
    // Without the deferred backward-seek optimization this would reset the
    // streaming state and linearly decode blocks 0, 1, 2, 3 (4 decodes).
    await seekToFrame(page, FAR_BACK_FRAME);
    const afterBackward = await readStableBlocksDecoded(page);
    const backwardDelta = afterBackward - afterForward;

    // The optimization jumps straight to block 3: 1 sync decode of the
    // target block + 1 background prefetch of block 4 → ~2, regardless of
    // the 4 blocks crossed. A legacy full-reset would add ~4 here.
    expect(backwardDelta).toBeGreaterThanOrEqual(1);
    expect(backwardDelta).toBeLessThanOrEqual(3);

    // Loose sanity floor on the *total* decode-block count across the whole
    // session. This catches gross runaway (e.g. decoding one block per
    // frame) — NOT the legacy full-reset case: a linear re-decode from
    // block 0 would total ~8, which passes this bound. The `backwardDelta`
    // assertion above is what discriminates that (legacy ≈ 4-5 vs ≈ 1-3
    // here). Bound is GOP_COUNT + 3 so the relaxed `baseline` ceiling (3)
    // plus worst-case forward/backward deltas (3 each) can't flake.
    expect(afterBackward).toBeLessThan(GOP_COUNT + 3);

    // (The target frame's visibility was already asserted by `seekToFrame`
    // above, so no duplicate positive control here.)
  });
});
