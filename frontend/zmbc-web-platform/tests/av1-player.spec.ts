/**
 * The AV1 player end-to-end in a real browser: `/player?url=…` on a Matroska
 * AV1 + Opus rendition, demuxed in the page and decoded by WebCodecs.
 *
 * This is the only place the real `VideoDecoder` runs, so it is the only place
 * that can answer the questions the unit tests cannot:
 *
 *   - does the AV1 riff actually decode and reach the canvas?
 *   - does a seek land on the target frame?
 *   - are the requests byte-bounded ranges rather than whole-file reads — the
 *     property the whole option-C design exists to keep (AV1.md §4.3)?
 *   - does the `<video>` handover actually happen when WebCodecs is absent?
 *
 * The rendition is served by a `Range`-aware route from the committed fixture
 * `zmbc/testdata/av1/av1-opus.mkv` (320×240, 10 fps, 1 s, AV1 Main + mono
 * Opus), so no server or catalogue is involved.
 *
 * @probe chromium: WebCodecs `VideoDecoder` with software AV1 (dav1d). The
 *   other engines run only `browser-matrix.spec.ts` (see playwright.config.ts).
 */
import { expect, test, type Page } from "@playwright/test";
import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const AV1_DIR = path.join(
  path.dirname(fileURLToPath(import.meta.url)),
  "..",
  "..",
  "..",
  "testdata",
  "av1",
);
const FIXTURE = readFileSync(path.join(AV1_DIR, "av1-opus.mkv"));
/** 3 s, a keyframe every second, four clusters and a real `Cues` index — so a
 *  seek to 2.5 s has three keyframe clusters before it to skip. */
const INDEXED_FIXTURE = readFileSync(path.join(AV1_DIR, "av1-opus-indexed.mkv"));

interface RangeLog {
  ranges: { start: number; end: number | null; bytes: number }[];
}

/** Served from `tests/`, so the page's own URL can never be mistaken for it. */
const RENDITION_PATH = "/fixtures/av1-rendition.mkv";
const FALLBACK_PATH = "/fixtures/av1-fallback.mkv";

/**
 * Serve the fixture at `pathname` with real `Range` semantics, recording every
 * span the player asked for. The byte accounting is the point: an open-ended
 * range (`bytes=N-`) is what the `<video>` path does and what this design must
 * not.
 *
 * The matcher is a path predicate rather than a glob on purpose: the rendition
 * is requested through `/player?url=/fixtures/av1-rendition.mkv`, and a glob
 * ending in the file name matches that *document* navigation too, replacing the
 * whole SPA with the video file (rather than testing the player).
 */
async function serveRendition(
  page: Page,
  pathname: string,
  log: RangeLog,
  bytes: Buffer = FIXTURE,
): Promise<void> {
  await page.route(
    (url) => url.pathname === pathname,
    async (route) => {
      const header = route.request().headers()["range"];
      if (!header) {
        await route.fulfill({ status: 200, body: bytes });
        return;
      }
      const match = header.match(/bytes=(\d+)-(\d*)/);
      if (!match) {
        await route.fulfill({ status: 416, body: "" });
        return;
      }
      const start = parseInt(match[1], 10);
      const end = match[2] ? parseInt(match[2], 10) : bytes.length - 1;
      const slice = bytes.subarray(start, end + 1);
      log.ranges.push({ start, end: match[2] ? end : null, bytes: slice.length });
      await route.fulfill({
        status: 206,
        contentType: "video/x-matroska",
        headers: {
          "Content-Range": `bytes ${start}-${end}/${bytes.length}`,
          "Content-Length": String(slice.length),
          "Accept-Ranges": "bytes",
        },
        body: slice,
      });
    },
  );
}

const scrubberValue = (page: Page): Promise<number> =>
  page.evaluate(() => Number((document.getElementById("scrubber") as HTMLInputElement).value));

/** Drag the scrubber to `seconds` and release, as a user would. */
async function scrubTo(page: Page, seconds: number): Promise<void> {
  await page.evaluate((value) => {
    const s = document.getElementById("scrubber") as HTMLInputElement;
    s.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true }));
    s.value = String(value);
    s.dispatchEvent(new Event("input", { bubbles: true }));
    s.dispatchEvent(new Event("change", { bubbles: true }));
  }, Math.round(seconds * 1000));
}

test.describe("AV1 rendition in /player", () => {
  test("decodes a Matroska AV1 + Opus file with WebCodecs and keeps every request a bounded span", async ({
    page,
  }) => {
    const log: RangeLog = { ranges: [] };
    await serveRendition(page, RENDITION_PATH, log);
    await page.goto(`/player?url=${RENDITION_PATH}`);

    // The route picked the AV1 view, and the engine read the stream's own
    // configuration out of the file rather than being told what to expect.
    await expect(page.locator("#status-text")).toContainText("AV1 in WebCodecs");
    // The codec string the engine derived from the file's own av1C record.
    await expect(page.locator("#res-info")).toContainText("av01.0.00M.08");
    await expect(page.locator("#res-info")).toContainText("320×240");
    await expect(page.locator("#res-info")).toContainText("Opus");
    await expect(page.locator("#av1-fallback")).toBeHidden();

    // The controls this view shares with the `.zmbc` player are wired to the
    // template it renders. `check-element-ids.sh` skips this file (its template
    // is not `const TEMPLATE`), so the browser is where that gets checked: an
    // id the view queries but the template lacks would leave a dead control.
    await expect(page.locator("#sel-scale")).toBeVisible();
    await expect(page.locator("#s-volume")).toBeVisible();
    await expect(page.locator("#btn-fullscreen")).toBeVisible();
    expect(
      await page.evaluate(
        () => (document.getElementById("sel-scale") as HTMLSelectElement).options.length,
      ),
    ).toBeGreaterThan(1);

    // A real decode: the position only moves when a frame has been uploaded.
    await page.click("#btn-play");
    await expect.poll(() => scrubberValue(page), { timeout: 30_000 }).toBeGreaterThan(100);

    // Every request is a bounded span with an explicit end: this is the
    // difference between our own fetch layer and the browser's, and the reason
    // a seek costs the span we choose instead of 21–29 % of the object.
    expect(log.ranges.length).toBeGreaterThan(0);
    for (const range of log.ranges) expect(range.end).not.toBeNull();
    const fetched = log.ranges.reduce((sum, r) => sum + r.bytes, 0);
    expect(fetched).toBeLessThanOrEqual(FIXTURE.length * 3);
  });

  test("seeks to the target frame, re-reading from a cluster boundary", async ({ page }) => {
    const log: RangeLog = { ranges: [] };
    await serveRendition(page, RENDITION_PATH, log);
    await page.goto(`/player?url=${RENDITION_PATH}`);
    await expect(page.locator("#status-text")).toContainText("AV1 in WebCodecs");
    await page.click("#btn-play");
    await expect.poll(() => scrubberValue(page), { timeout: 30_000 }).toBeGreaterThan(100);
    await page.click("#btn-play"); // pause, so only the seek moves the position

    const before = log.ranges.length;
    await scrubTo(page, 0.5);
    // 0.5 s is exactly a frame boundary in this fixture (10 fps), so a seek
    // that landed on the target presents the frame at 500 ms — and one that
    // left the position at the old value, or that dragged it forward to the
    // end, would not.
    await expect.poll(() => scrubberValue(page), { timeout: 30_000 }).toBe(500);
    expect(log.ranges.length).toBeGreaterThan(before);
  });

  test("seeks straight to the keyframe cluster the file's Cues index names", async ({ page }) => {
    const log: RangeLog = { ranges: [] };
    await serveRendition(page, RENDITION_PATH, log, INDEXED_FIXTURE);
    await page.goto(`/player?url=${RENDITION_PATH}`);
    await expect(page.locator("#status-text")).toContainText("AV1 in WebCodecs");
    await page.click("#btn-play");
    await expect.poll(() => scrubberValue(page), { timeout: 30_000 }).toBeGreaterThan(100);
    await page.click("#btn-play"); // pause: only the seek may move the position

    const before = log.ranges.length;
    await scrubTo(page, 2.5);
    // The rendition has a keyframe on each whole second, and 2.5 s is between
    // two frames, so landing on 2.5 s means a frame at 2.5 s was decoded and
    // uploaded — which only happens after the 2.0 s keyframe.
    await expect.poll(() => scrubberValue(page), { timeout: 30_000 }).toBe(2500);

    // The resume read happened in the last third of the file: the player took
    // the cue's cluster rather than walking the three clusters before it. A
    // linear resume would start its first read at the cluster data's first
    // byte, near the top of the file.
    const after = log.ranges.slice(before);
    expect(after.length).toBeGreaterThan(0);
    expect(Math.min(...after.map((range) => range.start))).toBeGreaterThan(
      INDEXED_FIXTURE.length / 2,
    );
  });

  test("hands the file to <video> when the browser has no WebCodecs video", async ({ page }) => {
    await page.addInitScript(() => {
      // Simulates Safari on a device with no AV1 hardware decoder: `VideoDecoder`
      // is simply not there, and no JavaScript can substitute for it.
      delete (window as unknown as Record<string, unknown>).VideoDecoder;
    });
    const log: RangeLog = { ranges: [] };
    await serveRendition(page, FALLBACK_PATH, log);
    await page.goto(`/player?url=${FALLBACK_PATH}`);

    await expect(page.locator("#av1-fallback")).toBeVisible();
    await expect(page.locator("#av1-fallback")).toHaveAttribute("src", FALLBACK_PATH);
    await expect(page.locator("#status-text")).toContainText("Playing natively");
    await expect(page.locator("#canvas")).toBeHidden();
    await expect(page.locator("#scrubber")).toBeDisabled();
  });

  test("leaves a .zmbc URL on the .zmbc player", async ({ page }) => {
    // The route splits on the container, so a URL that is not EBML must land
    // back on the existing player untouched. A 404 stands in for "not ours to
    // play": what matters is which view mounted.
    await page.route(
      (url) => url.pathname === "/fixtures/capture.zmbc",
      (route) => route.fulfill({ status: 404, body: "" }),
    );
    await page.goto("/player?url=/fixtures/capture.zmbc");

    // The simple player's load section only exists in its own template.
    await expect(page.locator("#url-input")).toBeVisible();
    await expect(page.locator("#av1-fallback")).toHaveCount(0);
  });
});
