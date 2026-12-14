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

/** Absolute path of a real-capture fixture. These are not in the repo: point
 *  `ZMBC_E2E_MEDIA_DIR` at a directory holding them (measurement specs only;
 *  CI skips those). */
function mediaFixturePath(name: string): string {
  const dir = process.env.ZMBC_E2E_MEDIA_DIR;
  if (!dir) {
    throw new Error(`fixture ${name}: set ZMBC_E2E_MEDIA_DIR to the directory holding it`);
  }
  return resolve(dir, name);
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
  // Match the pathname, not the raw URL: a `**/*.zmbc` glob also matches the
  // *page* URL when a spec passes the media path in the query
  // (`/watch?url=/media/x.zmbc`). The navigation itself would then be
  // fulfilled with the binary body and the browser downloads the page
  // ("page.goto: Download is starting") instead of rendering the watch view.
  await page.route((u) => u.pathname.endsWith(".zmbc"), async (route) => {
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

// ── Catalog / mock-auth helpers (route-intercepted specs) ───────────────

/** Mock identity the dev-only mock auth reads from sessionStorage. */
export const MOCK_USER = {
  id: "user_editor_1",
  name: "Editor User",
  username: "editor",
  email: "editor@zmbc.test",
  avatar: "✏️",
};

/** A Worker catalog row (bucket-relative `object_key`/`thumbnail`). */
export function catalogEntry(over: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    id: "vid1",
    object_key: "lowres-stream/u/x/demo.zmbc",
    status: "ready",
    size: 1000,
    moderated: false,
    catalog_version: 1,
    title: "Demo",
    featured: false,
    visibility: "public",
    ...over,
  };
}

/** Serve `entries` for `GET /api/catalog` (the `?all=1` browse load and the
 *  `?key=`/`?id=` single lookups). Not the per-key PATCH path. */
export async function mockCatalog(
  page: import("@playwright/test").Page,
  entries: Record<string, unknown>[],
): Promise<void> {
  await page.route(
    (u) => u.pathname === "/api/catalog",
    (route) =>
      route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify({
          entries,
          total: entries.length,
          limit: 200,
          offset: 0,
          catalog_version: 1,
        }),
      }),
  );
}

/** Make the SPA talk to a same-origin Worker API (set before every load). */
export async function useSameOriginApi(page: import("@playwright/test").Page): Promise<void> {
  await page.addInitScript(() => {
    (window as any).ZMBC_API_BASE_URL = location.origin;
  });
}
