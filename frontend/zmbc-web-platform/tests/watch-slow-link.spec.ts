/**
 * Slow-link fallback, end to end in a real browser: the player measures a link
 * too slow to stream, downloads the file instead of stalling, and — the point
 * of the store — does not download it a second time when the page is reloaded.
 *
 * The throttle is applied where the bytes reach the page: each response is
 * delayed by the time its bytes would take at `LINK_BPS`, so the timing the
 * player measures with `performance.now()` is the transfer time a slow
 * connection produces, not a mocked clock. Media stays same-origin on purpose:
 * the page's CSP restricts `connect-src`, so a genuinely slow server on another
 * origin would be blocked before any transfer and the spec would be measuring
 * the CSP, not the link.
 *
 * The fixture is `tiny_opus_8gops.zmbc` — 16x16 RGB555, 30 frames, 8 GOPs,
 * 0.5 s — padded past the first-chunk window. That is what makes the decision
 * reachable: the 54 KB file fits in one read, and a file with nothing left to
 * stream is correctly judged viable at any speed.
 */
import { test, expect, type Page } from "@playwright/test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = fileURLToPath(new URL(".", import.meta.url));

const FIXTURE = readFileSync(resolve(__dirname, "fixtures", "tiny_opus_8gops.zmbc"));

/** Larger than the first-chunk window, so streaming has work left to do. */
const PADDED_BYTES = 6 * 1024 * 1024;

/** Rate the link delivers. Deliberately below this file's average bitrate:
 *  6 MiB over a 0.5 s clip is ~12 MB/s. */
const LINK_BPS = 1024 * 1024;

/** Path the watch page loads its media from (same-origin, so CSP allows it). */
const MEDIA_PATH = "/slow.zmbc";

/** The first chunk may be extended to the fetch policy's span; a reload must
 *  still move far less than the whole file. */
const MAX_RELOAD_BYTES = 4 * 1024 * 1024;

/** The fixture with a zero-filled tail — legal for the reader, which only
 *  touches the GOP spans its at-start index names. */
function paddedFixture(): Buffer {
  const out = Buffer.alloc(PADDED_BYTES);
  FIXTURE.copy(out);
  return out;
}

interface MediaRequest {
  range: string | null;
  bytes: number;
}

/** Serve the media at `rateBps`, logging what actually crossed the wire. */
async function serveThrottled(
  page: Page,
  body: Buffer,
  rateBps: number,
): Promise<MediaRequest[]> {
  const log: MediaRequest[] = [];
  await page.route(
    (u) => u.pathname === MEDIA_PATH,
    async (route) => {
      const range = route.request().headers()["range"] ?? null;
      const m = range ? /^bytes=(\d+)-(\d*)$/.exec(range) : null;
      const start = m ? Number(m[1]) : 0;
      const end = m?.[2] ? Math.min(Number(m[2]), body.length - 1) : body.length - 1;
      const slice = body.subarray(start, end + 1);
      log.push({ range, bytes: slice.length });

      await new Promise((done) => setTimeout(done, (slice.length / rateBps) * 1000));
      await route.fulfill({
        status: m ? 206 : 200,
        contentType: "application/octet-stream",
        headers: {
          ...(m ? { "Content-Range": `bytes ${start}-${end}/${body.length}` } : {}),
          "Content-Length": String(slice.length),
          "Accept-Ranges": "bytes",
        },
        body: slice,
      });
    },
  );
  return log;
}

/** Bytes the log says were served. */
function served(log: MediaRequest[]): number {
  return log.reduce((total, entry) => total + entry.bytes, 0);
}

test("a slow link downloads once, and a reload replays the stored copy", async ({ page }) => {
  test.setTimeout(180_000);
  const log = await serveThrottled(page, paddedFixture(), LINK_BPS);

  await page.goto(`/watch?url=${MEDIA_PATH}`);

  // The decision is taken on the first chunk — one request the player makes
  // anyway. The popup names the measured rate.
  await expect(page.locator("#error-popup")).toContainText(/too slow to stream/, {
    timeout: 90_000,
  });
  // Full-file mode: a range-streaming load reports "streaming" instead.
  await expect(page.locator("#app")).toHaveAttribute("data-state", "loaded", {
    timeout: 90_000,
  });

  // The local copy really decodes: frames advance under play.
  await page.locator("#play").click();
  await expect(page.locator("#info")).not.toHaveAttribute("data-frame", "0", {
    timeout: 30_000,
  });

  // Exactly one plain GET — the whole object, fetched once.
  expect(log.filter((entry) => entry.range === null)).toHaveLength(1);

  // And it was kept: the store holds this URL.
  const stored = await page.evaluate(async (dbName) => {
    const db = await new Promise<IDBDatabase>((done, fail) => {
      const request = indexedDB.open(dbName);
      request.onsuccess = () => done(request.result);
      request.onerror = () => fail(request.error);
    });
    const keys = await new Promise<IDBValidKey[]>((done, fail) => {
      const request = db.transaction("files", "readonly").objectStore("files").getAllKeys();
      request.onsuccess = () => done(request.result);
      request.onerror = () => fail(request.error);
    });
    db.close();
    return keys.map(String);
  }, "zmbc-stream-cache");
  // The watch view keys the download by the URL it was handed (the query param).
  expect(stored).toContain(MEDIA_PATH);

  const servedFirstLoad = served(log);

  // ── Reload: same slow link, no second download ─────────────────────────
  await page.reload();
  await expect(page.locator("#app")).toHaveAttribute("data-state", "loaded", {
    timeout: 90_000,
  });
  await expect(page.locator(".toast")).toContainText(/downloaded earlier/, {
    timeout: 15_000,
  });
  await page.locator("#play").click();
  await expect(page.locator("#info")).not.toHaveAttribute("data-frame", "0", {
    timeout: 30_000,
  });

  expect(
    log.filter((entry) => entry.range === null),
    "the reload fetched the whole file again instead of using the stored copy",
  ).toHaveLength(1);
  expect(
    served(log) - servedFirstLoad,
    "the reload moved as many bytes as a full download",
  ).toBeLessThan(MAX_RELOAD_BYTES);
});
