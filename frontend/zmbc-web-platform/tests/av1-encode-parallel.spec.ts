/**
 * The AV1 GOP worker pool, in a real browser.
 *
 * `av1-encode.spec.ts` drives the whole upload path, but its 2-second fixture
 * is a *single* GOP, so parallelism is capped at one worker and the pool is
 * never exercised. This spec runs `encodeAv1Mkv` the way production does — from
 * inside a dedicated worker, which then spawns one worker per GOP — with a
 * synthetic frame source spanning several GOPs. Only a browser can prove the
 * parts that matter here: nested module workers, one real `VideoEncoder` per
 * worker, and chunks arriving out of order that still mux into a decodable
 * stream.
 *
 * It also records serial vs parallel wall-clock and output size, which is the
 * measurement §8 of `AV1.md` asks for.
 *
 * Run: `npx playwright test tests/av1-encode-parallel.spec.ts`
 */
import { test, expect } from "@playwright/test";
import { Buffer } from "node:buffer";
import {
  CLUSTER_ID,
  parseCluster,
  parseMkvHeader,
  scanElement,
  type MkvHeader,
  type MkvSample,
} from "zmbc-web-player-shared/mkv-demux";
import { av1CodecString, parseAv1CodecPrivate } from "zmbc-web-player-shared/av1-codec";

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

/** 60 frames at 10 fps: 3 GOPs at the 2-second interval both runs ask for. */
const FRAMES = 60;
const FPS = 10;
const KEYFRAME_EVERY = 20;

/**
 * The encode worker's script. It runs off the page's thread (so it is the
 * topology production has), imports the encoder the way Vite serves it, and
 * does the serial run too so the two are compared back to back.
 */
const WORKER_SCRIPT = `
const { encodeAv1Mkv } = await import("/src/av1-encode.ts");

// Count what the encoder builds: workers for the pool, and any encoder on
// this thread (which would mean the pool never engaged).
const RealWorker = globalThis.Worker;
const workerUrls = [];
globalThis.Worker = class extends RealWorker {
  constructor(url, options) {
    super(url, options);
    workerUrls.push(String(url));
  }
};
const RealVideoEncoder = globalThis.VideoEncoder;
let threadEncoders = 0;
globalThis.VideoEncoder = class extends RealVideoEncoder {
  constructor(...args) {
    super(...args);
    threadEncoders++;
  }
};

const FRAMES = ${FRAMES};
const FPS = ${FPS};
const width = 320;
const height = 240;

function makeSource() {
  let index = 0;
  return {
    width,
    height,
    fpsNum: FPS,
    fpsDen: 1,
    hasAudio: false,
    audioSampleRate: 0,
    audioChannels: 0,
    nextFrame() {
      if (index >= FRAMES) return null;
      const rgba = new Uint8Array(width * height * 4);
      const shift = index * 4;
      for (let y = 0; y < height; y++) {
        for (let x = 0; x < width; x++) {
          const at = (y * width + x) * 4;
          // Flat, slowly moving bars: cheap to encode, visually distinct per
          // frame, and no per-pixel noise to inflate the output.
          const bar = ((x + shift) >> 5) & 1;
          rgba[at] = (x * 255) / width;
          rgba[at + 1] = (y * 255) / height;
          rgba[at + 2] = bar ? 220 : 40;
          rgba[at + 3] = 255;
        }
      }
      const frame = { rgba, pcm: new Uint8Array(0), ptsUs: (index * 1e6) / FPS, index };
      index++;
      return frame;
    },
    free() {},
  };
}

async function run(parallelism) {
  const started = performance.now();
  const encoded = await encodeAv1Mkv({
    source: makeSource(),
    frameCount: FRAMES,
    parallelism,
    // Pinned (rather than taking the module's 2 s default) so the GOP count
    // this spec asserts on cannot drift with the default.
    keyframeIntervalSecs: 2,
  });
  return { ms: performance.now() - started, bytes: encoded.bytes };
}

try {
  // Parallel first: a failed handshake must show up here rather than be hidden
  // by a warm encoder, and the serial run is the size reference.
  const parallel = await run(3);
  // Snapshot before the reference run: parallelism 1 legitimately builds an
  // encoder on this thread.
  const parallelWorkers = [...workerUrls];
  const parallelEncoders = threadEncoders;
  const serial = await run(1);

  // base64 so the bytes cross the worker boundary as one string.
  let binary = "";
  for (let i = 0; i < parallel.bytes.length; i += 0x8000) {
    binary += String.fromCharCode(...parallel.bytes.subarray(i, i + 0x8000));
  }

  self.postMessage({
    parallel: { ms: parallel.ms, base64: btoa(binary) },
    serial: { ms: serial.ms, size: serial.bytes.length },
    workerUrls: parallelWorkers,
    threadEncoders: parallelEncoders,
  });
} catch (e) {
  self.postMessage({ error: e && e.message ? e.message : String(e) });
}
`;

test("parallel GOP workers produce one ordered, decodable stream", async ({ page }) => {
  test.setTimeout(180_000);
  await page.goto("/");
  await page.waitForLoadState("domcontentloaded");

  // A `blob:` worker would be blocked: the app ships no `worker-src`, so
  // `script-src 'self'` governs and only same-origin scripts may be workers.
  // Serving the script from the app's own origin therefore mirrors production
  // rather than working around it.
  await page.route("**/__av1-parallel-worker.js", (route) =>
    route.fulfill({ status: 200, contentType: "text/javascript", body: WORKER_SCRIPT }),
  );

  const result = await page.evaluate(async (url) => {
    const worker = new Worker(url, { type: "module" });
    try {
      return await new Promise<any>((resolve, reject) => {
        worker.onmessage = (event) => resolve(event.data);
        worker.onerror = (event) => reject(new Error(event.message || "encode worker failed"));
      });
    } finally {
      worker.terminate();
    }
  }, "/__av1-parallel-worker.js");

  expect(result.error).toBeUndefined();

  // ── The pool engaged ───────────────────────────────────────────────────
  // Three workers were requested (and three GOPs exist), and no encoder was
  // built on the encode thread: the video really was encoded in workers.
  expect(result.workerUrls.length).toBe(3);
  expect(result.workerUrls.every((url: string) => url.includes("av1-encode-worker"))).toBe(true);
  expect(result.threadEncoders).toBe(0);

  // ── The stream is one ordered, complete file ───────────────────────────
  const bytes = new Uint8Array(Buffer.from(result.parallel.base64, "base64"));
  const header = parseMkvHeader(bytes, bytes.length);
  expect(header.docType).toBe("matroska");
  expect(header.video?.codecId).toBe("V_AV1");
  expect(header.video?.width).toBe(320);
  expect(header.video?.height).toBe(240);
  expect(header.audio).toBeNull();

  const video = demuxAll(bytes, header).filter((s) => s.trackNumber === 1);
  expect(video.length).toBe(FRAMES);
  const timestamps = video.map((s) => s.timestampNs);
  expect(timestamps).toEqual([...timestamps].sort((a, b) => a - b));
  expect(timestamps[0]).toBe(0);
  expect(timestamps[FRAMES - 1]).toBe(((FRAMES - 1) * 1e9) / FPS);

  // Every GOP starts on a keyframe and nothing else does: worker k's stream
  // begins at GOP k's first frame, which is what makes the split legal.
  const keyframesAt = video.flatMap((s, i) => (s.keyframe ? [i] : []));
  expect(keyframesAt).toEqual([0, KEYFRAME_EVERY, 2 * KEYFRAME_EVERY]);

  // ── The GOP boundary is a real random-access point ─────────────────────
  // Decode GOP 1's first frame on a fresh decoder, with none of GOP 0 fed to
  // it. A worker's stream is only safe to concatenate if this holds.
  const codec = parseAv1CodecPrivate(header.video!.codecPrivate);
  expect(codec).not.toBeNull();
  const gopStart = video[KEYFRAME_EVERY];
  expect(gopStart.keyframe).toBe(true);
  const decoded = await page.evaluate(
    async ({ codec, data, width, height }) => {
      const support = await VideoDecoder.isConfigSupported({
        codec,
        codedWidth: width,
        codedHeight: height,
      });
      if (!support.supported) return "unsupported";
      return await new Promise<string>((resolve) => {
        let frameInfo: string | null = null;
        const decoder = new VideoDecoder({
          output: (frame) => {
            frameInfo ??= `${frame.codedWidth}×${frame.codedHeight}`;
            frame.close();
          },
          error: (e) => resolve(`error: ${String(e)}`),
        });
        decoder.configure({ codec, codedWidth: width, codedHeight: height });
        decoder.decode(new EncodedVideoChunk({ type: "key", timestamp: 0, data: new Uint8Array(data) }));
        decoder.flush().then(() => {
          decoder.close();
          resolve(frameInfo ?? "no frame");
        });
      });
    },
    {
      codec: av1CodecString(codec!),
      data: Array.from(gopStart.data),
      width: header.video!.width,
      height: header.video!.height,
    },
  );
  expect(decoded).toBe("320×240");

  // ── Same content, same size class ──────────────────────────────────────
  // Splitting at keyframes should not change what the encoder spends: every
  // GOP already started with a keyframe, so a parallel file stays within a few
  // percent of the serial one.
  const serialSize = result.serial.size;
  const parallelSize = bytes.length;
  const ratio = parallelSize / serialSize;
  expect(ratio).toBeGreaterThan(0.9);
  expect(ratio).toBeLessThan(1.1);

  // Recorded, not asserted: wall-clock on this machine. See AV1.md §4.9.
  console.log(
    `[av1-parallel] ${FRAMES} frames: serial ${result.serial.ms.toFixed(0)} ms ` +
      `(${serialSize} B), parallel×3 ${result.parallel.ms.toFixed(0)} ms ` +
      `(${parallelSize} B, ${(ratio * 100).toFixed(1)}% of serial)`,
  );
});
