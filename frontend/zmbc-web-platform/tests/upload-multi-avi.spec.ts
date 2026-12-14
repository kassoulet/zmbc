/**
 * Several AVIs of different resolutions dropped together become ONE `.zmbc`:
 * joined in file-name order (the drop order here is reversed on purpose), with
 * each file's GOPs carrying that file's own resolution.
 *
 * The AVIs come from ffmpeg's ZMBV encoder (320×240 and 160×120, PCM audio of
 * the same layout), the transcode runs through the real upload page and encode
 * worker, and the downloaded `.zmbc` is read back here: header = the largest
 * size, then the per-GOP sizes from each GOP's lead-in.
 *
 * Because the page runs here with nothing forced (`ZMBC_TRANSCODE_FORCED`
 * unset) and smptebars compresses to a few kbps — far under the AV1 threshold
 * — the same test also pins the portal's **default lossless encoding**: zstd
 * at flat header byte 19 and Opus at byte 20, the settings an upload gets with
 * no operator configuration.
 *
 * A second test forces the AV1 rendition (tiny size budget) and checks the MKV
 * decodes at each file's own size, with the timeline the sum of the parts.
 *
 * Needs ffmpeg. Run: `npx playwright test tests/upload-multi-avi.spec.ts`
 */
import { test, expect } from "@playwright/test";
import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

/** The mocked hosts are outside the app's CSP connect-src. */
test.use({ bypassCSP: true });

function makeAvi(dir: string, name: string, size: string, seconds: number): Buffer {
  const out = join(dir, name);
  execFileSync("ffmpeg", [
    "-y", "-hide_banner", "-loglevel", "error",
    "-f", "lavfi", "-i", `smptebars=size=${size}:rate=10:duration=${seconds}`,
    "-f", "lavfi", "-i", `sine=frequency=440:sample_rate=44100:duration=${seconds}`,
    "-c:v", "zmbv", "-pix_fmt", "bgr0", "-c:a", "pcm_s16le", "-ac", "2", "-shortest", out,
  ]);
  return readFileSync(out);
}

/** GOP sizes in file order: `[frameCount, width, height]` per GOP. */
function readGops(zmbc: Buffer): { gops: Array<[number, number, number]> } {
  const chunkEnd = (at: number) => at + 12 + zmbc.readUInt32LE(at + 4);
  const zidxAt = chunkEnd(0);
  const count = zmbc.readUInt32LE(zidxAt + 12);
  const sizes: number[] = [];
  const frames: number[] = [];
  for (let i = 0; i < count; i++) {
    sizes.push(zmbc.readUInt32LE(zidxAt + 16 + i * 5));
    frames.push(zmbc[zidxAt + 16 + i * 5 + 4]);
  }
  let at = chunkEnd(zidxAt);
  const gops: Array<[number, number, number]> = [];
  for (let i = 0; i < count; i++) {
    // GOP content starts after its 12-byte chunk header; dims at lead-in 0x17/0x19.
    gops.push([frames[i], zmbc.readUInt16LE(at + 12 + 0x17), zmbc.readUInt16LE(at + 12 + 0x19)]);
    at += sizes[i];
  }
  return { gops };
}

test("several AVIs of different sizes join into one multi-resolution .zmbc", async ({ page }) => {
  test.setTimeout(180_000);
  const dir = mkdtempSync(join(tmpdir(), "zmbc-multi-"));
  const big = makeAvi(dir, "a-big.avi", "320x240", 2); // 20 frames
  const small = makeAvi(dir, "b-small.avi", "160x120", 3); // 30 frames

  // `#/upload` is a signed-in view (the Worker refuses an unauthenticated
  // presign), so give the page a mock session before it loads.
  await page.addInitScript(() => {
    sessionStorage.setItem(
      "zmbc-mock-user",
      JSON.stringify({ id: "user_x", name: "Tester", username: "t@x.test", email: "t@x.test", avatar: "👤" }),
    );
  });

  await page.goto("/upload");
  await page.waitForLoadState("networkidle");
  await expect(page.locator("#upload-status")).toContainText("Drop a .zmbc, .avi or .mkv file to begin", {
    timeout: 30_000,
  });

  // Reverse order on purpose: the page joins by file name.
  await page.locator("#upload-file-input").setInputFiles([
    { name: "b-small.avi", mimeType: "video/x-msvideo", buffer: small },
    { name: "a-big.avi", mimeType: "video/x-msvideo", buffer: big },
  ]);

  await expect(page.locator("#upload-transcode-btn")).toBeEnabled({ timeout: 30_000 });
  await expect(page.locator("#upload-status")).toContainText("2 AVI files will be joined in name order");
  await expect(page.locator("#upload-status")).toContainText("320×240, 160×120");
  await expect(page.locator("#upload-status")).toContainText("50 frames");
  await expect(page.locator("#upload-file-list")).toBeVisible();
  await expect(page.locator("#upload-file-list")).toContainText("a-big.avi");
  await expect(page.locator("#upload-file-list")).toContainText("b-small.avi");
  await expect(page.locator("#upload-file-list")).toContainText("320×240");
  await expect(page.locator("#upload-file-list")).toContainText("160×120");

  await page.locator("#upload-transcode-btn").click();
  await expect(page.locator("#upload-progress-text")).toContainText("Transcode complete!", { timeout: 120_000 });
  await expect(page.locator("#upload-download-btn")).toBeVisible();

  const [download] = await Promise.all([
    page.waitForEvent("download"),
    page.locator("#upload-download-btn").click(),
  ]);
  const zmbc = readFileSync((await download.path())!);

  const { gops } = readGops(zmbc);
  // gop_size 255 → one GOP per file, 320×240 first (name order), then 160×120.
  expect(gops).toEqual([
    [20, 320, 240],
    [30, 160, 120],
  ]);
  // Header (after the 12-byte chunk header: u16 version, u16 width, u16 height): largest size.
  expect([zmbc.readUInt16LE(12 + 2), zmbc.readUInt16LE(12 + 4)]).toEqual([320, 240]);

  // ── The portal's default encoding ─────────────────────────────────
  // Nothing forced this run, so these bytes are what an upload gets by
  // default: zstd (`0x01` at header content 0x07 → flat 12 + 7) with Opus
  // (`0x03` at content 0x08 → flat 12 + 8). FLAC/PCM would fail the second
  // assertion, and zlib the first — the delivery-grade settings must not
  // creep back into the upload path.
  expect(zmbc[12 + 0x07]).toBe(0x01); // compression: zstd
  expect(zmbc[12 + 0x08]).toBe(0x03); // audio codec: Opus
  // Opus is always stored at 48 kHz (the source fixture is 44.1 kHz, so a
  // FLAC/PCM header — which keeps the source rate — fails here too).
  expect(zmbc.readUInt32LE(12 + 0x0b)).toBe(48_000);
});

test("several AVIs become one AV1 MKV with each file's own size", async ({ page }) => {
  test.setTimeout(240_000);
  const dir = mkdtempSync(join(tmpdir(), "zmbc-multi-av1-"));
  const big = makeAvi(dir, "a-big.avi", "320x240", 2);
  const small = makeAvi(dir, "b-small.avi", "160x120", 3);

  await page.addInitScript(() => {
    const fixed = (name: string, value: unknown) =>
      Object.defineProperty(window as any, name, { value, writable: false, configurable: false });
    fixed("ZMBC_API_BASE_URL", "https://api.example");
    fixed("ZMBC_AV1_ENCODE", "1"); // opt in to the browser AV1 rendition
    fixed("ZMBC_AV1_BUDGET_BYTES", 1024); // any .zmbc is over it → AV1 rendition
    sessionStorage.setItem(
      "zmbc-mock-user",
      JSON.stringify({ id: "user_x", name: "Tester", username: "t@x.test", email: "t@x.test", avatar: "👤" }),
    );
  });
  let uploaded: Buffer | null = null;
  /** Every presign request body, so the retained-source grants are visible. */
  const presigns: Array<Record<string, unknown>> = [];
  /** PUTs that reached the sidecar URL, with the type they were signed for. */
  const sidecars: Array<{ type: string; size: number }> = [];
  const KEY = "lowres-stream/u/user_x/abc-a-big.mkv";
  await page.route("https://api.example/**", async (route) => {
    const path = new URL(route.request().url()).pathname;
    const body = (route.request().postDataJSON?.() ?? {}) as Record<string, unknown>;
    const json = (o: unknown) => route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify(o) });
    if (path === "/api/presign-upload") {
      presigns.push(body);
      const isVideo = String(body.content_type) === "video/x-matroska";
      return json({
        url: isVideo ? "https://r2.example/rendition" : "https://r2.example/sidecar",
        method: "PUT", key: KEY, headers: { "Content-Type": String(body.content_type) },
      });
    }
    if (path === "/api/auth/me") return json({ id: "user_x", name: "Tester", email: "t@x.test", admin: false });
    if (path === "/api/upload-complete") return json({ key: KEY, width: 320, height: 240, duration_ms: 5000, catalogued: true });
    return route.fulfill({ status: 404, body: "" });
  });
  await page.route("https://r2.example/**", async (route) => {
    const data = route.request().postDataBuffer();
    const path = new URL(route.request().url()).pathname;
    if (data && path === "/rendition") uploaded = data;
    if (data && path === "/sidecar") {
      sidecars.push({
        type: route.request().headers()["content-type"] ?? "",
        size: data.length,
      });
    }
    await route.fulfill({ status: 200, body: "" });
  });

  await page.goto("/upload");
  await page.waitForLoadState("networkidle");
  await page.locator("#upload-file-input").setInputFiles([
    { name: "b-small.avi", mimeType: "video/x-msvideo", buffer: small },
    { name: "a-big.avi", mimeType: "video/x-msvideo", buffer: big },
  ]);
  await expect(page.locator("#upload-transcode-btn")).toBeEnabled({ timeout: 30_000 });
  // Keeping the source is opt-in (off by default) and lives in the settings
  // panel, which transcoding hides; this spec covers it, so tick it first.
  await page.locator("#upload-keep-source").check();
  await page.locator("#upload-transcode-btn").click();
  await expect(page.locator("#upload-progress-detail")).not.toContainText("NaN");
  await expect(page.locator("#upload-progress-detail")).toContainText("5.0s");
  await expect(page.locator("#upload-status")).toContainText(/AV1 \+ Opus MKV/i, { timeout: 150_000 });
  await expect(page.locator("#upload-start-btn")).toBeEnabled({ timeout: 15_000 });
  await page.locator("#upload-start-btn").click();
  await expect(page.locator("#upload-result-card")).toBeVisible({ timeout: 60_000 });
  await expect(page.locator("#upload-result-title")).toContainText(/AV1 rendition uploaded|Upload complete/i, {
    timeout: 60_000,
  });
  expect(uploaded).not.toBeNull();

  // ── The capture is kept beside the rendition ────────────────────────
  // Opted in above: one presign per part, signed as `video/x-msvideo` with
  // `kind: 'source'`, then one PUT of the original bytes each — in join order
  // (a-big before b-small), which is what a later re-encode feeds on.
  const sourceGrants = presigns.filter((b) => b.content_type === "video/x-msvideo");
  expect(sourceGrants.map((b) => [b.kind, b.part, b.parts])).toEqual([
    ["source", 1, 2],
    ["source", 2, 2],
  ]);
  expect(sourceGrants.map((b) => b.file_size)).toEqual([big.length, small.length]);
  // The AVIF grid/poster and the JSON report ride the same sidecar URL here,
  // so keep only the capture PUTs — same order as the grants.
  expect(sidecars.filter((s) => s.type === "video/x-msvideo")).toEqual([
    { type: "video/x-msvideo", size: big.length },
    { type: "video/x-msvideo", size: small.length },
  ]);

  const mkv = join(dir, "out.mkv");
  writeFileSync(mkv, uploaded!);
  const probe = JSON.parse(
    execFileSync("ffprobe", ["-v", "error", "-select_streams", "v:0", "-show_entries",
      "frame=width,height,pts_time", "-of", "json", mkv]).toString(),
  );
  const runs = (probe.frames as any[]).reduce((acc: Array<[string, number]>, f) => {
    const k = `${f.width}x${f.height}`;
    if (!acc.length || acc[acc.length - 1][0] !== k) acc.push([k, 0]);
    acc[acc.length - 1][1]++;
    return acc;
  }, []);
  expect(runs).toEqual([["320x240", 20], ["160x120", 30]]);
  const last = Number(probe.frames[probe.frames.length - 1].pts_time);
  expect(last).toBeGreaterThan(4.8); // 2 s + 3 s − one frame
  expect(last).toBeLessThan(5.1);
});
