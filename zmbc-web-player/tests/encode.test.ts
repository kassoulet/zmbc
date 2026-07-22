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

// ── Wasm module load (dev build, works around V8/Node externref bug) ──

const wasmPath = fileURLToPath(
  new URL("../pkg-encoder-dev/zmbc_web_encoder_bg.wasm", import.meta.url),
);
const wasmModule = new WebAssembly.Module(readFileSync(wasmPath));

// ── RIFF chunk helpers (shared by fixture builders) ─────────────────────

const TAG_RIFF = new Uint8Array([0x52, 0x49, 0x46, 0x46]); // "RIFF"
const TAG_LIST = new Uint8Array([0x4c, 0x49, 0x53, 0x54]); // "LIST"
const TAG_00DC = new Uint8Array([0x30, 0x30, 0x64, 0x63]); // "00dc"
const TAG_01WB = new Uint8Array([0x30, 0x31, 0x77, 0x62]); // "01wb"
const TAG_AVIH = new Uint8Array([0x61, 0x76, 0x69, 0x68]); // "avih"
const TAG_STRH = new Uint8Array([0x73, 0x74, 0x72, 0x68]); // "strh"
const TAG_STRF = new Uint8Array([0x73, 0x74, 0x72, 0x66]); // "strf"
const TYPE_HDRL = new Uint8Array([0x68, 0x64, 0x72, 0x6c]); // "hdrl"
const TYPE_STRL = new Uint8Array([0x73, 0x74, 0x72, 0x6c]); // "strl"
const TYPE_MOVI = new Uint8Array([0x6d, 0x6f, 0x76, 0x69]); // "movi"
const TAG_AVI  = new Uint8Array([0x41, 0x56, 0x49, 0x20]); // "AVI "

/** Write a RIFF chunk: tag + u32le size + payload + optional pad byte. */
function chunk(tag: Uint8Array, payload: Uint8Array): Uint8Array {
  const pad = payload.length % 2;
  const out = new Uint8Array(8 + payload.length + pad);
  out.set(tag, 0);
  new DataView(out.buffer).setUint32(4, payload.length, true);
  out.set(payload, 8);
  return out;
}

/** Write a LIST chunk: "LIST" + list-type + contents. */
function list(listType: Uint8Array, content: Uint8Array): Uint8Array {
  const payload = new Uint8Array(4 + content.length);
  payload.set(listType, 0);
  payload.set(content, 4);
  return chunk(TAG_LIST, payload);
}

// ── Common AVI header structures ───────────────────────────────────────

/** Build the AVI header section (avih + strh + strf) for a 4×1 ZMBV video
 *  at 60 fps. Returns the raw bytes of the full `hdrl` LIST. */
function buildAviHdrl(): Uint8Array {
  const avih = new Uint8Array(56);
  new DataView(avih.buffer).setUint32(0, 25_000, true); // microsec_per_frame

  const strh = new Uint8Array(56);
  strh.set([0x76, 0x69, 0x64, 0x73], 0); // fccType = "vids"
  strh.set([0x5a, 0x4d, 0x42, 0x56], 4); // fccHandler = "ZMBV"
  new DataView(strh.buffer).setUint32(20, 1, true);  // dwScale = 1
  new DataView(strh.buffer).setUint32(24, 60, true); // dwRate = 60

  const strf = new Uint8Array(40);
  new DataView(strf.buffer).setUint32(0, 40, true);    // biSize
  new DataView(strf.buffer).setInt32(4, 4, true);       // biWidth = 4
  new DataView(strf.buffer).setInt32(8, 1, true);       // biHeight = 1
  new DataView(strf.buffer).setUint16(14, 8, true);     // biBitCount = 8
  strf.set([0x5a, 0x4d, 0x42, 0x56], 16);              // biCompression = "ZMBV"

  const strlList = list(TYPE_STRL, new Uint8Array([...chunk(TAG_STRH, strh), ...chunk(TAG_STRF, strf)]));
  return list(TYPE_HDRL, new Uint8Array([...chunk(TAG_AVIH, avih), ...strlList]));
}

/** Build a single uncompressed ZMBV keyframe payload (pal8, 4×1, 4 colours)
 *  suitable for use as a `00dc` chunk payload. */
function buildZmbvKeyframe(): Uint8Array {
  const header = new Uint8Array([0x01, 0, 1, 0, 4, 4, 4]); // flags=keyframe, ver=0.1, comp=0, fmt=pal8, bw=4, bh=4
  const palette = new Uint8Array(768);
  palette[0] = 255; palette[1] = 0;   palette[2] = 0;     // entry 0: red
  palette[3] = 0;   palette[4] = 255; palette[5] = 0;     // entry 1: green
  palette[6] = 0;   palette[7] = 0;   palette[8] = 255;   // entry 2: blue
  palette[9] = 255; palette[10] = 255; palette[11] = 255; // entry 3: white

  const pixels = new Uint8Array([0, 1, 2, 3]);

  const out = new Uint8Array(header.length + palette.length + pixels.length);
  out.set(header, 0);
  out.set(palette, header.length);
  out.set(pixels, header.length + palette.length);
  return out;
}

// ── Fixture builders ──────────────────────────────────────────────────

/** Build a minimal valid AVI with a single uncompressed ZMBV keyframe
 *  (pal8, 4×1 pixels). Returns the raw AVI bytes. */
function buildMinimalAvi(): Uint8Array {
  const hdrl = buildAviHdrl();
  const frame = buildZmbvKeyframe();
  const movi = list(TYPE_MOVI, chunk(TAG_00DC, frame));

  const form = new Uint8Array(4 + hdrl.length + movi.length);
  form.set(TAG_AVI, 0);
  form.set(hdrl, 4);
  form.set(movi, 4 + hdrl.length);

  return chunk(TAG_RIFF, form);
}

/** Build a multi-frame AVI containing `count` copies of the same ZMBV
 *  keyframe.  Useful for testing multi-GOP encoding. */
function buildMultiFrameAvi(count: number): Uint8Array {
  const hdrl = buildAviHdrl();
  const frame = buildZmbvKeyframe();

  // Pre-allocate the movi content buffer by computing total size.
  const frameChunk = chunk(TAG_00DC, frame);
  const moviContent = new Uint8Array(frameChunk.length * count);
  for (let i = 0; i < count; i++) {
    moviContent.set(frameChunk, i * frameChunk.length);
  }

  const movi = list(TYPE_MOVI, moviContent);
  const form = new Uint8Array(4 + hdrl.length + movi.length);
  form.set(TAG_AVI, 0);
  form.set(hdrl, 4);
  form.set(movi, 4 + hdrl.length);

  return chunk(TAG_RIFF, form);
}

/** Build a minimal AVI with a ZMBV video stream and a PCM audio stream.
 *
 * Video: pal8 4×1, 60 fps, single uncompressed keyframe
 * Audio: PCM 16-bit, stereo, 44100 Hz, single short audio chunk
 */
function buildAviWithAudio(): Uint8Array {
  // ── Video stream ──────────────────────────────────────────────────
  const vStrh = new Uint8Array(56);
  vStrh.set([0x76, 0x69, 0x64, 0x73], 0); // fccType = "vids"
  vStrh.set([0x5a, 0x4d, 0x42, 0x56], 4); // fccHandler = "ZMBV"
  new DataView(vStrh.buffer).setUint32(20, 1, true);
  new DataView(vStrh.buffer).setUint32(24, 60, true);

  const vStrf = new Uint8Array(40);
  new DataView(vStrf.buffer).setUint32(0, 40, true);
  new DataView(vStrf.buffer).setInt32(4, 4, true);
  new DataView(vStrf.buffer).setInt32(8, 1, true);
  new DataView(vStrf.buffer).setUint16(14, 8, true);
  vStrf.set([0x5a, 0x4d, 0x42, 0x56], 16); // biCompression = "ZMBV"

  // ── Audio stream ──────────────────────────────────────────────────
  const aStrh = new Uint8Array(56);
  aStrh.set([0x61, 0x75, 0x64, 0x73], 0); // fccType = "auds"
  aStrh.set([0x01, 0x00, 0x00, 0x00], 4); // fccHandler = 1 (PCM)
  new DataView(aStrh.buffer).setUint32(20, 1, true);    // dwScale = 1
  new DataView(aStrh.buffer).setUint32(24, 44100, true); // dwRate = 44100

  // WAVEFORMATEX (18 bytes): PCM, 2ch, 44100 Hz, 16-bit
  const aStrf = new Uint8Array(18);
  new DataView(aStrf.buffer).setUint16(0, 1, true);       // wFormatTag = PCM
  new DataView(aStrf.buffer).setUint16(2, 2, true);       // nChannels = 2
  new DataView(aStrf.buffer).setUint32(4, 44100, true);   // nSamplesPerSec
  new DataView(aStrf.buffer).setUint32(8, 176400, true);  // nAvgBytesPerSec
  new DataView(aStrf.buffer).setUint16(12, 4, true);      // nBlockAlign
  new DataView(aStrf.buffer).setUint16(14, 16, true);     // wBitsPerSample

  // ── Assemble hdrl ─────────────────────────────────────────────────
  const avih = new Uint8Array(56);
  new DataView(avih.buffer).setUint32(0, 25_000, true);

  const vStrl = list(TYPE_STRL, new Uint8Array([
    ...chunk(TAG_STRH, vStrh),
    ...chunk(TAG_STRF, vStrf),
  ]));

  const aStrl = list(TYPE_STRL, new Uint8Array([
    ...chunk(TAG_STRH, aStrh),
    ...chunk(TAG_STRF, aStrf),
  ]));

  const hdrl = list(TYPE_HDRL, new Uint8Array([
    ...chunk(TAG_AVIH, avih),
    ...vStrl,
    ...aStrl,
  ]));

  // ── Movi (video frame + audio chunk) ──────────────────────────────
  const frame = buildZmbvKeyframe();
  // A short PCM stereo 16-bit buffer: 4 samples = 16 bytes
  const pcmSamples = new Uint8Array(16);
  for (let i = 0; i < 4; i++) {
    const val = i % 2 === 0 ? 0 : 0x1000;
    new DataView(pcmSamples.buffer).setInt16(i * 2, val, true);     // left
    new DataView(pcmSamples.buffer).setInt16(i * 2 + 8, val, true); // right
  }

  const movi = list(TYPE_MOVI, new Uint8Array([
    ...chunk(TAG_00DC, frame),
    ...chunk(TAG_01WB, pcmSamples),
  ]));

  // ── RIFF wrapper ──────────────────────────────────────────────────
  const form = new Uint8Array(4 + hdrl.length + movi.length);
  form.set(TAG_AVI, 0);
  form.set(hdrl, 4);
  form.set(movi, 4 + hdrl.length);

  return chunk(TAG_RIFF, form);
}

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
  expect(zmbc.length).toBeGreaterThan(40);
  expect(new TextDecoder().decode(zmbc.slice(0, 4))).toBe("ZMBC");

  const dv = new DataView(zmbc.buffer, zmbc.byteOffset, zmbc.byteLength);
  // Offsets from FORMAT.md 40-byte header:
  expect(dv.getUint16(4, true)).toBe(1);                 // version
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

// ── RGB565 bitcount=32 fixture builders ──────────────────────────────────

/** Build a single uncompressed ZMBV keyframe payload (RGB565, 4×2, 8 colours)
 *  suitable for use as a `00dc` chunk payload.
 *  Structure: [flags(1)][ver_h(1)][ver_l(1)][comp=uncompressed(1)][fmt=rgb565(1)][bw(1)][bh(1)][pixels...]
 *  - flags=0x01 (keyframe), ver=0.1, comp=0 (uncompressed), fmt=6 (RGB565), bw=1, bh=1
 *  - pixel data: 8 px × 2 bytes = 16 bytes, RGB565 LE */
function buildRgb565Keyframe(): Uint8Array {
  const header = new Uint8Array([0x01, 0, 1, 0, 6, 1, 1]); // uncompressed rgb565
  // 8 pixels of distinct RGB565 colours
  const pixels = new Uint8Array([
    0x00, 0xF8, // red    (0xF800)
    0xE0, 0x07, // green  (0x07E0)
    0x1F, 0x00, // blue   (0x001F)
    0xFF, 0xFF, // white  (0xFFFF)
    0x00, 0x00, // black  (0x0000)
    0xE0, 0xFF, // yellow (0xFFE0)
    0xFF, 0x07, // cyan   (0x07FF)
    0x1F, 0xF8, // magenta(0xF81F)
  ]);

  const out = new Uint8Array(header.length + pixels.length);
  out.set(header, 0);
  out.set(pixels, header.length);
  return out;
}

/** Build an AVI header section with BITMAPINFOHEADER.biBitCount = 32
 *  (the misleading value ffmpeg/DOSBox writes), but 4×2 dimensions.
 *  Returns the raw bytes of the full `hdrl` LIST. */
function buildAviHdrlBitcount32(): Uint8Array {
  const avih = new Uint8Array(56);
  new DataView(avih.buffer).setUint32(0, 25_000, true);

  const strh = new Uint8Array(56);
  strh.set([0x76, 0x69, 0x64, 0x73], 0); // fccType = "vids"
  strh.set([0x5a, 0x4d, 0x42, 0x56], 4); // fccHandler = "ZMBV"
  new DataView(strh.buffer).setUint32(20, 1, true);  // dwScale = 1
  new DataView(strh.buffer).setUint32(24, 60, true); // dwRate = 60

  const strf = new Uint8Array(40);
  new DataView(strf.buffer).setUint32(0, 40, true);    // biSize
  new DataView(strf.buffer).setInt32(4, 4, true);       // biWidth = 4
  new DataView(strf.buffer).setInt32(8, 2, true);       // biHeight = 2
  // ⚠ biBitCount = 32 — WRONG for a 16bpp RGB565 stream!
  new DataView(strf.buffer).setUint16(14, 32, true);    // biBitCount = 32
  strf.set([0x5a, 0x4d, 0x42, 0x56], 16);              // biCompression = "ZMBV"

  const strlList = list(
    TYPE_STRL,
    new Uint8Array([...chunk(TAG_STRH, strh), ...chunk(TAG_STRF, strf)]),
  );
  return list(TYPE_HDRL, new Uint8Array([...chunk(TAG_AVIH, avih), ...strlList]));
}

/** Build a complete AVI file with a misleading biBitCount=32 header and
 *  an RGB565 (16 bpp) ZMBV keyframe. Returns the raw AVI bytes. */
function buildRgb565Bitcount32Avi(): Uint8Array {
  const hdrl = buildAviHdrlBitcount32();
  const frame = buildRgb565Keyframe();
  const movi = list(TYPE_MOVI, chunk(TAG_00DC, frame));

  const form = new Uint8Array(4 + hdrl.length + movi.length);
  form.set(TAG_AVI, 0);
  form.set(hdrl, 4);
  form.set(movi, 4 + hdrl.length);

  return chunk(TAG_RIFF, form);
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
    // 5 MB AVI, 320×200 pal8, 1000 frames
    const est = estimatePeakMemory(5_000_000, 320, 200, 1000);
    // raw_frames = 1000 × 320 × 200 × 4 = 256 MB
    // total = (5 + 256) × 1.2 ≈ 313 MB
    expect(est).toBeLessThan(400 * 1024 * 1024);
    expect(est).toBeGreaterThan(250 * 1024 * 1024);
  });

  it("exceeds warning threshold for large 1080p content", async () => {
    const { estimatePeakMemory } = await import("../src/encode");
    // 200 MB AVI, 1920×1080 xrgb8888, 5000 frames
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
    expect(meta!.audio_channels).toBe(2);           // stereo
    expect(meta!.audio_sample_rate).toBe(44100);     // 44.1 kHz
    expect(meta!.audio_bits_per_sample).toBe(16);    // 16-bit PCM
    expect(meta!.is_zmbv).toBe(true);
    expect(meta!.frame_count).toBe(1);

    meta!.free();
  });

  it("probe_avi_details throws on garbage input", async () => {
    const { default: init, probe_avi_details } = await import("zmbc-web-encoder");
    await init(wasmModule);

    // probe_avi_details propagates AVI parse errors as JS exceptions.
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

    // With 1 frame and gop_size=1 → exactly 1 GOP → callback fires once.
    expect(progressFn).toHaveBeenCalledTimes(1);
    expect(progressFn).toHaveBeenCalledWith(1.0); // 1/1 = 1.0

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

    // 3 frames, gop_size=1 → 3 GOPs → callback fires 3 times.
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
    // Regression fence: ffmpeg/DOSBox write biBitCount=32 in the AVI
    // header even when the ZMBV stream is 16 bpp (RGB565). The encoder
    // must use the stream's actual pixel format, not the header's wrong
    // value — otherwise it expects width*height*4 bytes per frame and
    // throws "truncated frame" when it only gets width*height*2.
    const { default: init, encode_avi } = await import("zmbc-web-encoder");
    await init(wasmModule);

    const avi = buildRgb565Bitcount32Avi();
    const zmbc = encode_avi(avi, 1, 19, 1);

    // Verify the output .zmbc uses Rgb565 (0x10), not Xrgb8888 (0x20)
    // from the misleading AVI header.
    assertValidZmbcHeader(zmbc, {
      width: 4,
      height: 2,
      frameCount: 1,
      compression: 1, // Zstd
      pixelFormat: 0x10, // Rgb565, not 0x08 (Pal8) or 0x20 (Xrgb8888)
    });
  });
});
