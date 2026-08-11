/**
 * Decoded-residency regression — browser e2e, closes the second TODO in
 * `docs/PERF.md` §7 ("decoded-residency figure (should sit near 70-80 MB,
 * not 467 MB)").
 *
 * The sliding-window decoder holds at most `WINDOW_FRAMES` (16)
 * decoded frames at once, so decoded RGBA residency is structurally
 * independent of GOP length. The pre-path accumulated a whole GOP per
 * queue: at 800×600, 255 frames/GOP ≈ **466.9 MiB** measured. This spec
 * plays a genuine 800×600 capture and asserts the F1 overlay's
 * "Decoded buf." row — `Decoder.decodedQueueBytes` — stays at the window
 * size, far below that figure, while the window refills continuously across
 * GOP boundaries.
 *
 * Fixture: `astral_blur_004.zmbc` (generated, gitignored media dir) — a
 * 4× loop of the native 800×600 ZMBV+FLAC capture `videos/avi-repack/
 * astral_blur_004.mkv`, encoded with the current encoder (800×600 @
 * 70.17 fps, 2860 frames ≈ 41 s, 255-frame GOPs → ~12 boundaries).
 * Regenerate with:
 *   ffmpeg -y -stream_loop 3 -i videos/avi-repack/astral_blur_004.mkv \
 *          -map 0 -c copy videos/astral_blur_004_x4.mkv
 *   cargo run -p zmbc-encoder --release -- encode --from-video \
 *          videos/astral_blur_004_x4.mkv -o \
 *          ../lowres-platform/catalog-sync/data/media/astral_blur_004.zmbc
 *
 * Surface note: `decodedQueueBytes` sums only the main-thread window
 * (`_window`), whose structural maximum is `WINDOW_FRAMES × frame size`
 * = 16 × 1.83 MiB ≈ **29 MiB** at 800×600. The §7 structural estimate
 * (~75 MiB) additionally counts transients no single getter surfaces (the
 * worker response in flight, the wasm `stream_next_batch` scratch buffer,
 * the evicted-buffer hand-back queue). The overlay row is exactly the
 * surface PERF.md §7 names ("Record, from … the F1 overlay's 'Decoded
 * buf.' row"). The assertion bound is 60 MiB — ~2× the structural max,
 * leaving huge headroom against SwiftShader/GC noise while being 7.8×
 * below the 466.9 MiB whole-GOP figure this regression guards against.
 *
 * Run with:
 *   npx playwright test tests/decoded-residency.spec.ts
 */

import { test, expect } from "@playwright/test";
import { loadMediaFixture, serveZmbcWithRangeSupport } from "./e2e-helpers";

/** Genuine 800×600 capture, 4×-looped to ~41 s (10.3 MB). */
const ZMBC_BODY = loadMediaFixture(
  "astral_blur_004.zmbc",
  "Regenerate with the ffmpeg + zmbc-encoder commands in this file's header.",
);

/** How long to play (wall clock). The clip is ~41 s at 70.17 fps with
 *  ~12 GOP boundaries (255-frame GOPs); ≥1 boundary is asserted so the
 *  test cannot pass by playing a single GOP (a window that never refilled
 *  would trivially stay small). */
const TOTAL_PLAY_MS = 45_000;

/** How often to read the overlay's "Decoded buf." row while playing. */
const SAMPLE_INTERVAL_MS = 2_000;

/** Residency assertion ceiling (MiB). See the surface note above. */
const RESIDENCY_MAX_MB = 60;

test.describe("decoded residency", () => {
  test("stays at the window size, not the whole-GOP 467 MB figure", async ({
    page,
  }) => {
    test.setTimeout(240_000);

    const gopLines: string[] = [];
    page.on("console", (msg) => {
      const text = msg.text();
      if (text.includes("[zm-gop]")) gopLines.push(text);
    });

    await serveZmbcWithRangeSupport(page, ZMBC_BODY);
    await page.goto("/#/watch?url=/media/astral_blur_004.zmbc");

    await page.waitForLoadState("networkidle");
    await expect(page.locator("#status")).not.toContainText("Loading", {
      timeout: 60_000,
    });
    await expect(page.locator("#status")).not.toContainText("Error", {
      timeout: 10_000,
    });
    await expect(page.locator("#status")).toContainText("Streaming", {
      timeout: 10_000,
    });

    // Start playback first (no overlay up, so nothing covers the transport),
    // then open the F1 overlay — its "Decoded buf." row re-renders every
    // rendered frame, giving a live window-residency readout while playing.
    await page.locator("#play").click();
    await page.locator("#btn-info").click();

    const row = page
      .locator(".details-row", { hasText: "Decoded buf." })
      .locator(".details-value");

    const samples: number[] = [];
    const deadline = Date.now() + TOTAL_PLAY_MS;
    while (Date.now() < deadline) {
      try {
        const txt = (await row.textContent({ timeout: 2_500 })) ?? "";
        const mb = parseFloat(txt);
        if (Number.isFinite(mb)) samples.push(mb);
      } catch {
        // One missed sample (e.g. mid-innerHTML rebuild) is fine.
      }
      await page.waitForTimeout(SAMPLE_INTERVAL_MS);
    }

    const peakMB = samples.length ? Math.max(...samples) : 0;
    // eslint-disable-next-line no-console
    console.log(
      `[zm-res] decoded buf. window: ${samples.length} samples, peak ${peakMB.toFixed(1)} MB`,
    );

    // The test must have actually crossed boundaries — otherwise the window
    // never refilled and a small residency would be vacuous.
    const boundaryLines = gopLines.filter((l) => l.includes("boundary →"));
    expect(boundaryLines.length, `crossed boundaries:\n${boundaryLines.join("\n")}`).toBeGreaterThan(0);

    // The row must have been read at all (overlay live while playing).
    expect(samples.length).toBeGreaterThan(0);

    // Residency must be non-trivial — the window really holds decoded frames
    // (16 × 1.83 MiB ≈ 29 MiB at 800×600).
    expect(peakMB).toBeGreaterThan(5);

    // The bound: ~2× the 29 MiB structural max, 7.8× below the 466.9 MiB
    // whole-GOP figure the old pipeline held at this resolution.
    expect(peakMB, `peak decoded buf. ${peakMB.toFixed(1)} MB exceeded ${RESIDENCY_MAX_MB} MB`).toBeLessThan(
      RESIDENCY_MAX_MB,
    );
  });
});
