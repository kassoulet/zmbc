/**
 * End-to-end test for the zmbc-encoder-wasm wasm module.
 *
 * Builds a minimal AVI file containing a single uncompressed ZMBV keyframe
 * (pal8, 4×1 px), then exercises the full wasm API:
 *   - `probe_avi()`        — quick ZMBV detection
 *   - `probe_avi_details()` — full metadata extraction
 *   - `encode_avi()`         — full AVI → .zmbc conversion
 *   - `encode_avi_with_progress()`  — same, with a per-GOP progress
 *     callback (monotonic → 1.0; no probe phase — per-GOP integer-zoom
 *     detection decides during the encode pass itself)
 *   - DOSBox zero-length `00dc` chunk regression (empty "screen unchanged"
 *     markers are skipped, matching ffmpeg's demuxer)
 *
 * The fixtures are built in pure TypeScript so there are no external fixture
 * file dependencies.
 */

import { describe, it, expect, vi, beforeAll } from "vitest";
import { readFileSync } from "fs";
import { fileURLToPath } from "url";

import { readMetaPairs } from "zmbc-web-player-shared/meta-stamp";

import {
  buildMinimalAvi,
  buildMultiFrameAvi,
  buildAviWithAudio,
  buildRgb565Bitcount32Avi,
  buildAviWithEmptyChunks,
  buildAviAllEmptyChunks,
  buildScaledAvi,
} from "./_avi-fixtures";

// ── Wasm module load (dev build, works around V8/Node externref bug) ──

const wasmPath = fileURLToPath(
  new URL("../pkg-encoder-dev/zmbc_encoder_wasm_bg.wasm", import.meta.url),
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
  // Auto-detect chunked vs flat format, extract 36-byte flat header.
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
  // Flags byte (offset 31): the at-start ZIDX index needs no index-layout
  // flag, so a no-audio encode sets nothing.
  expect(dv.getUint8(31)).toBe(0);                         // flags
  // u24 LE GOP count at offset 33..35 — back-patched by the encoder.
  const gopCount = dv.getUint8(33) | (dv.getUint8(34) << 8) | (dv.getUint8(35) << 16);
  expect(gopCount).toBeGreaterThan(0);                     // gop_count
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
    documentElement: { toggleAttribute: () => {} },
  };
  (globalThis as any).history = {};
  (globalThis as any).setTimeout = (fn: Function) => fn();
});

describe("estimatePeakMemory", () => {
  it("returns 0 for an empty file", async () => {
    const { estimatePeakMemory } = await import("../src/encode");
    expect(estimatePeakMemory(0, 0, 0, 0)).toBe(0);
  });

  it("stays well under the warning threshold for a typical DOSBox capture", async () => {
    const { estimatePeakMemory } = await import("../src/encode");
    // 5 MB AVI, 320x200, 255-frame GOP: input + output + one GOP of
    // decoded frames ≈ 12 MB + 65 MB.
    const est = estimatePeakMemory(5_000_000, 320, 200, 255);
    expect(est).toBeLessThan(100 * 1024 * 1024);
  });

  it("is bounded by the GOP, not by how long the capture is", async () => {
    // The regression this guards: the frame term used to be `frameCount`,
    // implying the encoder holds every decoded frame. It holds one GOP. A
    // 50 MB / 50 000-frame 320x200 capture used to estimate ~12 GB and trip the
    // danger threshold; the real peak is a fraction of that. Asserting the
    // absolute bound is the point — the frame count is no longer even an input.
    const { estimatePeakMemory } = await import("../src/encode");
    const est = estimatePeakMemory(50_000_000, 320, 200, 256);
    expect(est).toBeLessThan(200 * 1024 * 1024);
    const oldModel = Math.round((50_000_000 + 50_000 * 320 * 200 * 4) * 1.2);
    expect(oldModel).toBeGreaterThan(1.5 * 1024 * 1024 * 1024);
  });

  it("grows linearly with GOP size", async () => {
    const { estimatePeakMemory } = await import("../src/encode");
    const a = estimatePeakMemory(0, 100, 100, 100);
    const b = estimatePeakMemory(0, 100, 100, 200);
    expect(b / a).toBe(2.0);
  });

  it("exceeds the warning threshold for a large 1080p source", async () => {
    const { estimatePeakMemory } = await import("../src/encode");
    // A 1 GB 1080p AVI: input + output alone is 2 GB before frames.
    const est = estimatePeakMemory(1024 * 1024 * 1024, 1920, 1080, 256);
    expect(est).toBeGreaterThan(1.5 * 1024 * 1024 * 1024);
  });

  it("counts the AVI twice — it stays resident while the output accumulates", async () => {
    const { estimatePeakMemory } = await import("../src/encode");
    const withoutFile = estimatePeakMemory(0, 10, 10, 10);
    const withFile = estimatePeakMemory(1_000_000, 10, 10, 10);
    // 2 x 1 MB x 1.2 overhead.
    expect(withFile - withoutFile).toBe(2_400_000);
  });

  it("treats an auto (0) GOP size as no frame buffer rather than NaN", async () => {
    const { estimatePeakMemory } = await import("../src/encode");
    // Callers resolve 0 -> the default before calling; be robust regardless.
    expect(estimatePeakMemory(1_000_000, 320, 200, 0)).toBe(2_400_000);
  });
});

// ── Integration tests ──────────────────────────────────────────────────

describe("zmbc-encoder-wasm wasm API", () => {
  let aviBytes: Uint8Array;

  beforeAll(() => {
    aviBytes = buildMinimalAvi();
  });

  it("probe_avi detects ZMBV in the fixture", async () => {
    const { default: init, probe_avi } = await import("zmbc-encoder-wasm");
    await init(wasmModule);

    expect(probe_avi(aviBytes)).toBe(true);
  });

  it("probe_avi returns false for non-AVI garbage", async () => {
    const { default: init, probe_avi } = await import("zmbc-encoder-wasm");
    await init(wasmModule);

    expect(probe_avi(new Uint8Array(0))).toBe(false);
    expect(probe_avi(new Uint8Array([0, 1, 2]))).toBe(false);
  });

  it("probe_avi_details returns correct metadata", async () => {
    const { default: init, probe_avi_details } = await import("zmbc-encoder-wasm");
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
    const { default: init, probe_avi_details } = await import("zmbc-encoder-wasm");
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
    const { default: init, probe_avi_details } = await import("zmbc-encoder-wasm");
    await init(wasmModule);

    expect(() => probe_avi_details(new Uint8Array(0))).toThrow();
    expect(() => probe_avi_details(new Uint8Array([0, 1, 2]))).toThrow();
  });

  it("encode_avi produces a valid .zmbc with correct header", async () => {
    const { default: init, encode_avi } = await import("zmbc-encoder-wasm");
    await init(wasmModule);

    const zmbc = encode_avi(aviBytes, 1, 19, 1);
    assertValidZmbcHeader(zmbc, {
      width: 4,
      height: 1,
      frameCount: 1,
      compression: 1, // Zstd
    });
  });

  it("encode_avi stamps the compression it applied into the META chunk", async () => {
    const { default: init, encode_avi } = await import("zmbc-encoder-wasm");
    await init(wasmModule);

    const metaOf = async (zmbc: Uint8Array): Promise<Record<string, string>> =>
      Object.fromEntries(await readMetaPairs(new Blob([zmbc as BlobPart])));

    // The level the caller asked for, not the default.
    expect(await metaOf(encode_avi(aviBytes, 1, 17, 1))).toMatchObject({
      compression: "zstd",
      compression_level: "17",
    });
    // 0 is the encoder's "default" — report the level it actually applied.
    expect(await metaOf(encode_avi(aviBytes, 1, 0, 1))).toMatchObject({
      compression: "zstd",
      compression_level: "19",
    });
    // Zlib has no UI control: the wasm encoder pins it to 6, and the file
    // must say so instead of leaving the report guessing.
    expect(await metaOf(encode_avi(aviBytes, 0, 0, 1))).toMatchObject({
      compression: "zlib",
      compression_level: "6",
    });
  });

  it("encode_avi rejects non-ZMBV AVI input", async () => {
    const { default: init, encode_avi } = await import("zmbc-encoder-wasm");
    await init(wasmModule);

    expect(() => encode_avi(new Uint8Array(100), 1, 19, 1)).toThrow();
  });

  it("encode_avi_with_progress fires the progress callback", async () => {
    const { default: init, encode_avi_with_progress } = await import("zmbc-encoder-wasm");
    await init(wasmModule);

    const progressFn = vi.fn();
    const zmbc = encode_avi_with_progress(aviBytes, 0, 6, 1, progressFn);

    // No probe phase — the zoom decision is made per-GOP during the
    // encode pass, so progress fires on an initial tick (~0.01) and on each
    // completed GOP, ending at exactly 1.0. Must be monotonic non-decreasing.
    const values = progressFn.mock.calls.map((c) => c[0] as number);
    expect(values.length).toBeGreaterThanOrEqual(2);
    expect(values[0]).toBeGreaterThan(0);
    expect(values[values.length - 1]).toBe(1.0);
    for (let i = 1; i < values.length; i++) {
      expect(values[i]).toBeGreaterThanOrEqual(values[i - 1]);
    }

    assertValidZmbcHeader(zmbc, {
      width: 4,
      height: 1,
      frameCount: 1,
      compression: 0, // Zlib
    });
  });

  it("encode_avi_with_progress fires for each GOP with multiple GOPs", async () => {
    const { default: init, encode_avi_with_progress } = await import("zmbc-encoder-wasm");
    await init(wasmModule);

    const multiAvi = buildMultiFrameAvi(3);

    const progressFn = vi.fn();
    const zmbc = encode_avi_with_progress(multiAvi, 0, 6, 1, progressFn);

    // No probe phase — per-GOP progress spans the whole bar. The
    // final three ticks must be the direct per-GOP fractions 1/3, 2/3, 1.0,
    // in order and monotonic.
    const values = progressFn.mock.calls.map((c) => c[0] as number);
    expect(values.length).toBeGreaterThan(3);
    expect(values[values.length - 3]).toBeCloseTo(1 / 3, 2);
    expect(values[values.length - 2]).toBeCloseTo(2 / 3, 2);
    expect(values[values.length - 1]).toBe(1.0);
    for (let i = 1; i < values.length; i++) {
      expect(values[i]).toBeGreaterThanOrEqual(values[i - 1]);
    }

    assertValidZmbcHeader(zmbc, {
      width: 4,
      height: 1,
      frameCount: 3,
      compression: 0, // Zlib
    });
  });

  it("encode_avi_with_progress fires early and monotonically for many-frame AVIs (no probe phase)", async () => {
    const { default: init, encode_avi_with_progress } = await import("zmbc-encoder-wasm");
    await init(wasmModule);

    // 320 frames, GOP size 64 → 5 GOPs. Per-GOP integer-zoom detection
    // removed the content-zoom probe pass entirely: the zoom decision is made per-GOP during the
    // encode pass, so the progress bar moves immediately and per-GOP — the
    // old ~5/6-stream probe (a frozen bar for minutes on large files) is
    // gone. Exactly one tick per GOP, plus the initial ~1% tick.
    const manyAvi = buildMultiFrameAvi(320);
    const gopSize = 64;
    const totalGops = Math.ceil(320 / gopSize);

    const progressFn = vi.fn();
    const zmbc = encode_avi_with_progress(manyAvi, 0, 6, gopSize, progressFn);

    const values = progressFn.mock.calls.map((c) => c[0] as number);

    // Early tick: the first callback is the ~1% initial tick, not the
    // first GOP completion (~20%).
    expect(values[0]).toBeCloseTo(0.01, 2);

    // At most one per-GOP tick + the initial tick (no probe-phase flood);
    // >= rather than == so a future trailing-partial-GOP guard that emits
    // an extra tick can't break the regression lock.
    expect(values.length).toBeGreaterThanOrEqual(totalGops + 1);

    // Monotonic non-decreasing across the whole encode.
    for (let i = 1; i < values.length; i++) {
      expect(values[i]).toBeGreaterThanOrEqual(values[i - 1]);
    }

    // Per-GOP fractions span the whole bar, ending at exactly 1.0.
    expect(values[values.length - totalGops]).toBeCloseTo(1 / totalGops, 2);
    expect(values[values.length - 1]).toBe(1.0);

    assertValidZmbcHeader(zmbc, {
      width: 4,
      height: 1,
      frameCount: 320,
      compression: 0, // Zlib
    });
  });

  it("encode_avi correctly handles misleading biBitCount=32 header with RGB565 stream", async () => {
    const { default: init, encode_avi } = await import("zmbc-encoder-wasm");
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

  // ── DOSBox zero-length video chunks regression (§2026-07-31) ─────────
  // Real DOSBox captures contain empty `00dc` chunks ("screen unchanged"
  // markers). ffmpeg's demuxer drops them; the WASM encoder must too, or
  // the ZMBV decoder fails with "empty frame payload". This regression
  // covers the fix end-to-end through the wasm module.

  it("probe_avi_details skips DOSBox zero-length video chunks", async () => {
    const { default: init, probe_avi_details } = await import("zmbc-encoder-wasm");
    await init(wasmModule);

    const avi = buildAviWithEmptyChunks();
    const meta = probe_avi_details(avi);
    expect(meta).not.toBeUndefined();
    expect(meta!.is_zmbv).toBe(true);
    // 3 chunks (keyframe, empty, keyframe) → 2 real frames.
    expect(meta!.frame_count).toBe(2);

    meta!.free();
  });

  it("encode_avi skips DOSBox zero-length video chunks", async () => {
    const { default: init, encode_avi } = await import("zmbc-encoder-wasm");
    await init(wasmModule);

    const avi = buildAviWithEmptyChunks();
    // Must not throw "empty frame payload"; frame_count = 2, not 3.
    const zmbc = encode_avi(avi, 1, 19, 1);

    assertValidZmbcHeader(zmbc, {
      width: 4,
      height: 1,
      frameCount: 2,
      compression: 1, // Zstd
    });
  });

  it("probe_avi_details reports 0 frames for all-empty AVI", async () => {
    const { default: init, probe_avi_details } = await import("zmbc-encoder-wasm");
    await init(wasmModule);

    // Degenerate edge case: every video chunk is zero-length.
    const avi = buildAviAllEmptyChunks();
    const meta = probe_avi_details(avi);
    expect(meta).not.toBeUndefined();
    expect(meta!.frame_count).toBe(0);
    meta!.free();
  });

  it("encode_avi rejects all-empty AVI with a clean error", async () => {
    const { default: init, encode_avi } = await import("zmbc-encoder-wasm");
    await init(wasmModule);

    // No real frames after skipping the empty chunks → the encoder must
    // fail with a clear error, not panic or emit a corrupt file.
    expect(() => encode_avi(buildAviAllEmptyChunks(), 1, 19, 1)).toThrow(/0 video frames/);
  });

  it("AviFrameSource codes an integer-scaled capture at its base size", async () => {
    const { default: init, AviFrameSource } = await import("zmbc-encoder-wasm");
    await init(wasmModule);

    // 512×384 capture of a 256×192 framebuffer: every 2×2 block is uniform
    // and no 4×4 block is, exactly what a 2×-zoomed DOS screen looks like.
    const avi = buildScaledAvi(512, 384, 2, 3);

    // The scan reads keyframes only and reports the factor; it consumes its
    // own source, so the encoder opens a second one.
    const scanner = new AviFrameSource(avi);
    expect(scanner.scanIntegerScale()).toBe(2);
    scanner.free();

    const source = new AviFrameSource(avi);
    expect([source.width, source.height]).toEqual([512, 384]);
    source.setIntegerScale(2);
    try {
      let frames = 0;
      for (let frame = source.nextFrame(); frame; frame = source.nextFrame()) {
        // The frame carries its coded size, and its pixels are the base, not
        // the capture's 2× upscale.
        expect([frame.width, frame.height]).toEqual([256, 192]);
        expect(frame.rgba.length).toBe(256 * 192 * 4);
        // Base pixels 0 and 1 of the first row: shades 0 and 1 of the weave.
        expect(Array.from(frame.rgba.subarray(0, 4))).toEqual([0, 0, 0, 255]);
        expect(Array.from(frame.rgba.subarray(4, 8))).toEqual([36, 36, 36, 255]);
        frames++;
      }
      expect(frames).toBe(3);
    } finally {
      source.free();
    }

    // Native content is left alone: no keyframe exposes a factor.
    const native = new AviFrameSource(buildScaledAvi(320, 240, 1, 1));
    expect(native.scanIntegerScale()).toBe(0);
    native.free();

    // Nor is a blocky 320×240 screen: its 2×/4× bases are too small to be a
    // framebuffer, so it keeps its own size rather than shrinking to 80×60.
    const blocky = new AviFrameSource(buildScaledAvi(320, 240, 4, 1));
    expect(blocky.scanIntegerScale()).toBe(0);
    blocky.free();
  });

  // NOTE: `encode_avi_with_audio_codec_quality_and_thumbgrid` (the in-pass
  // thumbgrid export) is intentionally NOT exercised here. Its AVIF work
  // (ravif) runs against the *dev* wasm build in this file, which is
  // unoptimized and takes minutes per render. The in-pass == second-pass
  // equality is covered by the host unit test
  // `thumbgrid::tests::in_pass_grid_and_poster_match_the_second_pass`, and
  // the real flow (release wasm) by the Playwright
  // `tests/encode-thumbgrid-preview.spec.ts`.
});
