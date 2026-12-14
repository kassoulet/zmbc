/**
 * The over-budget AV1 rendition, end to end, in a real browser:
 *
 *   drop a ZMBV + PCM `.avi`
 *   → wasm encodes the `.zmbc`
 *   → the `.zmbc` is over the size budget
 *   → the encode worker encodes AV1 + Opus with WebCodecs — AV1 split across
 *     one worker per GOP — and muxes Matroska
 *   → the `.mkv` uploads through the Worker presign + upload-complete path
 *
 * The budget is forced to 1 KiB so a 4-second fixture trips it; without that
 * the whole path is unreachable from a test (and from most real captures).
 * Four seconds is two 2-second GOPs, so this also exercises the upload page's
 * parallel encoder rather than only its single-threaded fallback. The bytes
 * that reach the object store are then read back and demuxed, so the assertion
 * is on the file a user would actually download — not on the status line.
 *
 * Run: `npx playwright test tests/av1-encode.spec.ts`
 */
import { test, expect, type Page } from "@playwright/test";
import { readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import {
  CLUSTER_ID,
  parseCluster,
  parseMkvHeader,
  parseOpusHead,
  scanElement,
  type MkvHeader,
  type MkvSample,
} from "zmbc-web-player-shared/mkv-demux";
import {
  av1CodecString,
  parseAv1CodecPrivate,
} from "zmbc-web-player-shared/av1-codec";

import { buildScaledAvi } from "./_avi-fixtures";

const AVI = readFileSync(fileURLToPath(new URL("./fixtures/zmbv-pcm.avi", import.meta.url)));

/** A 512×384 capture of a 256×192 framebuffer: a 2× nearest-neighbour zoom. */
const SCALED_AVI = Buffer.from(buildScaledAvi(512, 384, 2, 20));

/** The mocked hosts are outside the app's CSP connect-src. */
test.use({ bypassCSP: true });

function demuxAll(bytes: Uint8Array, header: MkvHeader): MkvSample[] {
  const out: MkvSample[] = [];
  let pos = header.clustersStart;
  while (pos < bytes.length) {
    const element = scanElement(bytes, pos);
    if (!element) break;
    if (element.id === CLUSTER_ID) {
      out.push(
        ...parseCluster(
          bytes.subarray(element.dataStart, element.end),
          element.dataStart,
          header.timestampScaleNs,
        ),
      );
    }
    pos = element.end;
  }
  return out;
}

async function runOverBudgetUpload(page: Page, wasmAv1: boolean) {
  test.setTimeout(240_000);
  if (process.env.DEBUG_AV1) {
    page.on("console", (m) => console.log("[page]", m.type(), m.text()));
    page.on("weberror", (e) => console.log("[weberror]", e.error()));
  }

  await page.addInitScript(() => {
    Object.defineProperty(window as any, "ZMBC_API_BASE_URL", {
      value: "https://api.example",
      writable: false,
      configurable: false,
    });
    // Opt in to the browser AV1 rendition (off by default).
    Object.defineProperty(window as any, "ZMBC_AV1_ENCODE", {
      value: "1",
      writable: false,
      configurable: false,
    });
    // Small enough that the fixture's `.zmbc` is over it, which is what makes
    // the worker produce the AV1 rendition instead of shipping the lossless file.
    Object.defineProperty(window as any, "ZMBC_AV1_BUDGET_BYTES", {
      value: 1024,
      writable: false,
      configurable: false,
    });
  });
  await page.addInitScript(() => {
    sessionStorage.setItem(
      "zmbc-mock-user",
      JSON.stringify({ id: "user_x", name: "Tester", username: "t@x.test", email: "t@x.test", avatar: "👤" }),
    );
  });

  const calls: string[] = [];
  /** Requests for the per-GOP encoder script — one per pool worker. */
  const av1Workers: string[] = [];
  let uploaded: Uint8Array | null = null;
  const avif: Uint8Array[] = [];
  const KEY = "lowres-stream/u/user_x/abc-zmbv-pcm.mkv";

  page.on("request", (req) => {
    if (req.url().includes("av1-encode-worker")) av1Workers.push(req.url());
  });

  await page.route("https://api.example/**", async (route) => {
    const req = route.request();
    const path = new URL(req.url()).pathname;
    const body = (req.postDataJSON?.() ?? {}) as Record<string, unknown>;
    if (path === "/api/presign-upload") {
      // The video PUT is one URL; the in-pass thumbgrid/poster sidecars land
      // on another, so the mock can tell the rendition's bytes from the AVIF.
      const isVideo = String(body.content_type) === "video/x-matroska";
      calls.push(`presign:${String(body.content_type)}`);
      return route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify({
          url: isVideo ? "https://r2.example/rendition" : `https://r2.example/sidecar-${calls.length}`,
          method: "PUT",
          key: KEY,
          headers: { "Content-Type": String(body.content_type) },
        }),
      });
    }
    if (path === "/api/auth/me") {
      return route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify({ id: "user_x", name: "Tester", email: "t@x.test", admin: false }),
      });
    }
    if (path === "/api/upload-complete") {
      calls.push(`complete:${String(body.key)}`);
      return route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify({ key: KEY, width: 320, height: 240, duration_ms: 2000, catalogued: true }),
      });
    }
    return route.fulfill({ status: 404, body: "" });
  });

  await page.route("https://r2.example/**", async (route) => {
    const req = route.request();
    const path = new URL(req.url()).pathname;
    calls.push(`${req.method()}:${path}`);
    const data = req.postDataBuffer();
    if (data && path === "/rendition") uploaded = new Uint8Array(data);
    else if (data) avif.push(new Uint8Array(data));
    await route.fulfill({ status: 200, body: "" });
  });

  await page.goto("/upload");
  await page.waitForLoadState("networkidle");

  await page.locator("#upload-file-input").setInputFiles({
    name: "zmbv-pcm.avi",
    mimeType: "video/x-msvideo",
    buffer: AVI,
  });

  await expect(page.locator("#upload-transcode-btn")).toBeVisible({ timeout: 30_000 });
  // AV1 can still take over here (the .zmbc budget decides), so both groups
  // are offered and the AV1 quality defaults are visible.
  await expect(page.locator("#upload-av1-settings")).toBeVisible();
  // AV1_QUANTIZER in src/av1-encode.ts (the quality floor under rate control).
  await expect(page.locator("#upload-av1-quantizer")).toHaveValue("96");
  await expect(page.locator("#upload-av1-keyframe")).toHaveValue("2");
  await page.locator("#upload-transcode-btn").click();
  await expect(page.locator("#upload-status")).toContainText(/AV1 \+ Opus MKV/i, {
    timeout: 120_000,
  });
  // The resolution cells report what was coded. This fixture is a native
  // 320×240 capture, so the keyframe scan finds no integer scale and the
  // rendition's own size is the capture's.
  await expect(page.locator("#upload-file-info-grid")).toContainText("320 × 240");
  await expect(page.locator("#upload-file-info-grid")).not.toContainText("integer scale");
  // The rendition is downloadable before it is uploaded, like the `.zmbc`
  // card: the same button, labelled for the format it will save.
  await expect(page.locator("#upload-download-btn")).toBeVisible();
  await expect(page.locator("#upload-download-btn")).toContainText("Download .mkv");
  await expect(page.locator("#upload-download-meta-btn")).toBeHidden();
  await expect(page.locator("#upload-start-btn")).toBeEnabled({ timeout: 15_000 });

  await page.locator("#upload-start-btn").click();
  await expect(page.locator("#upload-result-card")).toBeVisible({ timeout: 60_000 });
  // The MKV path reports the acceptance it got from `upload-complete`.
  await expect(page.locator("#upload-result-title")).toContainText(/AV1 rendition uploaded|Upload complete/i);

  // The rendition went up as Matroska, and the Worker accepted it. The
  // in-pass grid + card poster went up beside it as AVIF (that is what makes
  // the rendition catalogued); `uploaded` is the video PUT, not a sidecar.
  expect(calls).toContain("presign:video/x-matroska");
  expect(calls).toContain(`complete:${KEY}`);
  expect(calls.filter((c) => c === "presign:image/avif").length).toBeGreaterThanOrEqual(1);
  expect(avif.length).toBeGreaterThanOrEqual(1);
  expect(uploaded).not.toBeNull();

  // ── The file itself ────────────────────────────────────────────────────
  const bytes = uploaded!;
  if (process.env.DUMP_AV1) {
    writeFileSync(`${process.env.DUMP_AV1}-${wasmAv1 ? "firefox" : "chrome"}.mkv`, bytes);
  }
  const header = parseMkvHeader(bytes, bytes.length);
  expect(header.docType).toBe("matroska");
  expect(header.video?.codecId).toBe("V_AV1");
  expect(header.video?.width).toBe(320);
  expect(header.video?.height).toBe(240);
  expect(header.audio?.codecId).toBe("A_OPUS");
  expect(header.audio?.channels).toBe(2);
  expect(header.durationNs).not.toBeNull();
  expect(Math.round(header.durationNs! / 1e6)).toBe(4000);

  // Real codec describes: an av1C record from the encoded sequence header and
  // an OpusHead with the encoder's lookahead. Chromium's WebCodecs path asks for
  // 4:4:4 (High profile); the wasm rav1e path is 4:4:4 too.
  const av1 = parseAv1CodecPrivate(header.video!.codecPrivate);
  expect(av1).not.toBeNull();
  expect(av1!.profile).toBe(1);
  expect(av1!.bitDepth).toBe(10); // 10-bit 4:4:4 High profile
  expect(header.video!.codecPrivate[2] & 0x18).toBe(0); // chroma_subsampling_x/y
  const opus = parseOpusHead(header.audio!.codecPrivate);
  expect(opus?.channels).toBe(2);
  expect(opus?.inputSampleRate).toBe(48_000);

  const samples = demuxAll(bytes, header);
  const video = samples.filter((s) => s.trackNumber === header.video!.trackNumber);
  const audio = samples.filter((s) => s.trackNumber === header.audio!.trackNumber);
  expect(video.length).toBe(40); // the AVI's 40 frames at 10 fps

  // 4 s at the default 2 s keyframe interval: two GOPs, so the keyframes are
  // the first frame of each.
  const timestamps = video.map((s) => s.timestampNs);
  expect(timestamps).toEqual([...timestamps].sort((a, b) => a - b));
  expect(video[0].timestampNs).toBe(0);
  expect(video[video.length - 1].timestampNs).toBe(3900 * 1e6);
  expect(video.flatMap((s, i) => (s.keyframe ? [i] : []))).toEqual([0, 20]);

  // Two GOPs are two units of work, so the WebCodecs path hands them to its
  // worker pool when `av1WorkerCount()` allows more than one worker: it keeps
  // two cores for the page and the AVI decode, so that takes 4 cores (a
  // 2-core runner keeps the single encoder). The wasm (rav1e) path always
  // encodes in one worker here.
  const cores = await page.evaluate(() => navigator.hardwareConcurrency ?? 1);
  if (wasmAv1 || Math.floor(cores) - 2 < 2) expect(av1Workers.length).toBe(0);
  else expect(av1Workers.length).toBeGreaterThan(0);

  // 4 s of Opus: 200 packets of 20 ms, give or take the encoder's lookahead.
  expect(audio.length).toBeGreaterThanOrEqual(195);
  expect(audio.length).toBeLessThanOrEqual(205);

  // A seek index, which is the whole reason the player can jump cheaply.
  expect(header.cuesOffset).not.toBeNull();

  // The first keyframe must decode standalone: Matroska AV1 is in-band, and the
  // player configures `VideoDecoder` without a `description`. Profile 1 /
  // 4:4:4 is the new part, so a decode failure here is a real regression.
  const decoded = await page.evaluate(
    async ({ codec, data }) => {
      const config: VideoDecoderConfig = { codec, codedWidth: 320, codedHeight: 240 };
      const support = await VideoDecoder.isConfigSupported(config);
      if (!support.supported) return "unsupported";
      let frameInfo: { width: number; height: number } | null = null;
      let error: string | null = null;
      const decoder = new VideoDecoder({
        output: (frame) => {
          frameInfo ??= { width: frame.codedWidth, height: frame.codedHeight };
          frame.close();
        },
        error: (e) => {
          error = String(e);
        },
      });
      decoder.configure(config);
      decoder.decode(
        new EncodedVideoChunk({ type: "key", timestamp: 0, data: new Uint8Array(data) }),
      );
      await decoder.flush();
      decoder.close();
      return error ? `error: ${error}` : frameInfo;
    },
    { codec: av1CodecString(av1!), data: Array.from(video[0].data) },
  );
  // Firefox's VideoDecoder has no AV1 profile 1 (4:4:4) decode, so there the
  // stream checks above are the verdict; Chromium must still decode it.
  if (decoded === "unsupported" && wasmAv1) {
    test.info().annotations.push({ type: "skipped-check", description: "Firefox cannot decode AV1 4:4:4" });
    return;
  }
  expect(decoded).toEqual({ width: 320, height: 240 });
}

test("an over-budget AVI becomes an AV1 + Opus MKV and uploads", async ({ page }) => {
  await runOverBudgetUpload(page, false);
});

test("a 2×-scaled capture is coded at its base size and reported as such", async ({ page }) => {
  test.setTimeout(240_000);
  await page.addInitScript(() => {
    Object.defineProperty(window as any, "ZMBC_API_BASE_URL", {
      value: "https://api.example",
      writable: false,
      configurable: false,
    });
    // Opt in to the browser AV1 rendition (off by default): this capture is
    // selected by the input-bitrate rule, which only runs when AV1 is enabled.
    Object.defineProperty(window as any, "ZMBC_AV1_ENCODE", {
      value: "1",
      writable: false,
      configurable: false,
    });
  });
  await page.addInitScript(() => {
    sessionStorage.setItem(
      "zmbc-mock-user",
      JSON.stringify({ id: "user_x", name: "Tester", username: "t@x.test", email: "t@x.test", avatar: "\ud83d\udc64" }),
    );
  });
  await page.route("https://api.example/**", (route) => {
    const path = new URL(route.request().url()).pathname;
    if (path === "/api/auth/me") {
      return route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify({ id: "user_x", name: "Tester", email: "t@x.test", admin: false }),
      });
    }
    return route.fulfill({ status: 404, body: "" });
  });

  await page.goto("/upload");
  await page.waitForLoadState("networkidle");
  await page.locator("#upload-file-input").setInputFiles({
    name: "scaled.avi",
    mimeType: "video/x-msvideo",
    buffer: SCALED_AVI,
  });

  await expect(page.locator("#upload-transcode-btn")).toBeVisible({ timeout: 30_000 });
  // AV1 is selected up front, so the lossless group is hidden and the AV1
  // quality settings are the ones on display.
  await expect(page.locator("#upload-lossless-settings")).toBeHidden();
  await expect(page.locator("#upload-av1-settings")).toBeVisible();
  // AV1_QUANTIZER in src/av1-encode.ts (the quality floor under rate control).
  await expect(page.locator("#upload-av1-quantizer")).toHaveValue("96");
  await page.locator("#upload-transcode-btn").click();

  // The keyframe scan finds the 2× zoom, so the rendition is coded at the
  // capture's real 256×192 — and both the status line and the resolution cell
  // say so.
  await expect(page.locator("#upload-status")).toContainText(/2\u00d7 integer scale/, {
    timeout: 180_000,
  });
  await expect(page.locator("#upload-status")).toContainText(/coded at 256\u00d7192/);
  await expect(page.locator("#upload-file-info-grid")).toContainText(
    "512 \u00d7 384 \u2192 256 \u00d7 192 (2\u00d7 integer scale)",
  );
});

test("Firefox encodes the over-budget AVI with the wasm rav1e encoder @matrix", async ({
  page,
  browserName,
}) => {
  test.skip(browserName !== "firefox", "Firefox-only WASM AV1 path");
  await runOverBudgetUpload(page, true);
});
