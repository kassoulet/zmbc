/**
 * Browser memory regression tests.
 *
 * Measures `performance.memory.usedJSHeapSize` on key pages and during key
 * operations to detect regressions that would indicate memory leaks or
 * unexpectedly high allocations.
 *
 * These are soft assertions: thresholds are set generously above the
 * measured baselines (see docs/MEMORY.md) so the tests are stable across
 * Chrome versions and dev vs prod WASM builds. A failing test indicates a
 * SIGNIFICANT regression (e.g., 2×+ the expected baseline).
 *
 * The tests use `performance.memory` (Chrome-only) so they only run in
 * Chromium. If the API is unavailable, the test skips gracefully.
 *
 * Requires the Vite dev server to be running (Playwright's `webServer`
 * config handles this automatically). Run with:
 *   npx playwright test tests/memory-regression.spec.ts
 */

import { test, expect } from "@playwright/test";
import { createHmac } from "crypto";
import { readFileSync } from "fs";
import { resolve } from "path";
import { fileURLToPath } from "url";

const __dirname = fileURLToPath(new URL(".", import.meta.url));

/** Mock auth secret — must match the one in auth.ts. */
const MOCK_SECRET = "zmbc-mock-auth-dev-secret-2026";

/** Path to the test AVI fixture (pal8, 4×1, single keyframe). */
const TEST_AVI = resolve(__dirname, "fixtures", "minimal.avi");

/** Path to the test .zmbc fixture (3-frame pal8 GOP, no audio). */
const TEST_ZMBC = resolve(__dirname, "fixtures", "gop_3frames.zmbc");

/** Path to the test .zmbc fixture with FLAC audio (16×16 pal8, 30 frames, mono 48 kHz). */
const TEST_ZMBC_AUDIO = resolve(__dirname, "fixtures", "tiny_audio.zmbc");

/** Read the .zmbc fixtures for route interception. */
const ZMBC_BODY = readFileSync(TEST_ZMBC);
const ZMBC_AUDIO_BODY = readFileSync(TEST_ZMBC_AUDIO);

// ── Error-tolerance constants ──────────────────────────────────────────────

/**
 * Maximum allowed JS heap for the browse page in idle state.
 * Baseline from MEMORY.md: 4.72 MB. Threshold set at 3× baseline
 * (14 MB) to accommodate dev WASM builds and Chrome variations.
 */
const MAX_BROWSE_JS_HEAP_MB = 14;

/**
 * Maximum allowed JS heap for the player page with a small .zmbc loaded.
 * Baseline from MEMORY.md: videos with audio ~18 MB (XRGB8888 + FLAC).
 * The test fixture (gop_3frames.zmbc, no audio) is much smaller, but
 * the WASM decoder adds ~488 KB. Threshold set at 2× the audio-enabled
 * baseline (36 MB) as a generous regression fence.
 */
const MAX_PLAYER_JS_HEAP_MB = 36;

/**
 * Maximum allowed JS heap for the encode page with an AVI loaded
 * but NOT encoding (idle after file parse).
 * Baseline from MEMORY.md: ~6 MB after AVI load. Threshold at 5×
 * (30 MB) to allow for encoder WASM and worker startup overhead.
 */
const MAX_ENCODE_IDLE_JS_HEAP_MB = 30;

/**
 * Maximum allowed JS heap during an active encoding (main-thread only).
 * Baseline from MEMORY.md: peak ~7.67 MB (main thread only — the worker's
 * WASM heap is separate). Threshold at 5× (40 MB) to catch serious leaks.
 */
const MAX_ENCODE_ACTIVE_JS_HEAP_MB = 40;

// ── Helper ────────────────────────────────────────────────────────────────

/**
 * Read `performance.memory` from the page and return JS heap in MB.
 * Returns `null` if the API is unavailable (non-Chromium browser).
 */
async function getUsedJsHeapMb(page: import("@playwright/test").Page): Promise<number | null> {
  return page.evaluate(() => {
    const m = (performance as any).memory;
    if (!m || typeof m.usedJSHeapSize !== "number") return null;
    return m.usedJSHeapSize / 1048576;
  });
}

/**
 * Assert that the JS heap is below a threshold, skipping if unavailable.
 */
async function expectHeapBelow(
  page: import("@playwright/test").Page,
  maxMb: number,
  label: string,
): Promise<void> {
  const mb = await getUsedJsHeapMb(page);
  if (mb === null) {
    test.skip(true, "performance.memory not available (non-Chromium?)");
    return;
  }
  expect(
    mb,
    `${label}: ${mb.toFixed(2)} MB exceeded max ${maxMb} MB`,
  ).toBeLessThanOrEqual(maxMb);
}

/**
 * Set up route interception for `.zmbc` files that properly handles HTTP
 * range requests.
 *
 * The watch page and player page both use the streaming decoder
 * (`loadStreaming()`) which sends `Range` headers to fetch byte ranges.
 * This helper returns a proper 206 Partial Content response with
 * `Content-Range` header for range requests, and a 200 with the full
 * body for non-range requests (e.g., HEAD probes).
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

// ══════════════════════════════════════════════════════════════════════════
//  Browse page baseline
// ══════════════════════════════════════════════════════════════════════════

test.describe("browse page memory", () => {
  test("idle browse page stays under memory threshold", async ({ page }) => {
    // Intercept manifest to return empty — deterministic baseline.
    await page.route("**/manifest.json", async (route) => {
      await route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify({ version: 1, entries: [] }),
      });
    });

    await page.goto("/#/");
    await page.waitForLoadState("networkidle");
    // Allow a moment for initial rendering to settle.
    await page.waitForTimeout(2000);

    await expectHeapBelow(page, MAX_BROWSE_JS_HEAP_MB, "Browse page idle");
  });
});

// ══════════════════════════════════════════════════════════════════════════
//  Player page with .zmbc
// ══════════════════════════════════════════════════════════════════════════

test.describe("player page memory", () => {
  /** Shared helper: load a .zmbc fixture in the player and wait for playback. */
  async function loadZmbc(
    page: import("@playwright/test").Page,
    body: Buffer,
    fixtureName: string,
  ): Promise<void> {
    // Intercept .zmbc requests with proper range-request support so the
    // streaming decoder works end-to-end (same as the watch page tests).
    await serveZmbcWithRangeSupport(page, body);

    await page.goto("/#/player");
    await page.waitForLoadState("networkidle");
    await page.waitForTimeout(1000);

    // Type the fixture URL and load.
    await page.locator("#url-input").fill(`/fixtures/${fixtureName}`);
    await page.locator("#btn-load-url").click();

    // Wait for the video to load.
    await expect(page.locator("#status-text")).not.toContainText("Loading", { timeout: 20_000 });
    await expect(page.locator("#status-text")).not.toContainText("Error", { timeout: 10_000 });
    // Verify the streaming decoder path was actually used (range-request mode).
    await expect(page.locator("#status-text")).toContainText("Streaming", { timeout: 5_000 });
    // Wait for frame info to appear.
    await expect(page.locator("#frame-info")).toBeVisible({ timeout: 10_000 });
    await page.waitForTimeout(3000);
  }

  test("player with no-audio .zmbc loaded stays under memory threshold", async ({ page }) => {
    await loadZmbc(page, ZMBC_BODY, "gop_3frames.zmbc");
    await expectHeapBelow(page, MAX_PLAYER_JS_HEAP_MB, "Player with no-audio .zmbc");
  });

  test("player with audio-enabled .zmbc loaded stays under memory threshold", async ({ page }) => {
    await loadZmbc(page, ZMBC_AUDIO_BODY, "tiny_audio.zmbc");
    // The AudioContext overhead (~7 MB) is browser-internal and not
    // visible in performance.memory.usedJSHeapSize, so the same generous
    // threshold applies. This test exercises the full FLAC decode path
    // to ensure no leaks in the AudioPlayer or WASM audio pipeline.
    await expectHeapBelow(page, MAX_PLAYER_JS_HEAP_MB, "Player with audio .zmbc");
  });
});

// ══════════════════════════════════════════════════════════════════════════
//  Decoder memory stress — seek stress with backward decode
// ══════════════════════════════════════════════════════════════════════════

test.describe("decoder memory stress", () => {
  /**
   * Helper: seek the player to a specific frame via the scrubber and wait
   * for the decoder to finish decoding and render the frame.
   *
   * Uses `page.evaluate` to set the scrubber value and dispatch an 'input'
   * event, then waits for `#frame-info` to reflect the expected frame.
   */
  /**
   * Helper: seek the player to a specific frame via the scrubber and wait
   * for the decoder to finish decoding and render the frame.
   *
   * Uses `page.evaluate` to set the scrubber value and dispatch an 'input'
   * event, then waits for `#frame-info` to reflect the expected frame.
   * The `totalFrames` parameter is used to construct an unambiguous text
   * match (e.g. "Frame 30 / 30" rather than just "Frame 30 /") so that
   * frame numbers like "3" are not ambiguous with "30".
   */
  async function seekToFrame(
    page: import("@playwright/test").Page,
    frame: number,
    totalFrames?: number,
  ): Promise<void> {
    // The player shows 1-indexed frame numbers: "Frame X / Y".
    // Include the total frame count to disambiguate, e.g., "Frame 3 / 30"
    // vs "Frame 30 / 30".
    const suffix = totalFrames ? ` / ${totalFrames}` : " /";
    const expectedText = `Frame ${frame + 1}${suffix}`;

    await page.evaluate((f) => {
      const s = document.getElementById("scrubber") as HTMLInputElement | null;
      if (!s) throw new Error("scrubber not found");
      s.value = String(f);
      s.dispatchEvent(new Event("input", { bubbles: true }));
    }, frame);

    // Wait for the frame info to confirm the seek completed.
    await expect(page.locator("#frame-info")).toContainText(expectedText, {
      timeout: 15_000,
    });
    // Allow a brief settling period after decode.
    await page.waitForTimeout(1000);
  }

  test("seeking forward and backward does not leak JS heap memory", async ({ page }) => {
    test.setTimeout(120_000);

    // Load the audio-enabled fixture on the player page.
    await serveZmbcWithRangeSupport(page, ZMBC_AUDIO_BODY);

    await page.goto("/#/player");
    await page.waitForLoadState("networkidle");
    await page.waitForTimeout(1000);

    await page.locator("#url-input").fill("/fixtures/tiny_audio.zmbc");
    await page.locator("#btn-load-url").click();

    // Wait for the video to load.
    await expect(page.locator("#status-text")).not.toContainText("Loading", { timeout: 20_000 });
    await expect(page.locator("#status-text")).not.toContainText("Error", { timeout: 10_000 });
    // Verify the streaming decoder path was actually used (range-request mode).
    await expect(page.locator("#status-text")).toContainText("Streaming", { timeout: 5_000 });
    await expect(page.locator("#frame-info")).toBeVisible({ timeout: 10_000 });
    // Settle after initial decode (frame 0).
    await page.waitForTimeout(2000);

    // Read the total frame count from the scrubber's max attribute.
    const maxAttr = await page.locator("#scrubber").getAttribute("max");
    const maxFrames = maxAttr ? parseInt(maxAttr, 10) + 1 : 30;
    const measurements: number[] = [];
    const label = "Seek stress";

    async function measureAndRecord(): Promise<number> {
      const mb = await getUsedJsHeapMb(page);
      if (mb === null) {
        test.skip(true, "performance.memory not available (non-Chromium?)");
        return 0;
      }
      measurements.push(mb);
      return mb;
    }

    // ── 1. Baseline after load (at frame 0) ───────────────────────
    const baseline = await measureAndRecord();

    // ── 2. Seek to last frame — backward from 0 ───────────────────
    await seekToFrame(page, maxFrames - 1, maxFrames);
    await measureAndRecord();

    // ── 3. Seek back to frame 0 — backward from last frame ────────
    await seekToFrame(page, 0, maxFrames);
    await measureAndRecord();

    // ── 4. Seek to middle ─────────────────────────────────────────
    await seekToFrame(page, Math.floor(maxFrames / 2), maxFrames);
    await measureAndRecord();

    // ── 5. Seek to last frame again ───────────────────────────────
    await seekToFrame(page, maxFrames - 1, maxFrames);
    await measureAndRecord();

    // ── 6. Final seek back to frame 0 ─────────────────────────────
    await seekToFrame(page, 0, maxFrames);
    const afterFinal = await measureAndRecord();

    // ── Verify no leak ────────────────────────────────────────────
    // Max over all measurements must stay below the player threshold.
    const maxMeasured = Math.max(...measurements);
    expect(
      maxMeasured,
      `${label}: max ${maxMeasured.toFixed(2)} MB exceeded ${MAX_PLAYER_JS_HEAP_MB} MB`,
    ).toBeLessThanOrEqual(MAX_PLAYER_JS_HEAP_MB);

    // Final measurement should be close to baseline (within 2 MB) —
    // if memory grew and stayed high, something leaked.
    const delta = afterFinal - baseline;
    expect(
      delta,
      `${label}: final ${afterFinal.toFixed(2)} MB vs baseline ${baseline.toFixed(2)} MB (delta ${delta.toFixed(2)} MB)`,
    ).toBeLessThanOrEqual(2.0);
  });
});

// ══════════════════════════════════════════════════════════════════════════
//  Watch page with .zmbc
// ══════════════════════════════════════════════════════════════════════════

test.describe("watch page memory", () => {
  /**
   * Shared helper: load a .zmbc fixture in the watch page and wait for playback.
   *
   * Uses the shared `serveZmbcWithRangeSupport()` helper for proper 206
   * Partial Content responses so the streaming decoder path is exercised.
   */
  async function loadZmbcInWatch(
    page: import("@playwright/test").Page,
    body: Buffer,
    fixtureName: string,
  ): Promise<void> {
    await serveZmbcWithRangeSupport(page, body);

    await page.goto(`/#/watch?url=/fixtures/${fixtureName}`);
    await page.waitForLoadState("networkidle");

    // Wait for video to finish loading — status goes from "Loading…" to
    // "Streaming (range-request)" when the streaming decoder path is used.
    await expect(page.locator("#status")).not.toContainText("Loading", { timeout: 20_000 });
    await expect(page.locator("#status")).not.toContainText("Error", { timeout: 10_000 });
    // Verify the streaming decoder path was actually used (range-request mode).
    await expect(page.locator("#status")).toContainText("Streaming", { timeout: 5_000 });
    // Wait for frame info to appear (rendered after init + showFrame(0)).
    await expect(page.locator("#info")).toBeVisible({ timeout: 10_000 });
    await page.waitForTimeout(3000);
  }

  test("watch page with no-audio .zmbc loaded stays under memory threshold", async ({ page }) => {
    await loadZmbcInWatch(page, ZMBC_BODY, "gop_3frames.zmbc");
    await expectHeapBelow(page, MAX_PLAYER_JS_HEAP_MB, "Watch page with no-audio .zmbc");
  });

  test("watch page with audio-enabled .zmbc loaded stays under memory threshold", async ({ page }) => {
    await loadZmbcInWatch(page, ZMBC_AUDIO_BODY, "tiny_audio.zmbc");
    // The AudioContext overhead (~7 MB) is browser-internal and not
    // visible in performance.memory.usedJSHeapSize. This test exercises
    // the full FLAC decode path through the watch page's Web Worker
    // pipeline (decode-worker.ts) to ensure no leaks.
    await expectHeapBelow(page, MAX_PLAYER_JS_HEAP_MB, "Watch page with audio .zmbc");
  });
});

// ══════════════════════════════════════════════════════════════════════════
//  Concurrent page memory — player + watch simultaneously
// ══════════════════════════════════════════════════════════════════════════

test.describe("concurrent page memory", () => {
  /**
   * Maximum process-wide JS heap for player + watch page simultaneously
   * loaded with audio-enabled .zmbc fixtures.
   *
   * `performance.memory.usedJSHeapSize` is process-wide in Chromium, not
   * per-page. When two same-origin pages share a renderer process (the
   * common case in Playwright), both pages report the same value — the
   * combined heap of both pages. Using `Math.max()` gives us the true
   * process-wide footprint regardless of Chrome's process model.
   *
   * Baseline from MEMORY.md: a single page with audio is ~9.54 MB.
   * Two pages simultaneously is expected to be ~19-25 MB (shared WASM
   * module may reduce the total). The threshold at 50 MB provides
   * >2× headroom to catch significant leaks.
   */
  const MAX_CONCURRENT_JS_HEAP_MB = 50;

  test("player + watch page both with audio .zmbc stays under aggregate heap", async ({
    page,
    context,
  }) => {
    test.setTimeout(120_000);

    // ── Page 1: Player with audio-enabled .zmbc ───────────────
    const playerPage = page;
    await serveZmbcWithRangeSupport(playerPage, ZMBC_AUDIO_BODY);

    await playerPage.goto("/#/player");
    await playerPage.waitForLoadState("networkidle");
    await playerPage.waitForTimeout(1000);

    await playerPage.locator("#url-input").fill("/fixtures/tiny_audio.zmbc");
    await playerPage.locator("#btn-load-url").click();

    await expect(playerPage.locator("#status-text")).not.toContainText("Loading", { timeout: 20_000 });
    await expect(playerPage.locator("#status-text")).not.toContainText("Error", { timeout: 10_000 });
    await expect(playerPage.locator("#status-text")).toContainText("Streaming", { timeout: 5_000 });
    await expect(playerPage.locator("#frame-info")).toBeVisible({ timeout: 10_000 });
    await playerPage.waitForTimeout(2000);

    // ── Page 2: Watch page with audio-enabled .zmbc ───────────
    const watchPage = await context.newPage();
    await serveZmbcWithRangeSupport(watchPage, ZMBC_AUDIO_BODY);

    await watchPage.goto("/#/watch?url=/fixtures/tiny_audio.zmbc");
    await watchPage.waitForLoadState("networkidle");

    await expect(watchPage.locator("#status")).not.toContainText("Loading", { timeout: 20_000 });
    await expect(watchPage.locator("#status")).not.toContainText("Error", { timeout: 10_000 });
    await expect(watchPage.locator("#status")).toContainText("Streaming", { timeout: 5_000 });
    await expect(watchPage.locator("#info")).toBeVisible({ timeout: 10_000 });
    await watchPage.waitForTimeout(3000);

    // ── Measure the process-wide heap ─────────────────────────
    // `performance.memory` is process-wide in Chromium. Measuring from
    // either page gives the same value (the combined heap). We read from
    // both and use `Math.max()` to be robust against edge cases where
    // Chrome creates separate renderer processes.
    const playerHeap = await getUsedJsHeapMb(playerPage);
    const watchHeap = await getUsedJsHeapMb(watchPage);

    if (playerHeap === null || watchHeap === null) {
      await watchPage.close();
      test.skip(true, "performance.memory not available (non-Chromium?)");
      return;
    }

    // Use max() since both values represent the same (or overlapping)
    // process heap when pages share a renderer process.
    const aggregate = Math.max(playerHeap, watchHeap);
    expect(
      aggregate,
      `Concurrent player+watch: max(${playerHeap.toFixed(2)}, ${watchHeap.toFixed(2)}) = ${aggregate.toFixed(2)} MB exceeded ${MAX_CONCURRENT_JS_HEAP_MB} MB`,
    ).toBeLessThanOrEqual(MAX_CONCURRENT_JS_HEAP_MB);

    // Clean up the watch page.
    await watchPage.close();
  });
});

// ══════════════════════════════════════════════════════════════════════════
//  Concurrent studio + watch — thumbnail grid generation + playback
// ══════════════════════════════════════════════════════════════════════════

test.describe("concurrent studio + watch page memory", () => {
  /**
   * Maximum process-wide JS heap for studio + watch page simultaneously.
   *
   * The studio page decodes ~50 frames for the thumbnail grid (sequential
   * WASM decode calls), each allocating a temporary Uint8Array + canvas.
   * The peak during generation is transient and bounded to ~5-8 MB extra
   * on top of the baseline. Combined with the watch page playing audio,
   * the expected range is ~25-35 MB.
   *
   * Threshold at 60 MB provides >1.7× headroom over the expected range
   * to accommodate dev WASM builds, Chrome version differences, and the
   * temporary allocation burst during thumbnail generation.
   */
  const MAX_CONCURRENT_STUDIO_WATCH_MB = 60;

  /**
   * Generate a valid HMAC-SHA256 mock JWT using Node's crypto (no browser APIs).
   * Must match the token format produced by auth.ts's generateMockToken().
   */
  function generateMockToken(): string {
    const header = { alg: "HS256", typ: "JWT" };
    const now = Math.floor(Date.now() / 1000);
    const payload = {
      sub: "test_user",
      name: "Test User",
      preferred_username: "test",
      email: "test@zmbc.test",
      picture: "🧪",
      iat: now,
      exp: now + 86400,
    };
    const b64url = (s: string) =>
      Buffer.from(s, "utf-8")
        .toString("base64")
        .replace(/\+/g, "-")
        .replace(/\//g, "_")
        .replace(/=+$/, "");
    const hb = b64url(JSON.stringify(header));
    const pb = b64url(JSON.stringify(payload));
    const sig = createHmac("sha256", MOCK_SECRET)
      .update(`${hb}.${pb}`)
      .digest("base64")
      .replace(/\+/g, "-")
      .replace(/\//g, "_")
      .replace(/=+$/, "");
    return `${hb}.${pb}.${sig}`;
  }

  /**
   * Sign in a mock user so the studio auth gate passes during E2E tests.
   *
   * First navigates to the browse page to establish a localhost origin
   * (sessionStorage is denied on about:blank), then injects the token,
   * then navigates to the target studio URL.
   */
  async function signInMockUserAndNavigate(
    page: import("@playwright/test").Page,
    studioUrl: string,
  ): Promise<void> {
    await page.goto("/#/");
    await page.waitForLoadState("domcontentloaded");
    const token = generateMockToken();
    await page.evaluate(
      (t) => sessionStorage.setItem("zmbc-auth-token", t),
      token,
    );
    await page.goto(studioUrl);
  }

  test("studio page generating thumbnails + watch page playing audio stays under aggregate heap", async ({
    page,
    context,
  }) => {
    test.setTimeout(120_000);

    // ── Page 1: Studio with audio-enabled .zmbc ──────────────
    const studioPage = page;
    await serveZmbcWithRangeSupport(studioPage, ZMBC_AUDIO_BODY);

    await signInMockUserAndNavigate(studioPage, "/#/studio?url=/fixtures/tiny_audio.zmbc");
    await studioPage.waitForLoadState("networkidle");

    // Wait for studio to be fully ready (WASM decoder + metadata loaded).
    await expect(studioPage.locator("#studio-status")).toContainText("Ready", {
      timeout: 30_000,
    });
    // Wait for thumbnail frame label to show a rendered frame (not all-zeroes).
    // The studio uses a canvas-based live preview, not <img> elements.
    await expect(
      studioPage.locator("#studio-thumb-frame-label"),
    ).not.toContainText("0 / 0", { timeout: 30_000 });

    // ── Page 2: Watch page with audio-enabled .zmbc ──────────
    const watchPage = await context.newPage();
    await serveZmbcWithRangeSupport(watchPage, ZMBC_AUDIO_BODY);

    await watchPage.goto("/#/watch?url=/fixtures/tiny_audio.zmbc");
    await watchPage.waitForLoadState("networkidle");

    await expect(watchPage.locator("#status")).not.toContainText("Loading", { timeout: 20_000 });
    await expect(watchPage.locator("#status")).not.toContainText("Error", { timeout: 10_000 });
    await expect(watchPage.locator("#status")).toContainText("Streaming", { timeout: 5_000 });
    await expect(watchPage.locator("#info")).toBeVisible({ timeout: 10_000 });
    // Let the watch page settle after initial decode and audio setup.
    await watchPage.waitForTimeout(3000);

    // ── Measure the process-wide heap ─────────────────────────
    const studioHeap = await getUsedJsHeapMb(studioPage);
    const watchHeap = await getUsedJsHeapMb(watchPage);

    if (studioHeap === null || watchHeap === null) {
      await watchPage.close();
      test.skip(true, "performance.memory not available (non-Chromium?)");
      return;
    }

    // Use max() since Chrome may share a renderer process.
    const aggregate = Math.max(studioHeap, watchHeap);
    expect(
      aggregate,
      `Concurrent studio+watch: max(${studioHeap.toFixed(2)}, ${watchHeap.toFixed(2)}) = ${aggregate.toFixed(2)} MB exceeded ${MAX_CONCURRENT_STUDIO_WATCH_MB} MB`,
    ).toBeLessThanOrEqual(MAX_CONCURRENT_STUDIO_WATCH_MB);

    // Clean up the watch page.
    await watchPage.close();
  });
});

// ══════════════════════════════════════════════════════════════════════════
//  Encode page — idle after AVI load
// ══════════════════════════════════════════════════════════════════════════

test.describe("encode page memory", () => {
  test("idle encode page stays under memory threshold", async ({ page }) => {
    await page.goto("/#/encode");
    await page.waitForLoadState("networkidle");

    // Wait for the WASM encoder to be ready.
    await expect(page.locator("#encode-status")).toContainText(
      "Drop an AVI file to begin",
      { timeout: 20_000 },
    );
    await page.waitForTimeout(1000);

    await expectHeapBelow(page, MAX_BROWSE_JS_HEAP_MB, "Encode page idle");
  });

  test("encode page with AVI loaded stays under memory threshold", async ({ page }) => {
    await page.goto("/#/encode");
    await page.waitForLoadState("networkidle");

    // Wait for encoder ready.
    await expect(page.locator("#encode-status")).toContainText(
      "Drop an AVI file to begin",
      { timeout: 20_000 },
    );
    await page.waitForTimeout(1000);

    // Upload the test AVI.
    await page.locator("#file-input").setInputFiles(TEST_AVI);
    await expect(page.locator("#encode-btn")).toBeEnabled({ timeout: 15_000 });

    await expectHeapBelow(page, MAX_ENCODE_IDLE_JS_HEAP_MB, "Encode page with AVI");
  });

  test("memory during active encoding stays under threshold", async ({ page }) => {
    test.setTimeout(90_000); // encoding can take ~60s for the small AVI

    await page.goto("/#/encode");
    await page.waitForLoadState("networkidle");

    // Wait for encoder ready.
    await expect(page.locator("#encode-status")).toContainText(
      "Drop an AVI file to begin",
      { timeout: 20_000 },
    );

    // Upload the test AVI and encode it.
    await page.locator("#file-input").setInputFiles(TEST_AVI);
    await expect(page.locator("#encode-btn")).toBeEnabled({ timeout: 15_000 });

    // Start encoding.
    await page.locator("#encode-btn").click();

    // Wait for progress or result.
    const resultOrProgress = await Promise.race([
      page.locator("#result-section").waitFor({ state: "visible", timeout: 70_000 })
        .then(() => "result" as const),
      page.locator("#progress-section:not([hidden])").waitFor({ state: "visible", timeout: 10_000 })
        .then(() => "progress" as const),
    ]);

    if (resultOrProgress === "progress") {
      // Give encoding a moment to allocate its buffers, then measure.
      await page.waitForTimeout(3000);
    }

    await expectHeapBelow(page, MAX_ENCODE_ACTIVE_JS_HEAP_MB, "Active encoding");

    // Wait for completion to ensure we didn't crash mid-encode.
    await expect(page.locator("#result-section")).toBeVisible({ timeout: 70_000 });
  });
});
