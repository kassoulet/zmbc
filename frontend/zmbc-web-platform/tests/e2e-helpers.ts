/**
 * Shared helpers for the streaming e2e specs (`audio-boundary-glitch`,
 * `decoded-residency`, `backward-scrub-latency`).
 *
 * The three specs share the same scaffolding: read a real `.zmbc` fixture
 * from the gitignored catalog media dir, intercept `*.zmbc` requests with
 * Range support so the streaming path is exercised, and drive the watch
 * page's scrubber. Centralised here so the measurement logic in each spec
 * stays the only thing that differs.
 */

import { existsSync, readFileSync } from "fs";
import { resolve } from "path";
import { fileURLToPath } from "url";
import { expect } from "@playwright/test";

const __dirname = fileURLToPath(new URL(".", import.meta.url));

/** CRC-32C (Castagnoli), bitwise — the `.zmbc` chunk checksum. */
export function crc32c(bytes: Uint8Array): number {
  let crc = 0xffffffff;
  for (const byte of bytes) {
    crc ^= byte;
    for (let k = 0; k < 8; k++) crc = crc & 1 ? (crc >>> 1) ^ 0x82f63b78 : crc >>> 1;
  }
  return (crc ^ 0xffffffff) >>> 0;
}

/** Recompute the header chunk CRC (bytes 8..12, over bytes 12..44) after a
 *  test patches header fields of a chunked `.zmbc` in place. The player
 *  verifies it and rejects a patched header whose CRC was left stale. */
export function fixHeaderCrc(buf: Buffer): Buffer {
  buf.writeUInt32LE(crc32c(buf.subarray(12, 44)), 8);
  return buf;
}

/** Absolute path of a fixture in the catalog media dir (gitignored). */
function mediaFixturePath(name: string): string {
  return resolve(__dirname, "../../../../lowres-platform/catalog-sync/data/media", name);
}

/**
 * Read a media fixture, failing with the regeneration hint instead of a raw
 * ENOENT when a fresh checkout lacks the generated file.
 */
export function loadMediaFixture(name: string, regenHint: string): Buffer {
  const path = mediaFixturePath(name);
  if (!existsSync(path)) {
    throw new Error(`fixture missing: ${path}\n${regenHint}`);
  }
  return readFileSync(path);
}

/**
 * Intercept `*.zmbc` requests and answer Range headers with real 206
 * partial responses (a whole-file 200 is refused by the player's remote
 * reader, so this is required to exercise the streaming path).
 */
export async function serveZmbcWithRangeSupport(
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

/** Move the watch page's scrubber to `frame` and wait for it to render. */
export async function seekToFrame(
  page: import("@playwright/test").Page,
  frame: number,
  totalFrames: number,
): Promise<void> {
  await page.evaluate((f) => {
    const s = document.getElementById("scrubber") as HTMLInputElement | null;
    if (!s) throw new Error("scrubber not found");
    s.value = String(f);
    s.dispatchEvent(new Event("input", { bubbles: true }));
  }, frame);
  // The watch page shows time (M:SS) — `#info` carries the exact position
  // in `data-frame`. Fall back to the old text form for legacy callers.
  await expect(page.locator(`#info[data-frame="${frame}"]`)).toBeVisible({
    timeout: 15_000,
  });
}
