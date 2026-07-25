/**
 * End-to-end test for the zmbc-web-encoder wasm module.
 *
 * Builds a minimal AVI file containing a single uncompressed ZMBV keyframe
 * (pal8, 4×1 px), then exercises the full wasm API:
 *   - `probe_avi()`        — quick ZMBV detection
 *   - `probe_avi_details()` — full metadata extraction
 *   - `encode_avi()`         — full AVI → .zmbc conversion
 *   - `encode_avi_with_progress()`  — same, with per-GOP progress callback
 *   - progress callback fires exactly once (1 GOP)
 *
 * The fixture is built in pure TypeScript so there are no external fixture
 * file dependencies.
 */

import { describe, it, expect, vi, beforeAll } from "vitest";
import { readFileSync } from "fs";
import { fileURLToPath } from "url";

import {
  buildMinimalAvi,
  buildMultiFrameAvi,
  buildAviWithAudio,
  buildRgb565Bitcount32Avi,
} from "./_avi-fixtures";

// ── Wasm module load (dev build, works around V8/Node externref bug) ──

const wasmPath = fileURLToPath(
  new URL("../pkg-encoder-dev/zmbc_web_encoder_bg.wasm", import.meta.url),
);
const wasmModule = new WebAssembly.Module(readFileSync(wasmPath));

// ── .zmbc header validation helper ───────────────────────────────────

/** Validate that a .zmbc output buffer starts with a conformant header
 *  matching the expected fixture parameters. */
function assertValidZmbcHeader(zmbc: Uint8Array, opts: {
  width: number;
  height: number;
  frameCount: number;
  compression: number; // 0 = zlib, 1 = zstd
  fpsNum?: number;
  fpsDen?: number;
  pixelFormat?: number; // 0x08=Pal8, 0x10=Rgb565, 0x20=Xrgb8888 (default 0x08)
}): void {
  // auto-detect chunked vs flat format, extract 36-byte flat header.
  const HEADER_SIZE = 36;
  function getFlatHeader(buf: Uint8Array): DataView {
    const isChunked = buf.length >= 44
      && new TextDecoder().decode(buf.slice(0, 4)) === "ZMBC"
      && new DataView(buf.buffer, buf.byteOffset, 8).getUint32(4, true) === (HEADER_SIZE - 4);
    if (isChunked) {
      // Chunked: ZMBC chunk (44 bytes). Extract 32-byte content, prepend MAGIC.
      const flat = new Uint8Array(HEADER_SIZE);
      flat.set(new Uint8Array([0x5A, 0x4D, 0x42, 0x43]), 0); // MAGIC
      flat.set(buf.subarray(12, 12 + (HEADER_SIZE - 4)), 4);
      return new DataView(flat.buffer, flat.byteOffset, HEADER_SIZE);
    }
    // Flat format: 36-byte header.
    expect(buf.length).toBeGreaterThan(HEADER_SIZE);
    return new DataView(buf.buffer, buf.byteOffset, HEADER_SIZE);
  }

  const dv = getFlatHeader(zmbc);
  expect(zmbc.length).toBeGreaterThan(HEADER_SIZE);
  expect(new TextDecoder().decode(zmbc.slice(0, 4))).toBe("ZMBC");

  // Offsets from FORMAT.md 36-byte header (absolute):
  expect(dv.getUint16(4, true)).toBe(1);                   // version
  expect(dv.getUint16(6, true)).toBe(opts.width);
  expect(dv.getUint16(8, true)).toBe(opts.height);
  const expectedPf = opts.pixelFormat ?? 0x08;
  expect(dv.getUint8(10)).toBe(expectedPf);                // pixel format
  expect(dv.getUint8(11)).toBe(opts.compression);          // Zstd/Zlib
  expect(dv.getUint8(12)).toBe(0);                         // AudioCodec::None
  expect(dv.getUint8(13)).toBe(0);                         // audio_channels = 0
  expect(dv.getUint8(14)).toBe(0);                         // audio_bits_per_sample = 0
  expect(dv.getUint32(15, true)).toBe(0);                  // audio_sample_rate = 0
  expect(dv.getUint32(19, true)).toBe(opts.fpsNum ?? 60);  // framerate_num
  expect(dv.getUint32(23, true)).toBe(opts.fpsDen ?? 1);   // framerate_den
  expect(dv.getUint32(27, true)).toBe(opts.frameCount);    // frame_count
  // Flags byte (offset 31): should have footer_index bit set (0x01).
  expect(dv.getUint8(31) & 0x01).toBe(1);                  // has_footer_index
}

// ── estimatePeakMemory unit tests ───────────────────────────────────────
// These tests import encode.ts which transitively imports router.ts (needs
// window).  Stub minimal DOM globals before the first dynamic import.
beforeAll(() => {
  (globalThis as any).window = {
    addEventListener: () => {},
    location: { hash: "" },
  };
  (globalThis as any).document = {
    getElementById: () => null,
    createElement: () => ({}),
    body: null,
  };
  (globalThis as any).history = {};
  (globalThis as any).setTimeout = (fn: Function) => fn();
});

describe("estimatePeakMemory", () => {
  it("returns 0 for an empty file", async () => {
    const { estimatePeakMemory } = await import("../src/encode");
    expect(estimatePeakMemory(0, 0, 0, 0)).toBe(0);
  });

  it("estimates memory for a small file below the warning threshold", async () => {
    const { estimatePeakMemory } = await import("../src/encode");
    const est = estimatePeakMemory(5_000_000, 320, 200, 1000);
    expect(est).toBeLessThan(400 * 1024 * 1024);
    expect(est).toBeGreaterThan(250 * 1024 * 1024);
  });

  it("exceeds warning threshold for large 1080p content", async () => {
    const { estimatePeakMemory } = await import("../src/encode");
    const est = estimatePeakMemory(200_000_000, 1920, 1080, 5000);
    expect(est).toBeGreaterThan(800 * 1024 * 1024);
    expect(est).toBeGreaterThan(1.5 * 1024 * 1024 * 1024);
  });

  it("grows linearly with frame count", async () => {
    const { estimatePeakMemory } = await import("../src/encode");
    const a = estimatePeakMemory(0, 100, 100, 100);
    const b = estimatePeakMemory(0, 100, 100, 200);
    const ratio = b / a;
    expect(ratio).toBe(2.0);
  });

  it("includes the AVI file size in the estimate", async () => {
    const { estimatePeakMemory } = await import("../src/encode");
    const withoutFile = estimatePeakMemory(0, 10, 10, 10);
    const withFile = estimatePeakMemory(1_000_000, 10, 10, 10);
    const diff = withFile - withoutFile;
    expect(diff).toBe(1_200_000);
  });
});

// ── Integration tests ──────────────────────────────────────────────────

describe("zmbc-web-encoder wasm API", () => {
  let aviBytes: Uint8Array;

  beforeAll(() => {
    aviBytes = buildMinimalAvi();
  });

  it("probe_avi detects ZMBV in the fixture", async () => {
    const { default: init, probe_avi } = await import("zmbc-web-encoder");
    await init(wasmModule);

    expect(probe_avi(aviBytes)).toBe(true);
  });

  it("probe_avi returns false for non-AVI garbage", async () => {
    const { default: init, probe_avi } = await import("zmbc-web-encoder");
    await init(wasmModule);

    expect(probe_avi(new Uint8Array(0))).toBe(false);
    expect(probe_avi(new Uint8Array([0, 1, 2]))).toBe(false);
  });

  it("probe_avi_details returns correct metadata", async () => {
    const { default: init, probe_avi_details } = await import("zmbc-web-encoder");
    await init(wasmModule);

    const meta = probe_avi_details(aviBytes);
    expect(meta).not.toBeUndefined();
    expect(meta!.width).toBe(4);
    expect(meta!.height).toBe(1);
    expect(meta!.is_zmbv).toBe(true);
    expect(meta!.frame_count).toBe(1);
    expect(meta!.fps_num).toBe(60);
    expect(meta!.fps_den).toBe(1);
    expect(meta!.has_audio).toBe(false);

    meta!.free();
  });

  it("probe_avi_details reports audio metadata for AVI with PCM audio", async () => {
    const { default: init, probe_avi_details } = await import("zmbc-web-encoder");
    await init(wasmModule);

    const avi = buildAviWithAudio();
    const meta = probe_avi_details(avi);
    expect(meta).not.toBeUndefined();
    expect(meta!.has_audio).toBe(true);
    expect(meta!.audio_channels).toBe(2);
    expect(meta!.audio_sample_rate).toBe(44100);
    expect(meta!.audio_bits_per_sample).toBe(16);
    expect(meta!.is_zmbv).toBe(true);
    expect(meta!.frame_count).toBe(1);

    meta!.free();
  });

  it("probe_avi_details throws on garbage input", async () => {
    const { default: init, probe_avi_details } = await import("zmbc-web-encoder");
    await init(wasmModule);

    expect(() => probe_avi_details(new Uint8Array(0))).toThrow();
    expect(() => probe_avi_details(new Uint8Array([0, 1, 2]))).toThrow();
  });

  it("encode_avi produces a valid .zmbc with correct header", async () => {
    const { default: init, encode_avi } = await import("zmbc-web-encoder");
    await init(wasmModule);

    const zmbc = encode_avi(aviBytes, 1, 19, 1);
    assertValidZmbcHeader(zmbc, {
      width: 4,
      height: 1,
      frameCount: 1,
      compression: 1, // Zstd
    });
  });

  it("encode_avi rejects non-ZMBV AVI input", async () => {
    const { default: init, encode_avi } = await import("zmbc-web-encoder");
    await init(wasmModule);

    expect(() => encode_avi(new Uint8Array(100), 1, 19, 1)).toThrow();
  });

  it("encode_avi_with_progress fires the progress callback", async () => {
    const { default: init, encode_avi_with_progress } = await import("zmbc-web-encoder");
    await init(wasmModule);

    const progressFn = vi.fn();
    const zmbc = encode_avi_with_progress(aviBytes, 0, 6, 1, progressFn);

    expect(progressFn).toHaveBeenCalledTimes(1);
    expect(progressFn).toHaveBeenCalledWith(1.0);

    assertValidZmbcHeader(zmbc, {
      width: 4,
      height: 1,
      frameCount: 1,
      compression: 0, // Zlib
    });
  });

  it("encode_avi_with_progress fires for each GOP with multiple GOPs", async () => {
    const { default: init, encode_avi_with_progress } = await import("zmbc-web-encoder");
    await init(wasmModule);

    const multiAvi = buildMultiFrameAvi(3);

    const progressFn = vi.fn();
    const zmbc = encode_avi_with_progress(multiAvi, 0, 6, 1, progressFn);

    expect(progressFn).toHaveBeenCalledTimes(3);
    expect(progressFn.mock.calls[0][0]).toBeCloseTo(1 / 3, 2);
    expect(progressFn.mock.calls[1][0]).toBeCloseTo(2 / 3, 2);
    expect(progressFn.mock.calls[2][0]).toBe(1.0);

    assertValidZmbcHeader(zmbc, {
      width: 4,
      height: 1,
      frameCount: 3,
      compression: 0, // Zlib
    });
  });

  it("encode_avi correctly handles misleading biBitCount=32 header with RGB565 stream", async () => {
    const { default: init, encode_avi } = await import("zmbc-web-encoder");
    await init(wasmModule);

    const avi = buildRgb565Bitcount32Avi();
    const zmbc = encode_avi(avi, 1, 19, 1);

    assertValidZmbcHeader(zmbc, {
      width: 4,
      height: 2,
      frameCount: 1,
      compression: 1, // Zstd
      pixelFormat: 0x10, // Rgb565, not 0x08 (Pal8) or 0x20 (Xrgb8888)
    });
  });
});
