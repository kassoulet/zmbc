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
 * The renditions are served by a `Range`-aware route from the committed
 * fixtures in `zmbc/testdata/av1/` (`av1-opus.mkv` for the basic paths,
 * `av1-opus-indexed.mkv` for a real `Cues` index, `av1-seek-indexed.mkv` for
 * the seek-latency test), so no server or catalogue is involved.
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
/** 20 s, video only, a keyframe per second and twenty clusters: long enough
 *  that walking it to reach its end is the cost the index is meant to avoid. */
const SEEK_FIXTURE = readFileSync(path.join(AV1_DIR, "av1-seek-indexed.mkv"));

interface RangeLog {
  ranges: { start: number; end: number | null; bytes: number }[];
}

/** Served from `tests/`, so the page's own URL can never be mistaken for it. */
const RENDITION_PATH = "/fixtures/av1-rendition.mkv";
const FALLBACK_PATH = "/fixtures/av1-fallback.mkv";

interface ServeOptions {
  /** The rendition to serve; the small AV1 + Opus fixture by default. */
  bytes?: Buffer;
  /**
   * Delay before every response, to stand in for a network round trip. A local
   * `fulfill` answers in ~0 ms, which hides how many *requests* a seek makes —
   * and the request count is exactly what the cue index reduces. Any test that
   * measures seek latency has to set this, or it measures only decode time.
   */
  latencyMs?: number;
}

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
  options: ServeOptions = {},
): Promise<void> {
  const bytes = options.bytes ?? FIXTURE;
  const latencyMs = options.latencyMs ?? 0;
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
      // Logged before the latency below, so a test that takes a request count
      // around an action sees the requests that action *issued*, not the ones
      // still waiting on their response.
      log.ranges.push({ start, end: match[2] ? end : null, bytes: slice.length });
      if (latencyMs > 0) await new Promise((resolve) => setTimeout(resolve, latencyMs));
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

/**
 * Scrub to `seconds` as a user would, and time how long it takes until a frame
 * *after* the target is on screen.
 *
 * `seconds` must not be a frame boundary: `seek()` echoes the target straight to
 * `onTime` (so the scrubber shows it immediately), and only a value past the
 * target proves a frame was decoded and uploaded. Timing starts at the pointer
 * event and ends at that value, so it covers the whole user-visible seek.
 */
async function timeSeek(page: Page, seconds: number, expectMs: number): Promise<number> {
  return page.evaluate(
    async ({ targetSecs, want }) => {
      const scrubber = document.getElementById("scrubber") as HTMLInputElement;
      const start = performance.now();
      scrubber.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true }));
      scrubber.value = String(Math.round(targetSecs * 1000));
      scrubber.dispatchEvent(new Event("input", { bubbles: true }));
      scrubber.dispatchEvent(new Event("change", { bubbles: true }));
      for (;;) {
        if (Number(scrubber.value) === want) return performance.now() - start;
        if (performance.now() - start > 20_000) return -1;
        await new Promise((resolve) => requestAnimationFrame(() => resolve(null)));
      }
    },
    { targetSecs: seconds, want: expectMs },
  );
}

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

    // F1 opens the details overlay with the rendition's own facts, read from
    // the Matroska head rather than assumed from the URL.
    await page.keyboard.press("F1");
    await expect(page.locator("#details-overlay")).toBeVisible();
    await expect(page.locator("#details-overlay")).toContainText("Matroska (AV1 + Opus)");
    await expect(page.locator("#details-overlay")).toContainText("av01.0.00M.08");
    await expect(page.locator("#details-overlay")).toContainText("320 × 240");
    // The other tabs read from the live engine, not placeholders.
    await page.click('.details-tab[data-tab="stream"]');
    await expect(page.locator("#details-overlay")).toContainText("Bounded range requests");
    await page.click('.details-tab[data-tab="performance"]');
    await expect(page.locator("#details-overlay")).toContainText("Frame render");
    // The two numbers that say whether playback kept up, and the plot that
    // shows how full the decoded-ahead buffer was while it did.
    await expect(page.locator("#details-overlay")).toContainText("Dropped frames");
    await expect(page.locator("#details-overlay")).toContainText("Buffer ahead");
    const plot = page.locator("#av1-buffer-plot");
    await expect(plot).toBeVisible();
    expect(await plot.evaluate((el) => (el as HTMLCanvasElement).width)).toBeGreaterThan(0);
    await page.click('.details-tab[data-tab="cache"]');
    await expect(page.locator("#details-overlay")).toContainText("Decoded frames");
    await page.click('.details-tab[data-tab="memory"]');
    await expect(page.locator("#details-overlay")).toContainText("JS heap used");
    await page.keyboard.press("F1");
    await expect(page.locator("#details-overlay")).toBeHidden();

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
    await serveRendition(page, RENDITION_PATH, log, { bytes: INDEXED_FIXTURE });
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

  test("a far seek is fast enough — one cluster read, not the whole file", async ({ page }) => {
    const log: RangeLog = { ranges: [] };
    // A 25 ms round trip: local fulfilment answers instantly, which would make
    // both the indexed and the linear seek look fast. Measured on this fixture
    // (20 s, 20 clusters, an 18.55 s seek) with the same latency: an indexed
    // seek presents its frame in ~60 ms over 2 reads, the same file with its
    // `Cues` entry removed takes ~730 ms over 27. The budget below leaves the
    // indexed path ~6x of headroom for a loaded machine and still fails the
    // linear one.
    const RTT_MS = 25;
    await serveRendition(page, RENDITION_PATH, log, { bytes: SEEK_FIXTURE, latencyMs: RTT_MS });
    await page.goto(`/player?url=${RENDITION_PATH}`);
    await expect(page.locator("#status-text")).toContainText("AV1 in WebCodecs");
    await page.click("#btn-play");
    await expect.poll(() => scrubberValue(page), { timeout: 30_000 }).toBeGreaterThan(100);
    await page.click("#btn-play"); // pause: only the seek may move the position

    const before = log.ranges.length;
    // 18.55 s sits between the frames at 18.5 and 18.6, so 18600 ms on the
    // scrubber (whose unit is milliseconds) means the 18.6 s frame was decoded
    // and is on the canvas.
    const elapsed = await timeSeek(page, 18.55, 18_600);
    expect(elapsed).toBeGreaterThan(0);
    expect(elapsed).toBeLessThan(400);

    // The cause, not just the number: the whole seek costs the clusters at
    // 18 s and 19 s, not the eighteen before them. A seek that walked the file
    // would issue two reads per cluster (~27 measured) and take an order of
    // magnitude longer. (That the first read is deep inside the file is
    // asserted separately, without the injected latency.)
    const after = log.ranges.slice(before);
    expect(after.length).toBeGreaterThan(0);
    expect(after.length).toBeLessThanOrEqual(6);
  });

  // 4:4:4 (profile 1) is what every rendition we encode uses. Chromium decodes
  // it natively; where WebCodecs rejects it (Firefox, Linux WebKit) the player
  // must switch to the wasm dav1d decoder instead of handing the file to <video>.
  test("plays a 4:4:4 rendition, in software where WebCodecs cannot @matrix", async ({
    page,
    browserName,
  }) => {
    const log: RangeLog = { ranges: [] };
    await serveRendition(page, RENDITION_PATH, log, { bytes: readFileSync(path.join(AV1_DIR, "av1-444.mkv")) });
    await page.goto(`/player?url=${RENDITION_PATH}`);

    await expect(page.locator("#res-info")).toContainText("av01.1.");
    await expect(page.locator("#av1-fallback")).toBeHidden();
    // Ask the browser the same question the player asks, so the expected
    // decoder follows the engine and platform rather than the browser's name.
    const codec = /av01\.[0-9A-Za-z.]+/.exec((await page.locator("#res-info").textContent()) ?? "")![0];
    const native = await page.evaluate(async (c) => {
      const vd = (globalThis as any).VideoDecoder;
      if (typeof vd?.isConfigSupported !== "function") return false;
      try {
        const r = await vd.isConfigSupported({ codec: c, codedWidth: 160, codedHeight: 120 });
        return r?.supported !== false;
      } catch {
        return false;
      }
    }, codec);
    if (browserName === "chromium") expect(native).toBe(true);
    await expect(page.locator("#status-text")).toContainText(
      native ? "AV1 in WebCodecs" : "AV1 in dav1d (wasm)",
    );

    const blank = await page.locator("#canvas").screenshot();
    await page.click("#btn-play");
    await expect.poll(() => scrubberValue(page), { timeout: 30_000 }).toBeGreaterThan(100);

    // Frames reached the canvas: it no longer matches the blank first paint.
    expect((await page.locator("#canvas").screenshot()).equals(blank)).toBe(false);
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

test.describe("AV1 rendition in /watch", () => {
  test("plays a catalogued AV1 rendition resolved from its short id", async ({ page }) => {
    // Browse links carry the entry's short id; resolving it returns the `.mkv`
    // object key, which the watch route must hand to the AV1 view rather than
    // to the wasm `.zmbc` decoder.
    await page.addInitScript(() => {
      (window as unknown as Record<string, unknown>).ZMBC_API_BASE_URL = location.origin;
    });
    const rendition = "/lowres-stream/av1-watch.mkv";
    const log: RangeLog = { ranges: [] };
    await serveRendition(page, rendition, log);
    await page.route("**/api/resolve?*", (route) =>
      route.fulfill({ json: { url: rendition } }),
    );

    await page.goto("/watch?v=test-av1");

    await expect(page.locator("#status-text")).toContainText("AV1 in WebCodecs");
    await expect(page.locator("#res-info")).toContainText("320×240");
    // The `.zmbc` player template (URL input, GOP scrubber preview) must not mount.
    await expect(page.locator("#url-input")).toHaveCount(0);
    await expect(page.locator("#watch-thumb-grid")).toHaveCount(0);
    // Same header as the `.zmbc` watch page: a way back, and a title.
    await expect(page.locator("#back")).toBeVisible();
    await expect(page.locator("#watch-title")).toHaveText("av1-watch.mkv");
  });

  test("titles the AV1 view from the catalog row and goes back home", async ({ page }) => {
    await page.addInitScript(() => {
      (window as unknown as Record<string, unknown>).ZMBC_API_BASE_URL = location.origin;
    });
    const rendition = "/lowres-stream/av1-watch.mkv";
    await serveRendition(page, rendition, { ranges: [] });
    await page.route("**/api/resolve?*", (route) =>
      route.fulfill({ json: { url: rendition } }),
    );
    await page.route(
      (u) => u.pathname === "/api/catalog",
      (route) =>
        route.fulfill({
          json: {
            entries: [
              {
                object_key: "lowres-stream/av1-watch.mkv",
                id: "av1-watch",
                title: "Ocean Machine",
                visibility: "public",
              },
            ],
            total: 1,
            limit: 200,
            offset: 0,
            catalog_version: 1,
          },
        }),
    );

    await page.goto("/watch?v=test-av1");

    // The file name is the placeholder; the catalog's production title wins.
    await expect(page.locator("#watch-title")).toHaveText("Ocean Machine");
    await page.locator("#back").click();
    await expect.poll(() => new URL(page.url()).pathname).toBe("/");
  });
});
