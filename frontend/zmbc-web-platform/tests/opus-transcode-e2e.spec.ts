/**
 * Opus transcode e2e — the full two-phase pipeline in real Chromium:
 *
 *   phase 1  `preencodeAviOpus` — WebCodecs AudioEncoder (browser libopus)
 *            packetises the fixture AVI's PCM into per-GOP raw tables;
 *   phase 2  `encode_avi_with_audio_codec` — the wasm muxer stamps them
 *            into per-GOP Opus packet tables.
 *
 * The produced .zmbc is saved to test-results/opus-web.zmbc so the native
 * `zmbc-encoder verify` (run in CI as a separate step) can prove the
 * web-encoded file is byte-level spec-conformant — the same bar the farm
 * path is held to.
 *
 * @probe chromium-only (WebCodecs AudioEncoder)
 */

import { test, expect } from "@playwright/test";
import { buildAviWithAudio } from "./_avi-fixtures";
import { demuxAviStreams, computePcmFrameOffsets, cumulativeSamples } from "../src/opus-encode";
import fs from "node:fs";
import path from "node:path";

test("opus transcode: two-phase pipeline produces an Opus .zmbc file", async ({ page }, testInfo) => {
  test.setTimeout(120_000);

  // AudioEncoder requires a secure context, and `about:blank` is NOT one —
  // serve the app root (the playwright config's own vite dev server, an
  // https-eligible localhost origin = secure). The pipeline is inlined as a
  // self-contained function because `page.evaluate` cannot resolve
  // page-relative module specifiers — the pre-encode math it relies on is
  // unit-tested separately (tests/opus-encode.test.ts) and mirrored in the
  // second test below.
  // Derived from `baseURL`, not hardcoded: the pre-push hook runs the dev
  // server on a different port to dodge a running `up.sh` stack.
  const base = new URL(testInfo.project.use.baseURL!).origin;
  await page.goto(`${base}/`);
  const result = await page.evaluate(
    async ({ avi: aviList, wasmUrl }) => {
    const avi = new Uint8Array(aviList);
    const OPUS_PACKET_SAMPLES_48K = 960;
    const OPUS_SAMPLE_RATE = 48000;
    const OPUS_BITRATE = 128_000;

    const cumulativeSamples = (frame: number, num: number, den: number, rate: number): number =>
      num === 0 || den === 0 ? 0 : Math.floor((rate * den * frame) / num);

    class Resampler {
      private readonly channels: number;
      private readonly ratio: number;
      private phase: number;
      constructor(srcRate: number, dstRate: number, channels: number, inputFramesBefore = 0) {
        this.channels = channels;
        this.ratio = srcRate / dstRate;
        this.phase =
          inputFramesBefore === 0 || this.ratio <= 0
            ? 0
            : (() => {
                const i = inputFramesBefore;
                const j0 = Math.ceil(i / this.ratio);
                return Math.max(0, j0 * this.ratio - i);
              })();
      }
      process(input: Int16Array): Int16Array {
        const srcFrames = Math.floor(input.length / this.channels);
        if (srcFrames === 0) return new Int16Array(0);
        const ch = this.channels;
        const out: number[] = [];
        let j = 0;
        for (;;) {
          const pos = this.phase + j * this.ratio;
          if (pos >= srcFrames) break;
          const floor = Math.floor(pos);
          const frac = pos - floor;
          const ceil = Math.min(floor + 1, srcFrames - 1);
          for (let c = 0; c < ch; c++) {
            const a = input[floor * ch + c];
            const b = input[ceil * ch + c];
            out.push(Math.round(a + (b - a) * frac));
          }
          j++;
        }
        this.phase = Math.max(0, this.phase + j * this.ratio - srcFrames);
        return Int16Array.from(out);
      }
    }

    // ── Demux (mirrors demuxAviStreams) ──
    const view = new DataView(avi.buffer, avi.byteOffset, avi.byteLength);
    let videoFrames = 0;
    const audioParts: Uint8Array[] = [];
    let fpsNum = 0;
    let fpsDen = 0;
    const walk = (start: number, end: number): void => {
      let off = start;
      while (off + 8 <= end) {
        const tag = String.fromCharCode(avi[off], avi[off + 1], avi[off + 2], avi[off + 3]);
        const size = view.getUint32(off + 4, true);
        const body = off + 8;
        const bodyEnd = Math.min(body + size, end);
        if (tag === "LIST" || tag === "RIFF") {
          if (body + 4 <= bodyEnd) walk(body + 4, bodyEnd);
        } else if (tag === "00dc" || tag === "00db") {
          if (size > 0) videoFrames++;
        } else if (tag.endsWith("wb") || tag.endsWith("bd")) {
          audioParts.push(avi.slice(body, bodyEnd));
        } else if (tag === "strh") {
          if (
            body + 28 <= bodyEnd &&
            String.fromCharCode(avi[body], avi[body + 1], avi[body + 2], avi[body + 3]) === "vids"
          ) {
            fpsDen = view.getUint32(body + 20, true);
            fpsNum = view.getUint32(body + 24, true);
          }
        }
        off = body + size + (size % 2);
      }
    };
    walk(0, avi.length);
    const audio = (() => {
      const total = audioParts.reduce((n, p) => n + p.length, 0);
      const outBuf = new Uint8Array(total);
      let pos = 0;
      for (const p of audioParts) {
        outBuf.set(p, pos);
        pos += p.length;
      }
      return outBuf;
    })();
    if (videoFrames === 0) throw new Error("no video frames");
    const ch = 2;
    const sourceRate = 44100;
    const frameLen = 2 * ch;
    const totalSamples = audio.length / frameLen;
    const gopSize = 1;

    // ── Probe pre-skip from the encoder's own OpusHead ──
    const probePackets: Uint8Array[] = [];
    let preSkip = 0;
    const probeMeta: unknown[] = [];
    {
      const enc = new AudioEncoder({
        output: (chunk, meta) => {
          const rawDesc: unknown = meta?.decoderConfig?.description;
          if (rawDesc) {
            const d =
              rawDesc instanceof Uint8Array
                ? rawDesc
                : new Uint8Array(rawDesc as ArrayBuffer | ArrayBufferView);
            // RFC 7845 §5.1: pre-skip is u16 LE at OpusHead offset 10.
            if (!preSkip && d.length >= 12) preSkip = d[10] | (d[11] << 8);
            probeMeta.push({
              descType: (rawDesc as object).constructor?.name,
              descLen: d.length,
              head: Array.from(d.subarray(0, 20)),
            });
          } else {
            probeMeta.push({ metaKeys: meta ? Object.keys(meta) : [] });
          }
          const data = new Uint8Array(chunk.byteLength);
          chunk.copyTo(data);
          probePackets.push(data);
        },
        error: (e) => {
          throw new Error(`probe AudioEncoder error: ${e.message ?? String(e)}`);
        },
      });
      enc.configure({
        codec: "opus",
        sampleRate: OPUS_SAMPLE_RATE,
        numberOfChannels: ch,
        bitrate: OPUS_BITRATE,
        opus: { frameDuration: 20000 } as OpusEncoderConfig,
      });
      enc.encode(
        new AudioData({
          format: "f32-planar",
          sampleRate: OPUS_SAMPLE_RATE,
          numberOfFrames: OPUS_PACKET_SAMPLES_48K,
          numberOfChannels: ch,
          timestamp: 0,
          data: new Float32Array(OPUS_PACKET_SAMPLES_48K * ch),
        }),
      );
      await enc.flush();
      enc.close();
    }
    if (preSkip === 0)
      throw new Error(
        `no pre-skip in OpusHead description — probe meta: ${JSON.stringify(probeMeta)}`,
      );

    // ── Per-GOP encode ──
    const gopEntries: Array<{ samples: number; packetsB64: string; lens: number[] }> = [];
    let frame = 0;
    while (frame < videoFrames) {
      const framesInGop = Math.min(gopSize, videoFrames - frame);
      const start48 = cumulativeSamples(frame, fpsNum, fpsDen, OPUS_SAMPLE_RATE);
      const end48 = cumulativeSamples(frame + framesInGop, fpsNum, fpsDen, OPUS_SAMPLE_RATE);
      const targetSamples = Math.max(0, end48 - start48);
      // Fixture: 4 PCM samples/channel per video frame.
      const bytes = audio.subarray(
        frame * 4 * frameLen,
        (frame + framesInGop) * 4 * frameLen,
      );
      const pcm = new Int16Array(bytes.buffer, bytes.byteOffset, bytes.byteLength >> 1);
      let resampled: Int16Array;
      if (sourceRate === OPUS_SAMPLE_RATE) {
        resampled = pcm;
      } else {
        const before = cumulativeSamples(frame, fpsNum, fpsDen, sourceRate);
        resampled = new Resampler(sourceRate, OPUS_SAMPLE_RATE, ch, before).process(pcm);
      }
      if (resampled.length < targetSamples * ch) {
        const padded = new Int16Array(targetSamples * ch);
        padded.set(resampled);
        resampled = padded;
      }
      const packetCount = Math.ceil((targetSamples + preSkip) / OPUS_PACKET_SAMPLES_48K);
      const packets: Uint8Array[] = [];
      const enc = new AudioEncoder({
        output: (chunk) => {
          const data = new Uint8Array(chunk.byteLength);
          chunk.copyTo(data);
          packets.push(data);
        },
        error: (e) => {
          throw new Error(`GOP AudioEncoder error: ${e.message ?? String(e)}`);
        },
      });
      enc.configure({
        codec: "opus",
        sampleRate: OPUS_SAMPLE_RATE,
        numberOfChannels: ch,
        bitrate: OPUS_BITRATE,
        opus: { frameDuration: 20000 } as OpusEncoderConfig,
      });
      const planeSamples = OPUS_PACKET_SAMPLES_48K;
      for (let p = 0; p < packetCount; p++) {
        const start = Math.min(p * planeSamples * ch, resampled.length);
        const avail = Math.min(resampled.length - start, planeSamples * ch);
        const planar = new Float32Array(planeSamples * ch);
        for (let c = 0; c < ch; c++) {
          for (let s = 0; s < planeSamples; s++) {
            const idx = start + s * ch + c;
            planar[c * planeSamples + s] = idx < start + avail ? resampled[idx] / 32768 : 0;
          }
        }
        enc.encode(
          new AudioData({
            format: "f32-planar",
            sampleRate: OPUS_SAMPLE_RATE,
            numberOfFrames: planeSamples,
            numberOfChannels: ch,
            timestamp: (p * planeSamples * 1e6) / OPUS_SAMPLE_RATE,
            data: planar,
          }),
        );
      }
      await enc.flush();
      enc.close();
      // Chrome emits one packet per 960-sample chunk, then flush() emits a
      // final delay-tail packet — pure redundancy: the first K packets decode
      // to K×960 − preSkip ≥ samples, covering the whole GOP. Drop it so the
      // table matches the Opus packet table's packets_for_span.
      if (packets.length === packetCount + 1) packets.pop();
      if (packets.length !== packetCount) {
        throw new Error(
          `packets ${packets.length} != expected ${packetCount}` +
            ` (gop@frame ${frame}, targetSamples=${targetSamples}, fps=${fpsNum}/${fpsDen},` +
            ` videoFrames=${videoFrames}, preSkip=${preSkip}, audioBytes=${audio.length})`,
        );
      }
      const total = packets.reduce((n, p) => n + p.length, 0);
      const concat = new Uint8Array(total);
      let pos = 0;
      const lens: number[] = [];
      for (const p of packets) {
        concat.set(p, pos);
        pos += p.length;
        lens.push(p.length);
      }
      let binary = "";
      for (let i = 0; i < concat.length; i += 0x8000) {
        binary += String.fromCharCode(...concat.subarray(i, i + 0x8000));
      }
      gopEntries.push({ samples: targetSamples, packetsB64: btoa(binary), lens });
      frame += framesInGop;
    }

    const payload = JSON.stringify({
      header: { preSkip, sourceSampleRate: sourceRate, channels: ch },
      gops: gopEntries,
    });

    // Load the wasm bindings from the module graph served by the playwright
    // config's webServer (vite dev server on :5173) — the same artifact the
    // app's encode worker imports.
    const wasm = await import(/* @vite-ignore */ wasmUrl);
    await wasm.default();
    const out = wasm.encode_avi_with_audio_codec(
      avi,
      0,
      19,
      gopSize,
      (_p: number) => {},
      null,
      1, // codec selector: 0 = FLAC (wasm-encoded), 1 = Opus (pre-encoded packets)
      payload,
    );
    return { gopCount: gopEntries.length, preSkip, zmbc: Array.from(out) };
    },
    // The encoder-wasm module, resolved through the vite dev server so the
    // page imports the real graph (node_modules file: dep → pkg-encoder).
    { avi: Array.from(buildAviWithAudio()), wasmUrl: `${base}/@id/zmbc-encoder-wasm` },
  );

  expect(result.gopCount).toBeGreaterThan(0);
  expect(result.zmbc.length).toBeGreaterThan(100);

  const outPath = path.join(testInfo.outputDir, "..", "opus-web.zmbc");
  fs.writeFileSync(outPath, new Uint8Array(result.zmbc));

  // Header audio_codec byte. The 36-byte header is wrapped in a ZMBC chunk
  // (the chunk fourcc IS the magic), so content starts at flat byte
  // 12 → audio_codec is content byte 8 (magic 0-3 | version 4-5 | width 6-7
  // | height 8-9 | pixel 10 | compression 11 | audio_codec 12), i.e. flat
  // offset 20. Opus = 0x03.
  expect(result.zmbc[20]).toBe(3);
});

test("opus pre-encode math: fixture GOP span tiles the timeline", async () => {
  const avi = buildAviWithAudio();
  const { videoFrames, audio, fpsNum, fpsDen } = demuxAviStreams(avi);
  expect(videoFrames).toBe(1);
  expect(audio.length).toBe(16); // the 16-byte 01wb chunk
  expect([fpsNum, fpsDen]).toEqual([60, 1]);

  const offsets = computePcmFrameOffsets(audio.length / 4, fpsNum, fpsDen, 44100);
  expect(offsets.length).toBe(1);
  const expected48 = cumulativeSamples(1, fpsNum, fpsDen, 48000);
  expect(expected48).toBe(800);
  expect(offsets[0][1] - offsets[0][0]).toBe(4);
});
