/**
 * The upload path against the REAL stack: the SPA built by `up.sh`, the Worker
 * (`wrangler dev`) on its own D1, and the RustFS bucket behind it. Everything
 * else in this suite mocks at least one of those; this spec mocks none of them,
 * so it is the only test that can catch what a mocked Worker cannot — a
 * presigned URL the browser cannot reach, an upload-complete that cannot read
 * the staged object back, a catalog row whose key points at nothing.
 *
 * Opt-in, because it needs the stack: `./up.sh` (which publishes the SPA on
 * :5173 with `/api` and `/lowres-stream/*` proxied) and its seeded dev admin.
 *
 *   ./up.sh                              # in lowres-platform/
 *   ZMBC_E2E_STACK=1 npx playwright test tests/upload-stack-e2e.spec.ts
 *
 * A run against a stack on another port needs `ZMBC_E2E_PORT`, but that also
 * makes Playwright start its OWN dev server — which has no Worker behind it.
 * Point `ZMBC_API_BASE_URL` at a real API if you do that.
 *
 * The upload is a 54 KiB `.zmbc` fixture (the same one `upload-worker.spec.ts`
 * uses), so the test costs seconds, not an encode. It signs in with the
 * `SEED_DEV_ADMIN` account `up.sh` creates, uploads through the page, then
 * asserts the published bytes and the catalog row — and deletes the video
 * afterwards so a repeat run stays clean.
 */

import { test, expect } from "@playwright/test";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

const FIXTURE = readFileSync(
  fileURLToPath(new URL("./fixtures/tiny_opus_8gops.zmbc", import.meta.url)),
);

/** The account `up.sh` seeds (`DEV_ADMIN_*` overridable). */
const EMAIL = process.env.DEV_ADMIN_EMAIL ?? "dev@lowres.test";
const PASSWORD = process.env.DEV_ADMIN_PASSWORD ?? "devpassword";

interface CatalogEntry {
  object_key: string;
  status: string;
  size: number;
  title: string;
  media_type?: string;
  frame_count?: number;
  gop_count?: number;
}

test.skip(
  process.env.ZMBC_E2E_STACK !== "1",
  "needs the local stack: run ./up.sh in lowres-platform, then ZMBC_E2E_STACK=1 npx playwright test tests/upload-stack-e2e.spec.ts",
);

/** The catalog row for `name`, or undefined while it is not there yet. */
async function catalogEntryFor(
  page: import("@playwright/test").Page,
  name: string,
): Promise<CatalogEntry | undefined> {
  // `fresh` skips the Worker's edge-cache read (the handler caches the
  // listing for 30 s and strips unknown params from the cache key, so a plain
  // poll would keep answering with the pre-upload listing).
  const resp = await page.request.get("/api/catalog?all=1&fresh=1");
  if (!resp.ok()) return undefined;
  const body = (await resp.json()) as { entries?: CatalogEntry[] };
  return body.entries?.find((e) => e.object_key.endsWith(name));
}

test("a signed-in upload through the Worker is catalogued and fetchable", async ({ page }) => {
  test.setTimeout(120_000);
  const base = `http://localhost:${process.env.ZMBC_E2E_PORT ?? 5173}`;

  // ── The stack is really there ──────────────────────────────────────
  const probe = await page.request.get("/api/catalog?all=1");
  expect(
    probe.ok(),
    `no Worker answering at ${base}/api/catalog (HTTP ${probe.status()}). ` +
      `Start the stack with ./up.sh in lowres-platform, and run this spec ` +
      `without ZMBC_E2E_PORT so Playwright reuses the stack's SPA instead of ` +
      `starting its own dev server.`,
  ).toBe(true);

  // ── A real sign-in: the Worker's session cookie ────────────────────
  // The upload is account-gated end to end (presign and upload-complete both
  // check the session), so this is the same cookie the login form sets.
  const login = await page.request.post("/api/auth/login", {
    data: { email: EMAIL, password: PASSWORD },
  });
  expect(
    login.status(),
    `sign-in failed (HTTP ${login.status()}). up.sh seeds ${EMAIL}; ` +
      `override with DEV_ADMIN_EMAIL / DEV_ADMIN_PASSWORD.`,
  ).toBe(200);

  // A unique name keeps repeat runs from colliding on the object key.
  const stem = `stack-e2e-${Date.now()}`;
  const name = `${stem}.zmbc`;
  let uploadedKey: string | undefined;

  try {
    // ── The page, signed in ──────────────────────────────────────────
    await page.goto("/upload");
    // The gate renders instead of the portal when the session is missing.
    await expect(page.locator("#upload-file-input")).toBeVisible({ timeout: 30_000 });

    // ── Upload ───────────────────────────────────────────────────────
    await page.locator("#upload-file-input").setInputFiles({
      name,
      mimeType: "application/octet-stream",
      buffer: FIXTURE,
    });
    await expect(page.locator("#upload-start-btn")).toBeEnabled({ timeout: 30_000 });
    await page.locator("#upload-start-btn").click();
    await expect(page.locator("#upload-result-title")).toHaveText("Upload complete!", {
      timeout: 90_000,
    });

    // ── The catalog row upload-complete wrote ────────────────────────
    await expect
      .poll(async () => (await catalogEntryFor(page, name))?.status, { timeout: 60_000 })
      .toBe("done");
    const entry = (await catalogEntryFor(page, name))!;
    uploadedKey = entry.object_key;
    expect(entry.object_key).toMatch(/^lowres-stream\/u\/[^/]+\/[^/]+\.zmbc$/);
    expect(entry.media_type).toBe("zmbc");
    // The portal title-cases the file name ("Stack E2e …"), so match the
    // unique stamp rather than the raw stem.
    expect(entry.title).toContain(stem.slice("stack-e2e-".length));
    // Counted by upload-complete from the object itself, not supplied by the
    // browser: a size it could not read would be 0 here.
    expect(entry.size).toBeGreaterThan(FIXTURE.length);
    expect(entry.frame_count).toBeGreaterThan(0);
    expect(entry.gop_count).toBeGreaterThan(0);

    // ── The bytes the player would fetch ─────────────────────────────
    // Same-origin path the SPA serves media on (the dev server proxies
    // `/lowres-stream/*` to the bucket).
    const obj = await page.request.get(`/${entry.object_key}`);
    expect(obj.status()).toBe(200);
    const bytes = await obj.body();
    // Published size = uploaded bytes + the META chunk the portal stamps on.
    expect(bytes.length).toBeGreaterThanOrEqual(FIXTURE.length);
    expect(Number(obj.headers()["content-length"])).toBe(bytes.length);
    // The header chunk is untouched by the stamp (META is appended last).
    expect(bytes.subarray(0, 12)).toEqual(FIXTURE.subarray(0, 12));

    // The player opens with a Range request; a host that ignores it serves
    // the whole file and the streaming reader refuses it.
    const ranged = await page.request.get(`/${entry.object_key}`, {
      headers: { Range: "bytes=0-11" },
    });
    expect(ranged.status()).toBe(206);
    expect((await ranged.body()).length).toBe(12);
  } finally {
    // ── Leave the stack as found ─────────────────────────────────────
    // Admin delete moves the object and its sidecars to `trash/` (the Worker's
    // own retention area) and drops the catalog row.
    const key = uploadedKey ?? (await catalogEntryFor(page, name))?.object_key;
    if (key) {
      // A cookie session on a state-changing method is only honoured with an
      // allowlisted Origin — the Worker's CSRF rule. `page.request` is not the
      // browser, so it does not add one; send the page's own origin.
      const del = await page.request.delete(`/api/admin/videos/${encodeURIComponent(key)}`, {
        headers: { Origin: base },
      });
      expect(del.status(), `cleanup delete failed for ${key}`).toBe(200);
      await expect.poll(
        async () => (await catalogEntryFor(page, name)) === undefined,
        { timeout: 15_000 },
      ).toBe(true);
    }
  }
});
