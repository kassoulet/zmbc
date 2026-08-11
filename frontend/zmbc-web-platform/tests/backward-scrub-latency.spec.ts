/**
 * Backward-scrub-within-a-GOP latency — browser e2e, closes the last TODO
 * in `docs/PERF.md` §7 ("backward-scrub-within-a-GOP latency").
 *
 * The sliding-window decoder keeps only `WINDOW_FRAMES` (16) decoded
 * frames resident, so a backward scrub to a frame behind the window's start
 * cannot resume mid-GOP: it re-opens the containing GOP and re-decodes
 * forward from that GOP's keyframe to the target. That re-decode is the
 * designed trade-off (the old whole-GOP buffer made arbitrary backward
 * seeks free). The design doc estimated roughly a quarter second at the
 * default GOP size; this spec measures the real figure end-to-end.
 *
 * Measurement: while PAUSED, position the scrubber at `from`, then scrub
 * backward to `to` and time the `input` event → `#info` update ("Frame N /
 * 2860"), which `showFrame` writes only after `decodeFrameAt` — the full
 * reopen + re-decode — has completed. The timing runs inside the page with
 * `performance.now()` + a rAF poll on `#info`, so the recorded figures are
 * free of the test harness's polling granularity. Two cases:
 *
 *   1. **Within-GOP (typical):** 750 → 520 — same GOP (2, frames
 *      510..764), 230 frames back, re-decodes only 11 frames past the
 *      keyframe. Expect tens of ms.
 *   2. **Full-GOP re-decode (worst case):** 770 → 764 — scrubbing from
 *      just inside GOP 3 back to GOP 2's last frame re-decodes all 255
 *      frames of GOP 2 from its keyframe. This is the design's
 *      "~quarter second" case (measured end-to-end ~0.4 s, of which the
 *      decoder itself spends ~0.35 s).
 *
 * Each case repeats 3× (mean/max logged); every measured scrub must also
 * produce a fresh `[zm-gop] open blk#…` line (the reopen's own trace, its
 * `ms` = fetch + decompress + open, excluding the batch pulls that reach
 * the target — the `#info` timing covers those) so the test cannot
 * accidentally measure a cache-hit fast path.
 *
 * Fixture: `astral_blur_004.zmbc` (see decoded-residency.spec.ts header
 * for regeneration; 800×600 @ 70.17 fps, 2860 frames, 255-frame GOPs).
 *
 * Run with:
 *   npx playwright test tests/backward-scrub-latency.spec.ts
 */

import { test, expect } from "@playwright/test";
import { loadMediaFixture, seekToFrame, serveZmbcWithRangeSupport } from "./e2e-helpers";

const ZMBC_BODY = loadMediaFixture(
  "astral_blur_004.zmbc",
  "Regenerate with the commands in decoded-residency.spec.ts's header.",
);

/** astral_blur_004.zmbc: 2860 frames @ 70.17 fps, 255-frame GOPs. */
const TOTAL_FRAMES = 2860;

/** Position → target pairs. See the header for the rationale. */
const WITHIN_GOP = { from: 750, to: 520 }; // GOP 2 (510..764)
const FULL_GOP = { from: 770, to: 764 }; // GOP 3 start → GOP 2 last frame

/** Generous ceilings (ms): catch gross regressions without flaking. The
 *  expected real figures are ~50-60 ms (within-GOP) and ~400 ms (full-GOP
 *  re-decode) — in-page `performance.now()` timing, free of harness
 *  polling overhead. */
const WITHIN_GOP_MAX_MS = 1_000;
const FULL_GOP_MAX_MS = 2_000;

/**
 * Scrub from `from` to `to` and return the end-to-end latency (in-page
 * `performance.now()`, resolved by a rAF poll on `#info`) plus the reopen's
 * own `[zm-gop] open blk#…` ms (fetch + decompress + open only).
 */
async function measureBackwardScrub(
  page: import("@playwright/test").Page,
  from: number,
  to: number,
  gopLines: string[],
): Promise<{ totalMs: number; openMs: number | null }> {
  await seekToFrame(page, from, TOTAL_FRAMES);

  const linesBefore = gopLines.length;
  const expected = `Frame ${to + 1} / ${TOTAL_FRAMES}`;

  const totalMs = await page.evaluate(async ({ to, expected }) => {
    const t0 = performance.now();
    const s = document.getElementById("scrubber") as HTMLInputElement | null;
    if (!s) throw new Error("scrubber not found");
    s.value = String(to);
    s.dispatchEvent(new Event("input", { bubbles: true }));

    return new Promise<number>((resolve, reject) => {
      const info = document.getElementById("info");
      let done = false;
      const watchdog = setTimeout(() => {
        done = true;
        reject(new Error(`#info never showed "${expected}" — decode hung?`));
      }, 15_000);
      const check = () => {
        if (done) return; // watchdog already rejected — stop polling
        if (info?.textContent === expected) {
          done = true;
          clearTimeout(watchdog);
          resolve(performance.now() - t0);
        } else {
          requestAnimationFrame(check);
        }
      };
      requestAnimationFrame(check);
    });
  }, { to, expected });

  // The reopen's own trace line (`open blk#N <ms> … (streamed open)`): its
  // ms is fetch + decompress + open only (not the batch pulls that reach
  // the target). The first new one is this scrub's reopen. The ms is
  // decimal ("9.7ms"). Slicing by ARRAY LENGTH — the trace interleaves
  // `open`/`boundary`/`MISS` lines, so slicing by an open-line count would
  // land mid-array and re-include lines from before the scrub.
  const newOpens = gopLines
    .slice(linesBefore)
    .filter((l) => l.includes("open blk#"))
    .map((l) => {
      const m = l.match(/open blk#\d+ ([0-9.]+)ms/);
      return m ? parseFloat(m[1]) : null;
    })
    .filter((n): n is number => n !== null && Number.isFinite(n));
  const openMs = newOpens.length ? newOpens[0] : null;

  return { totalMs, openMs };
}

test.describe("backward-scrub-within-a-GOP latency", () => {
  test("reopens + re-decodes the containing GOP with bounded latency", async ({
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
    // Fixture sanity: the hardcoded GOP layout / frame count below assumes
    // the exact fixture — fail fast if a regenerated one differs.
    await expect(page.locator("#info")).toContainText(`Frame 1 / ${TOTAL_FRAMES}`, {
      timeout: 10_000,
    });

    // ── Case 1: within-GOP backward scrub (typical) ─────────────────────
    const within: number[] = [];
    const withinOpen: Array<number | null> = [];
    for (let i = 0; i < 3; i++) {
      const { totalMs, openMs } = await measureBackwardScrub(
        page,
        WITHIN_GOP.from,
        WITHIN_GOP.to,
        gopLines,
      );
      within.push(totalMs);
      withinOpen.push(openMs);
    }
    const withinMax = Math.max(...within);

    // ── Case 2: full-GOP re-decode (worst case) ─────────────────────────
    const full: number[] = [];
    const fullOpen: Array<number | null> = [];
    for (let i = 0; i < 3; i++) {
      const { totalMs, openMs } = await measureBackwardScrub(
        page,
        FULL_GOP.from,
        FULL_GOP.to,
        gopLines,
      );
      full.push(totalMs);
      fullOpen.push(openMs);
    }
    const fullMax = Math.max(...full);

    // eslint-disable-next-line no-console
    console.log(
      `[zm-scrub] within-GOP (750→520): [${within.join(", ")}] ms (max ${withinMax}, ` +
        `open-only ${withinOpen.join(", ")}) · full-GOP (770→764): [${full.join(", ")}] ms ` +
        `(max ${fullMax}, open-only ${fullOpen.join(", ")})`,
    );

    // Every measured scrub must have actually reopened a GOP — otherwise
    // the timing is a cache hit, not the designed trade-off.
    for (const open of [...withinOpen, ...fullOpen]) {
      expect(open, `expected a [zm-gop] open blk# line per scrub`).not.toBeNull();
    }

    // Within-GOP re-decode of ~11 frames must stay well under a second.
    expect(withinMax, `within-GOP scrub max ${withinMax} ms`).toBeLessThan(WITHIN_GOP_MAX_MS);
    // Full-GOP re-decode of 255 frames: the design's ~quarter-second case,
    // bounded well above the expected figure to catch gross regressions.
    expect(fullMax, `full-GOP scrub max ${fullMax} ms`).toBeLessThan(FULL_GOP_MAX_MS);
  });
});
