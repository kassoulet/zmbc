/**
 * Unit tests for `src/opus-encode.ts` — the pure-math parts only (no
 * WebCodecs): the rational-framerate cumulative sample math and the phase-correct
 * resampler, both of which must match the native encoder exactly or the
 * wasm muxer's `OpusGopsInput::validate` rejects the whole encode.
 *
 * The AudioEncoder path itself is exercised end-to-end by the Playwright
 * opus-transcode spec (real Chromium libopus, real wasm mux).
 */

import { describe, it, expect } from "vitest";

import {
  cumulativeSamples,
  computePcmFrameOffsets,
  opusPreSkipFromDescription,
} from "../src/opus-encode";

describe("cumulativeSamples", () => {
  it("matches the native floor math (70.086 fps fixture from the traces)", () => {
    // 6000/100... use the lowres fixture's 70.086 fps ≈ 48000·(1)/70.086
    const num = 4805420;
    const den = 68565;
    const rate = 48000;
    // Pure sanity: monotone and exact at frame 0.
    expect(cumulativeSamples(0, num, den, rate)).toBe(0);
    for (let n = 1; n < 1000; n++) {
      const prev = cumulativeSamples(n - 1, num, den, rate);
      const cur = cumulativeSamples(n, num, den, rate);
      expect(cur).toBeGreaterThanOrEqual(prev);
    }
    // Exact rational check against big-int math (division alone floors for
    // positive BigInts).
    const n = 251;
    const exact = (BigInt(rate) * BigInt(den) * BigInt(n)) / BigInt(num);
    expect(cumulativeSamples(n, num, den, rate)).toBe(Number(exact));
  });

  it("returns 0 for a zero framerate", () => {
    expect(cumulativeSamples(10, 0, 30, 48000)).toBe(0);
    expect(cumulativeSamples(10, 30, 0, 48000)).toBe(0);
  });
});

describe("computePcmFrameOffsets", () => {
  it("tiles every sample exactly once", () => {
    const [fpsNum, fpsDen, rate] = [60, 1, 48000];
    const total = 48000; // 1 s
    const offsets = computePcmFrameOffsets(total, fpsNum, fpsDen, rate);
    expect(offsets[0][0]).toBe(0);
    let covered = 0;
    for (const [start, end] of offsets) {
      expect(start).toBe(covered);
      covered = end;
    }
    expect(covered).toBe(total);
    expect(offsets.length).toBeGreaterThan(0);
    // 800 samples per frame at 60 fps / 48 kHz.
    expect(offsets[0][1] - offsets[0][0]).toBe(800);
  });

  it("attaches the surplus tail to the last frame", () => {
    // 48001 samples at 60 fps/48kHz: the offsets tile to 48000 and the
    // single surplus sample extends the final frame's span.
    const offsets = computePcmFrameOffsets(48001, 60, 1, 48000);
    const last = offsets[offsets.length - 1];
    expect(last[1]).toBe(48001);
    expect(last[1] - last[0]).toBe(1);
    // Without the surplus the last span would be the regular 800.
    const regular = offsets[offsets.length - 2];
    expect(regular[1] - regular[0]).toBe(800);
  });

  it("terminates when the PCM runs out before the frames do", () => {
    // 10 frames of video but only 2 frames' worth of audio.
    const offsets = computePcmFrameOffsets(1600, 60, 1, 48000);
    expect(offsets.length).toBe(2);
  });

  it("is empty for a zero framerate", () => {
    expect(computePcmFrameOffsets(1000, 0, 30, 48000)).toEqual([]);
  });
});

describe("opusPreSkipFromDescription", () => {
  it("parses the u16 LE pre-skip at OpusHead offset 10 (RFC 7845 §5.1)", () => {
    // Chrome's own description for 48 kHz stereo: pre-skip 312 (0x0138),
    // input sample rate 48000 at offsets 12-15 (what offsets 12-13 would
    // misread as 0x0138's neighbours — the exact bug this test pins).
    const head = new Uint8Array(19);
    head.set([0x4f, 0x70, 0x75, 0x73, 0x48, 0x65, 0x61, 0x64], 0); // "OpusHead"
    head[10] = 0x38; // pre-skip 312 = 0x0138 → LE
    head[11] = 0x01;
    head[12] = 0x80; // input sample rate 48000 = 0x0000BB80 → LE
    head[13] = 0xbb;
    expect(opusPreSkipFromDescription(head)).toBe(312);
    expect(opusPreSkipFromDescription(head.buffer)).toBe(312);
  });

  it("returns 0 for absent or short descriptions", () => {
    expect(opusPreSkipFromDescription(null)).toBe(0);
    expect(opusPreSkipFromDescription(new Uint8Array(4))).toBe(0);
  });
});
