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
 * default GOP size; this spec measures the real figure end-to-end — at
 * BOTH the 255-frame GOP encode and a 128-frame re-GOP of the same content
 * (smaller GOPs should cut the full-GOP re-decode roughly in half, since
 * only the containing GOP's frames are re-decoded).
 *
 * Measurement: while PAUSED, position the scrubber at `from`, then scrub
 * backward to `to` and time the `input` event → `#info` update. `#info`
 * shows time (M:SS) now, so the exact position is read from its
 * `data-frame` attribute — written by `showFrame` only after
 * `decodeFrameAt` — the full reopen + re-decode — has completed. The
 * timing runs inside the page with `performance.now()` + a rAF poll on
 * `#info`, so the recorded figures are free of the test harness's polling
 * granularity. Two cases per fixture:
 *
 *   1. **Within-GOP (typical):** same GOP, ~13 frames re-decoded past the
 *      keyframe. Expect tens of ms.
 *   2. **Full-GOP re-decode (worst case):** scrub from just inside the
 *      next GOP back to THIS GOP's last frame — re-decodes the entire
 *      containing GOP from its keyframe. This is the design's
 *      "~quarter second" case, scaling with GOP size (255 vs 128 frames).
 *   3. **Scene-boundary (hybrid only, vs gop255 baseline):** scrub into
 *      the frames right after a loop boundary. The hybrid's forced
 *      keyframe there makes this re-decode a handful of frames, where
 *      gop255 re-decodes ~210 frames from the previous keyframe — the
 *      measured payoff of `--force-keyframe` alignment.
 *
 * Fixture-specific targets (GOP layout is hardcoded per fixture):
 *   - gop255 (`astral_blur_004.zmbc`, 255-frame GOPs):
 *     within 750 → 520 (GOP 2 = 510..764, 11 frames); full 770 → 764
 *     (re-decodes all 255 frames of GOP 2); boundary 740 → 720 (GOP 2 =
 *     510..764, re-decodes 510..720 = 210 frames).
 *   - gop128 (`astral_blur_004_g128.zmbc`, 128-frame GOPs): within
 *     380 → 268 (GOP 2 = 256..383, 13 frames); full 384 → 383 (re-decodes
 *     all 128 frames of GOP 2).
 *   - hybrid (`astral_blur_004_hybrid.zmbc`, 255-frame interval with
 *     `--force-keyframe 715 1430 2145` re-aligning the keyframes to the
 *     4×-loop boundaries; the keyframe-interval restart means the SAME 12
 *     keyframes, ~free): within 590 → 520 (GOP 510..714, 10 frames);
 *     full 990 → 969 (GOP 715..969, all 255 frames — worst case
 *     unchanged); boundary 740 → 720 (GOP 715..969, re-decodes
 *     715..720 = 5 frames — the alignment payoff).
 *
 * Each case repeats 3× (mean/max logged); every measured scrub must also
 * produce a fresh `[zm-gop] open blk#…` line (the reopen's own trace, its
 * `ms` = fetch + decompress + open, excluding the batch pulls that reach
 * the target — the `#info` timing covers those) so the test cannot
 * accidentally measure a cache-hit fast path.
 *
 * Fixtures: `astral_blur_004.zmbc` (see decoded-residency.spec.ts header
 * for regeneration; 800×600 @ 70.17 fps, 2860 frames, 255-frame GOPs),
 * `astral_blur_004_g128.zmbc` (re-encode with
 * `zmbc-encoder encode --from-zmbc … --keyframe-interval 128`; same
 * frames, 128-frame GOPs, ~+43 % size on this keyframe-dominated
 * capture), and `astral_blur_004_hybrid.zmbc` (re-encode with
 * `--keyframe-interval 255 --force-keyframe 715 --force-keyframe 1430
 * --force-keyframe 2145`; same 12 keyframes re-aligned to the loop
 * boundaries — measured −1.8 % size, NOT +43 %, because the interval
 * restarts after every GOP).
 *
 * Run with:
 *   npx playwright test tests/backward-scrub-latency.spec.ts
 */

import { test, expect } from "@playwright/test";
import { loadMediaFixture, seekToFrame, serveZmbcWithRangeSupport } from "./e2e-helpers";

/** Both fixtures: 2860 frames @ 70.17 fps (same content, different GOPs). */
const TOTAL_FRAMES = 2860;

/** Generous ceilings (ms): catch gross regressions without flaking. The
 *  expected real figures are ~50-60 ms (within-GOP) and ~400 ms (full-GOP
 *  re-decode at 255 frames) / ~200 ms (at 128 frames) — in-page
 *  `performance.now()` timing, free of harness polling overhead. */
const WITHIN_GOP_MAX_MS = 1_000;
const FULL_GOP_MAX_MS = 2_000;

interface FixtureCase {
  body: Buffer;
  url: string;
  label: string;
  gopFrames: number;
  within: { from: number; to: number };
  full: { from: number; to: number };
  /** Optional scene-boundary scrub (target right after a keyframe). */
  boundary?: { from: number; to: number };
}

const FIXTURES: FixtureCase[] = [
  {
    body: loadMediaFixture(
      "astral_blur_004.zmbc",
      "Regenerate with the commands in decoded-residency.spec.ts's header.",
    ),
    url: "/media/astral_blur_004.zmbc",
    label: "gop255",
    gopFrames: 255,
    // GOP 2 (510..764): 230 frames back, re-decodes 510..520 (11 frames).
    within: { from: 750, to: 520 },
    // GOP 3 start → GOP 2 last frame: re-decodes all 255 frames of GOP 2.
    full: { from: 770, to: 764 },
    // Target 720 sits in GOP 2 (510..764) behind the 16-frame window at
    // 740: re-decodes 510..720 = 210 frames (hybrid baseline for the
    // boundary case).
    boundary: { from: 740, to: 720 },
  },
  {
    body: loadMediaFixture(
      "astral_blur_004_g128.zmbc",
      "Re-encode: zmbc-encoder encode --from-zmbc astral_blur_004.zmbc --keyframe-interval 128",
    ),
    url: "/media/astral_blur_004_g128.zmbc",
    label: "gop128",
    gopFrames: 128,
    // GOP 2 (256..383): 112 frames back, re-decodes 256..268 (13 frames).
    within: { from: 380, to: 268 },
    // GOP 3 start → GOP 2 last frame: re-decodes all 128 frames of GOP 2.
    full: { from: 384, to: 383 },
  },
  {
    body: loadMediaFixture(
      "astral_blur_004_hybrid.zmbc",
      "Re-encode: zmbc-encoder encode --from-zmbc astral_blur_004.zmbc --keyframe-interval 255 --force-keyframe 715 --force-keyframe 1430 --force-keyframe 2145",
    ),
    url: "/media/astral_blur_004_hybrid.zmbc",
    label: "hybrid",
    gopFrames: 255,
    // GOP 510..714: 70 frames back, re-decodes 510..520 (10 frames).
    within: { from: 590, to: 520 },
    // GOP 715..969 start → its last frame: re-decodes all 255 frames.
    full: { from: 990, to: 969 },
    // Target 720 sits in GOP 715..969 (keyframe 715) behind the window at
    // 740: re-decodes 715..720 = 5 frames — the alignment payoff vs the
    // gop255 boundary case's 210 frames.
    boundary: { from: 740, to: 720 },
  },
];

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
  const expected = String(to);

  // `#info` shows time (M:SS), so the poll watches the exact position in
  // `data-frame` instead of the displayed text.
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
        reject(new Error(`#info never reached frame "${expected}" — decode hung?`));
      }, 15_000);
      const check = () => {
        if (done) return; // watchdog already rejected — stop polling
        if (info?.dataset.frame === expected) {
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

for (const fx of FIXTURES) {
  test.describe(`backward-scrub-within-a-GOP latency (sliding-window trade-off, ${fx.label})`, () => {
    test("reopens + re-decodes the containing GOP with bounded latency", async ({
      page,
    }) => {
      test.setTimeout(240_000);

      const gopLines: string[] = [];
      page.on("console", (msg) => {
        const text = msg.text();
        if (text.includes("[zm-gop]")) gopLines.push(text);
      });

      await serveZmbcWithRangeSupport(page, fx.body);
      await page.goto(`/#/watch?url=${fx.url}`);

      await page.waitForLoadState("networkidle");
      // The status bar is gone (replaced by an on-error popup); the watch
      // container's `data-state` is the readiness signal instead.
      await expect(page.locator("#app.watch")).toHaveAttribute("data-state", "streaming", {
        timeout: 60_000,
      });
      // Fixture sanity: the hardcoded GOP layout / frame count below assumes
      // the exact fixture — fail fast if a regenerated one differs. `#info`
      // shows time, so assert the exact position via `data-frame` (0).
      await expect(page.locator("#info[data-frame=\"0\"]")).toBeVisible({
        timeout: 10_000,
      });

      // ── Case 1: within-GOP backward scrub (typical) ─────────────────────
      const within: number[] = [];
      const withinOpen: Array<number | null> = [];
      for (let i = 0; i < 3; i++) {
        const { totalMs, openMs } = await measureBackwardScrub(
          page,
          fx.within.from,
          fx.within.to,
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
          fx.full.from,
          fx.full.to,
          gopLines,
        );
        full.push(totalMs);
        fullOpen.push(openMs);
      }
      const fullMax = Math.max(...full);

      // ── Case 3 (optional): scene-boundary re-decode ─────────────────────
      let boundary: number[] = [];
      let boundaryOpen: Array<number | null> = [];
      let boundaryMax = 0;
      if (fx.boundary) {
        for (let i = 0; i < 3; i++) {
          const { totalMs, openMs } = await measureBackwardScrub(
            page,
            fx.boundary.from,
            fx.boundary.to,
            gopLines,
          );
          boundary.push(totalMs);
          boundaryOpen.push(openMs);
        }
        boundaryMax = Math.max(...boundary);
      }

      // eslint-disable-next-line no-console
      console.log(
        `[zm-scrub] ${fx.label} within-GOP (${fx.within.from}→${fx.within.to}): ` +
          `[${within.join(", ")}] ms (max ${withinMax}, open-only ${withinOpen.join(", ")}) · ` +
          `full-GOP (${fx.full.from}→${fx.full.to}, ${fx.gopFrames} frames): ` +
          `[${full.join(", ")}] ms (max ${fullMax}, open-only ${fullOpen.join(", ")})` +
          (fx.boundary
            ? ` · boundary (${fx.boundary.from}→${fx.boundary.to}): ` +
              `[${boundary.join(", ")}] ms (max ${boundaryMax}, open-only ${boundaryOpen.join(", ")})`
            : ""),
      );

      // Every measured scrub must have actually reopened a GOP — otherwise
      // the timing is a cache hit, not the designed trade-off.
      for (const open of [...withinOpen, ...fullOpen, ...boundaryOpen]) {
        expect(open, `expected a [zm-gop] open blk# line per scrub`).not.toBeNull();
      }

      // Within-GOP re-decode of ~13 frames must stay well under a second.
      expect(withinMax, `within-GOP scrub max ${withinMax} ms`).toBeLessThan(WITHIN_GOP_MAX_MS);
      // Full-GOP re-decode (255 or 128 frames): the design's ~quarter-second
      // case, bounded well above the expected figure to catch gross
      // regressions.
      expect(fullMax, `full-GOP scrub max ${fullMax} ms`).toBeLessThan(FULL_GOP_MAX_MS);
      // Scene-boundary re-decode (≤210 frames at gop255, ≤5 at hybrid)
      // stays within the within-GOP ceiling.
      if (fx.boundary) {
        expect(boundaryMax, `boundary scrub max ${boundaryMax} ms`).toBeLessThan(
          WITHIN_GOP_MAX_MS,
        );
      }
    });
  });
}
