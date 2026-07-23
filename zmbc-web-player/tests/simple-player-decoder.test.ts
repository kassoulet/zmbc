import { describe, it, expect } from "vitest";
import { readFileSync } from "fs";
import { fileURLToPath } from "url";
import {
  classifyInnerChunkFlag,
  Decoder,
  INNER_CHUNK_FLAGS,
  INNER_FLAG_HAS_PALETTE,
  INNER_FLAG_KEYFRAME,
  INNER_FLAG_SKIP_FRAME,
  INNER_FLAG_SUB_FILTER,
  ZmbcRemoteFile,
} from "zmbc-web-player-shared/decoder";

/**
 * Integration test: decode every frame in a GOP-encoded .zmbc fixture
 * and assert that all frames are returned and are visually distinct.
 *
 * This is a regression test for the bug where the web player only
 * displayed keyframes because it conflated per-GOP and per-frame
 * indices in the streaming decoder.
 */
describe("Decoder GOP decoding", () => {
  it("decodes all frames from a single GOP fixture", async () => {
    // Tests use the dev wasm build (pkg-dev) to work around a Node/V8
    // issue with release-optimized wasm-bindgen externref tables.
    const wasmPath = fileURLToPath(
      new URL("../pkg-dev/zmbc_decoder_wasm_bg.wasm", import.meta.url),
    );
    // Compile the module synchronously to avoid a V8/Node bug where async
    // instantiation from a Buffer/ArrayBuffer can misconfigure the externref
    // table and cause `table.grow()` to fail.
    const wasmModule = new WebAssembly.Module(readFileSync(wasmPath));

    const fixturePath = fileURLToPath(
      new URL("../tests/fixtures/gop_3frames.zmbc", import.meta.url),
    );
    const buf = readFileSync(fixturePath);

    const decoder = new Decoder();
    await decoder.initWasm(wasmModule);
    decoder.loadFromArrayBuffer(
      buf.buffer.slice(buf.byteOffset, buf.byteOffset + buf.byteLength),
    );

    expect(decoder.frameCount).toBe(3);

    const frames: Uint8Array[] = [];
    for (let i = 0; i < decoder.frameCount; i++) {
      frames.push(await decoder.decodeFrame(i));
    }

    // All three frames should be returned.
    expect(frames).toHaveLength(3);

    // Each frame should be the same size (8×8 RGBA = 256 bytes).
    for (const f of frames) {
      expect(f.length).toBe(256);
    }

    // The frames should not be identical (they were generated with
    // distinct pixels).
    const arraysEqual = (a: Uint8Array, b: Uint8Array) => {
      if (a.length !== b.length) return false;
      for (let i = 0; i < a.length; i++) {
        if (a[i] !== b[i]) return false;
      }
      return true;
    };

    expect(arraysEqual(frames[0], frames[1])).toBe(false);
    expect(arraysEqual(frames[1], frames[2])).toBe(false);
    expect(arraysEqual(frames[0], frames[2])).toBe(false);

    // Stronger assertion: the first pixel of each frame follows the
    // deterministic RGB565 pattern used by the fixture generator.
    // Frame f uses raw green value g = f * 32; raw_to_rgba expands it
    // to 8-bit as (g << 2) | (g >> 4).
    const firstPixel = (frame: Uint8Array) => frame.slice(0, 4);
    expect(firstPixel(frames[0])).toEqual(new Uint8Array([0, 0, 0, 255]));
    expect(firstPixel(frames[1])).toEqual(new Uint8Array([0, 32, 0, 255]));
    expect(firstPixel(frames[2])).toEqual(new Uint8Array([0, 65, 0, 255]));
  });
});

// ── §6.15 SKIP-frame TS-side wire-format distribution ───────────────────
//
// The Rust/wasm layer transparently handles §6.15 SKIP-frame chunks
// inside `decode_gop_atomic` (the GOP walker calls `apply_delta` which
// early-returns `Ok(1)` on bit-3-set deltas). The TS-side mirroring
// here is a pure-function helper that classifies the inner-ZMBV
// chunk-flag byte distribution in any synthetic or pre-fetched
// chunk-header sequence without round-tripping the compressed
// payload through the full WASM pipeline. This is the building block
// for any future streaming pre-scanner / OSD telemetry that wants
// per-chunk semantics ("3 SKIP-frames in this GOP body").
//
// `INNER_CHUNK_FLAGS.SKIP_FRAME` is the constant the Rust side uses
// for `INNER_FLAG_SKIP_FRAME`; they MUST stay equal across both
// languages so a future cross-language test fixture can be valid.
// See ROADMAP §6.15 + FORMAT.md §Keyframe flags byte.

describe("Inner-ZMBV chunk flag classification (§6.15 SKIP-frame wire-format)", () => {
  it("constant values mirror zmbc-core/src/decode.rs::INNER_FLAG_*", () => {
    // This is the cross-language constant pin — drift between Rust
    // and TS values would silently corrupt all SKIP-frame chunks.
    expect(INNER_CHUNK_FLAGS.KEYFRAME).toBe(0x01);
    expect(INNER_CHUNK_FLAGS.HAS_PALETTE).toBe(0x02);
    expect(INNER_CHUNK_FLAGS.SUB_FILTER).toBe(0x04);
    expect(INNER_CHUNK_FLAGS.SKIP_FRAME).toBe(0x08);

    // Top-level grep-friendly aliases mirroring the Rust
    // `INNER_FLAG_*` named constants in `zmbc-core/src/decode.rs`.
    // A repo-wide grep for `INNER_FLAG_SKIP_FRAME` lands on both
    // the Rust declaration AND these TS aliases — drift must be
    // caught here too.
    expect(INNER_FLAG_KEYFRAME).toBe(0x01);
    expect(INNER_FLAG_HAS_PALETTE).toBe(0x02);
    expect(INNER_FLAG_SUB_FILTER).toBe(0x04);
    expect(INNER_FLAG_SKIP_FRAME).toBe(0x08);

    // Cross-check: aliases must stay locked to their INNER_CHUNK_FLAGS
    // counterparts. If a future refactor renames or splits the
    // namespace, this assertion surfaces the divergence.
    expect(INNER_FLAG_KEYFRAME).toBe(INNER_CHUNK_FLAGS.KEYFRAME);
    expect(INNER_FLAG_HAS_PALETTE).toBe(INNER_CHUNK_FLAGS.HAS_PALETTE);
    expect(INNER_FLAG_SUB_FILTER).toBe(INNER_CHUNK_FLAGS.SUB_FILTER);
    expect(INNER_FLAG_SKIP_FRAME).toBe(INNER_CHUNK_FLAGS.SKIP_FRAME);
  });

  it("classifies the full flag-byte distribution correctly", () => {
    // 0x00 = plain delta (no flags set).
    expect(classifyInnerChunkFlag(0x00)).toEqual({
      isKeyframe: false,
      hasPalette: false,
      subFilter: false,
      isSkipFrame: false,
    });

    // 0x01 = keyframe only.
    expect(classifyInnerChunkFlag(0x01)).toEqual({
      isKeyframe: true,
      hasPalette: false,
      subFilter: false,
      isSkipFrame: false,
    });

    // 0x03 = keyframe + palette (pal8 only).
    expect(classifyInnerChunkFlag(0x03)).toEqual({
      isKeyframe: true,
      hasPalette: true,
      subFilter: false,
      isSkipFrame: false,
    });

    // 0x05 = keyframe + sub-filter (planar RGB888 / XRGB8888).
    expect(classifyInnerChunkFlag(0x05)).toEqual({
      isKeyframe: true,
      hasPalette: false,
      subFilter: true,
      isSkipFrame: false,
    });

    // 0x08 = §6.15 SKIP-frame delta (the new bit).
    expect(classifyInnerChunkFlag(INNER_CHUNK_FLAGS.SKIP_FRAME)).toEqual({
      isKeyframe: false,
      hasPalette: false,
      subFilter: false,
      isSkipFrame: true,
    });

    // Full byte-spectrum sanity sweep: every bit stays mutually
    // resolvable by the classifier.
    for (let b = 0; b < 256; b++) {
      const c = classifyInnerChunkFlag(b);
      expect(c.isKeyframe).toBe((b & 0x01) !== 0);
      expect(c.hasPalette).toBe((b & 0x02) !== 0);
      expect(c.subFilter).toBe((b & 0x04) !== 0);
      expect(c.isSkipFrame).toBe((b & 0x08) !== 0);
    }
  });

  it("walks a synthetic 4-frame GOP body with a 3-frame static mid-section", () => {
    // Build a synthetic chunk-flag sequence representing a 4-frame
    // GOP body where frames 1..=3 are byte-identical to frame 0
    // (the §6.15 SKIP-frame firing condition). This is exactly the
    // shape that `encode_gop_atomic_video` emits on a static video
    // interval: 1 keyframe + 3 single-byte SKIP-frame deltas.
    //
    // Synthesised chunk flag sequence:
    //   frame 0: keyframe          (0x01) — opens the GOP
    //   frame 1: §6.15 skip-frame  (0x08)
    //   frame 2: §6.15 skip-frame  (0x08)   ─ static mid-section →
    //   frame 3: §6.15 skip-frame  (0x08)   ─ 3 consecutive static frames
    //
    // Total inner chunks: 4 (1 keyframe + 3 SKIP-frame deltas);
    // uncompressed wire bytes for the static mid-section: 1 each
    // (vs. K×OP_SKIP-per-block δ for a pre-§6.15 encode).
    const syntheticChunkFlags: number[] = [
      INNER_CHUNK_FLAGS.KEYFRAME,
      INNER_CHUNK_FLAGS.SKIP_FRAME,
      INNER_CHUNK_FLAGS.SKIP_FRAME,
      INNER_CHUNK_FLAGS.SKIP_FRAME,
    ];

    // Map each flag byte through the classifier.
    const classified = syntheticChunkFlags.map((b) => classifyInnerChunkFlag(b));
    expect(classified).toEqual([
      { isKeyframe: true, hasPalette: false, subFilter: false, isSkipFrame: false },
      { isKeyframe: false, hasPalette: false, subFilter: false, isSkipFrame: true },
      { isKeyframe: false, hasPalette: false, subFilter: false, isSkipFrame: true },
      { isKeyframe: false, hasPalette: false, subFilter: false, isSkipFrame: true },
    ]);

    // Aggregate metrics: exactly one keyframe (every GOP opens with
    // one), exactly three SKIP-frame chunks (the static mid-section).
    const skipCount = classified.filter((c) => c.isSkipFrame).length;
    const keyframeCount = classified.filter((c) => c.isKeyframe).length;
    expect(skipCount).toBe(3);
    expect(keyframeCount).toBe(1);

    // Forward-compat assertion: a hypothetical pre-§6.15 decoder
    // would see only the keyframe bit (the only bit it understands)
    // and would interpret the three 0x08 chunks as plain deltas
    // (isKeyframe=false). This is the "byte-identical empty-delta
    // degeneracy" path documented in
    // `zmbc-core/src/decode.rs::INNER_FLAG_SKIP_FRAME` — no silent
    // corruption when crossing the version-skew boundary.
    expect(classified[1].isKeyframe).toBe(false);
    expect(classified[2].isKeyframe).toBe(false);
    expect(classified[3].isKeyframe).toBe(false);
  });

  it("rejected malformed combinations: flags-byte-only classification pre-check", () => {
    // SKIP + KEYFRAME → malformed (UnknownDeltaOpcode(0x09) on Rust side).
    // SKIP + HAS_PALETTE → malformed (UnknownDeltaOpcode(0x0A) on Rust side).
    // The TS classifier only PARSES the bits; rejection happens inside
    // Rust's GOP-walker / apply_delta dispatch. This test confirms the
    // parser correctly extracts both bits when set so a future
    // defensive check on the TS side would see both flags as true.
    const c1 = classifyInnerChunkFlag(
      INNER_CHUNK_FLAGS.SKIP_FRAME | INNER_CHUNK_FLAGS.KEYFRAME,
    );
    expect(c1.isSkipFrame).toBe(true);
    expect(c1.isKeyframe).toBe(true);

    const c2 = classifyInnerChunkFlag(
      INNER_CHUNK_FLAGS.SKIP_FRAME | INNER_CHUNK_FLAGS.HAS_PALETTE,
    );
    expect(c2.isSkipFrame).toBe(true);
    expect(c2.hasPalette).toBe(true);
  });

  it("rejects out-of-range or non-integer input with RangeError", () => {
    // Defensive guard: JavaScript's bitwise `&` coerces NaN / negative
    // numbers / numbers > 0xFF to int32 in surprising ways (`NaN & 0x08
    // === 0` is a false-positive all-false flag result). The helper
    // throws RangeError so caller bugs surface at the boundary.
    expect(() => classifyInnerChunkFlag(-1)).toThrow(RangeError);
    expect(() => classifyInnerChunkFlag(0x100)).toThrow(RangeError);
    expect(() => classifyInnerChunkFlag(Number.NaN)).toThrow(RangeError);
    expect(() => classifyInnerChunkFlag(1.5)).toThrow(RangeError);
    // Boundary values are valid (inclusive).
    expect(() => classifyInnerChunkFlag(0)).not.toThrow();
    expect(() => classifyInnerChunkFlag(0xFF)).not.toThrow();
  });
});

function makeValidHeaderBuf(): Uint8Array {
  const buf = new Uint8Array(40);
  // Magic bytes "ZMBC"
  buf[0] = 0x5A; buf[1] = 0x4D; buf[2] = 0x42; buf[3] = 0x43;
  // Version 1
  buf[4] = 0x01; buf[5] = 0x00;
  // Width 320
  buf[6] = 0x40; buf[7] = 0x01; // 320 LE is 0x0140
  // Height 200
  buf[8] = 0xC8; buf[9] = 0x00; // 200 LE is 0x00C8
  // Pixel format: RGB565 (0x10)
  buf[10] = 0x10;
  // Compression: Zlib (0x00)
  buf[11] = 0x00;
  // Audio codec: None (0x00)
  buf[12] = 0x00;
  // Audio channels: 0
  buf[13] = 0x00;
  // Audio bits per sample: 0 (at offset 14)
  buf[14] = 0x00;
  // Audio sample rate: 0 (at offset 15)
  // Framerate num: 60 (at offset 19)
  buf[19] = 0x3C; buf[20] = 0x00; buf[21] = 0x00; buf[22] = 0x00;
  // Framerate den: 1 (at offset 23)
  buf[23] = 0x01; buf[24] = 0x00; buf[25] = 0x00; buf[26] = 0x00;
  // Flags: 0x00 (at offset 31)
  buf[31] = 0x00;
  // Display Aspect Ratio: 0x00 (at offset 32)
  buf[32] = 0x00;
  // Metadata size: 0 (at offset 33)
  buf[33] = 0x00; buf[34] = 0x00; buf[35] = 0x00; buf[36] = 0x00;
  return buf;
}

describe("ZmbcRemoteFile.parseHeader security validation", () => {
  const parseHeader = ZmbcRemoteFile.prototype.parseHeader.bind({} as any);

  it("parses a valid conformant header cleanly", () => {
    const buf = makeValidHeaderBuf();
    const info = parseHeader(buf);
    expect(info.width).toBe(320);
    expect(info.height).toBe(200);
    expect(info.pixel_format).toBe(0x10);
    expect(info.framerate_num).toBe(60);
    expect(info.framerate_den).toBe(1);
    expect(info.display_aspect_ratio).toBe(0x00);
  });

  it("rejects truncated/short buffers", () => {
    const buf = new Uint8Array(39);
    expect(() => parseHeader(buf)).toThrow(/Invalid ZMBC header size/);
  });

  it("rejects invalid magic bytes", () => {
    const buf = makeValidHeaderBuf();
    buf[3] = 0x5a; // "ZMBZ"
    expect(() => parseHeader(buf)).toThrow(/Invalid ZMBC magic bytes/);
  });

  it("rejects unsupported versions", () => {
    const buf = makeValidHeaderBuf();
    buf[4] = 0x02; // version 2
    expect(() => parseHeader(buf)).toThrow(/Unsupported ZMBC version/);
  });

  it("rejects zero width or height", () => {
    const buf = makeValidHeaderBuf();
    buf[6] = 0; buf[7] = 0; // width 0
    expect(() => parseHeader(buf)).toThrow(/Invalid dimensions/);

    const buf2 = makeValidHeaderBuf();
    buf2[8] = 0; buf2[9] = 0; // height 0
    expect(() => parseHeader(buf2)).toThrow(/Invalid dimensions/);
  });

  it("rejects oversized dimensions (> 8192)", () => {
    const buf = makeValidHeaderBuf();
    buf[6] = 0x01; buf[7] = 0x20; // width 8193
    expect(() => parseHeader(buf)).toThrow(/Invalid dimensions/);
  });

  it("rejects invalid/unknown pixel formats", () => {
    const buf = makeValidHeaderBuf();
    buf[10] = 0x99;
    expect(() => parseHeader(buf)).toThrow(/Unknown pixel format/);
  });

  it("rejects invalid/unknown compression types", () => {
    const buf = makeValidHeaderBuf();
    buf[11] = 0x02;
    expect(() => parseHeader(buf)).toThrow(/Unknown compression type/);
  });

  it("rejects invalid/unknown audio codecs", () => {
    const buf = makeValidHeaderBuf();
    buf[12] = 0x04;
    expect(() => parseHeader(buf)).toThrow(/Unknown audio codec/);
  });

  it("rejects audio params for None codec", () => {
    const buf = makeValidHeaderBuf();
    buf[13] = 2; // nonzero channels
    expect(() => parseHeader(buf)).toThrow(/audio codec is None, but audio params are nonzero/);
  });

  it("rejects PCM codec with zero bits per sample", () => {
    const buf = makeValidHeaderBuf();
    buf[12] = 0x02; // PCM
    buf[13] = 1; // channels
    buf[14] = 0x00; // bits per sample = 0
    buf[15] = 0x44; buf[16] = 0xAC; buf[17] = 0x00; buf[18] = 0x00; // 44100 Hz
    expect(() => parseHeader(buf)).toThrow(/audio codec is PCM, but audio bits per sample is 0/);
  });

  it("rejects invalid/excessive audio channels", () => {
    const buf = makeValidHeaderBuf();
    buf[12] = 0x01; // FLAC
    buf[13] = 0; // zero channels
    buf[14] = 16;
    buf[15] = 0x44; buf[16] = 0xAC; buf[17] = 0x00; buf[18] = 0x00; // 44100 Hz
    expect(() => parseHeader(buf)).toThrow(/Invalid audio channels/);

    const buf2 = makeValidHeaderBuf();
    buf2[12] = 0x01; // FLAC
    buf2[13] = 33; // 33 channels
    buf2[14] = 16;
    buf2[15] = 0x44; buf2[16] = 0xAC; buf2[17] = 0x00; buf2[18] = 0x00; // 44100 Hz
    expect(() => parseHeader(buf2)).toThrow(/Invalid audio channels/);
  });

  it("rejects invalid/excessive audio sample rates", () => {
    const buf = makeValidHeaderBuf();
    buf[12] = 0x01; // FLAC
    buf[13] = 2; // 2 channels
    buf[14] = 16;
    buf[15] = 0x00; buf[16] = 0x00; buf[17] = 0x00; buf[18] = 0x00; // 0 Hz
    expect(() => parseHeader(buf)).toThrow(/Invalid audio sample rate/);

    const buf2 = makeValidHeaderBuf();
    buf2[12] = 0x01; // FLAC
    buf2[13] = 2; // 2 channels
    buf2[14] = 16;
    buf2[15] = 0x41; buf2[16] = 0x42; buf2[17] = 0x0F; buf2[18] = 0x00; // 1000001 Hz
    expect(() => parseHeader(buf2)).toThrow(/Invalid audio sample rate/);
  });

  it("rejects excessive audio bits per sample", () => {
    const buf = makeValidHeaderBuf();
    buf[12] = 0x01; // FLAC
    buf[13] = 2; // 2 channels
    buf[14] = 65; // 65 bits per sample
    buf[15] = 0x44; buf[16] = 0xAC; buf[17] = 0x00; buf[18] = 0x00; // 44100 Hz
    expect(() => parseHeader(buf)).toThrow(/Invalid audio bits per sample/);
  });

  it("rejects invalid/zero framerate components", () => {
    const buf = makeValidHeaderBuf();
    buf[19] = 0; buf[20] = 0; buf[21] = 0; buf[22] = 0; // num 0
    expect(() => parseHeader(buf)).toThrow(/invalid framerate/);
  });

  it("rejects metadata flag / size mismatch", () => {
    const buf = makeValidHeaderBuf();
    buf[31] = 0x02; // set FLAG_METADATA_PRESENT (0x02) on flags byte (offset 31)
    buf[33] = 0x00; buf[34] = 0x00; buf[35] = 0x00; buf[36] = 0x00; // metadata_size = 0
    expect(() => parseHeader(buf)).toThrow(/metadata flag \/ size mismatch/);
  });

  it("rejects unknown display aspect ratio", () => {
    const buf = makeValidHeaderBuf();
    buf[32] = 0x02;
    expect(() => parseHeader(buf)).toThrow(/unknown display aspect ratio/);
  });
});

// ── multi-resolution .zmbc playback regression test ─────────────
//
// zmbc-web-player silently mis-renders variable-resolution
// .zmbc files because the player + decoder + renderer all hard-code
// `header.width × header.height`. Per-GOP dimensions are present in
// the wire format (ROADMAP §6.34: gop_width / gop_height in the
// 32-byte GOP lead-in) but never propagate from the WASM layer up to
// `Decoder.decodeFrame`'s return type. This fence pins the broken
// behaviour today: a frame from the second GOP returns a buffer
// sized for the header's max dimensions, not the frame's actual
// per-GOP dimensions.
//
// The fixture is a 604-byte two-input concat packed with `--multi-res`:
//   input A 32×32, 1 frame  →  GOP 1  (gop_width × gop_height = 32×32)
//   input B 16×16, 1 frame  →  GOP 2  (gop_width × gop_height = 16×16)
// header dims = max(32, 16) × max(32, 16) = 32×32 (multi-res semantics).
//
// decodeFrame(0) reads GOP 1's keyframe (32×32) → 32×32×4 = 4096 bytes.
// decodeFrame(1) reads GOP 2's keyframe (16×16):
//    today: returns 32×32×4 = 4096 bytes (header.max — bug fingerprint)
//    returns 16×16×4 = 1024 bytes (per-GOP dim plumbed end-to-end)
//
// See ROADMAP for the full fix scope (decoder returns
// { pixels, width, height } so the player can size the WebGL texture
// per frame). The .not.toBe(primary) assertion is the canonical
// finger-print today; the .toBe(secondary) is the post-fix pin.
describe("Decoder multi-resolution playback", () => {
  it("decodeFrame on a frame from the 2nd GOP yields correct per-GOP buffer size, not header.max", async () => {
    const wasmPath = fileURLToPath(
      new URL("../pkg-dev/zmbc_decoder_wasm_bg.wasm", import.meta.url),
    );
    // Synchronous Module compile works around the V8/Node externref-table
    // grow bug that fires under async instantiation from a Buffer source.
    const wasmModule = new WebAssembly.Module(readFileSync(wasmPath));

    const fixturePath = fileURLToPath(
      new URL("../tests/fixtures/multi_res_2gops.zmbc", import.meta.url),
    );
    const buf = readFileSync(fixturePath);

    const decoder = new Decoder();
    await decoder.initWasm(wasmModule);
    const header = decoder.loadFromArrayBuffer(
      buf.buffer.slice(buf.byteOffset, buf.byteOffset + buf.byteLength),
    );

    // Fixture sanity checks — these guard against silent regressions
    // in the fixture itself (e.g. a future encoder change that
    // collapses multi-res to a single resolution).
    expect(header.width).toBe(32);
    expect(header.height).toBe(32);
    expect(header.framerate_num).toBeGreaterThan(0);
    expect(header.framerate_den).toBeGreaterThan(0);

    // 1 frame per input × 2 inputs == 2 frames in 2 GOPs.
    expect(decoder.frameCount).toBe(2);

    // RGBA bpp output regardless of source pix_fmt (RGB565 → raw_to_rgba).
    const bpp = 4;

    // Positive control: GOP 1 (32×32). Today's decoder sizing agrees
    // with the header here (header.max == GOP 1 dim), so this assertion
    // passes today and post-fix. If it fails, the decoder is broken
    // for single-resolution too — a harder regression.
    const frameGop1 = await decoder.decodeFrame(0);
    expect(frameGop1.length).toBe(header.width * header.height * bpp);

    // Regression target: GOP 2 (16×16). The buffer length today
    // matches header.max (4096), not the actual per-GOP dim (1024).
    // will plumb per-GOP dims end-to-end so this assertion
    // holds. `not.toBe` here is the *current* finger-print of the
    // bug; `toBe` on the next line is the post-fix pin.
    const frameGop2 = await decoder.decodeFrame(1);
    expect(frameGop2.length).not.toBe(header.width * header.height * bpp);

    // Post-fix pin: a frame from GOP 2 occupies exactly its per-GOP
    // pixel count. If a future implementation returns a wrong
    // (smaller or larger) buffer size for some other reason, this
    // surfaces the regression directly. The 1024-byte matching is what
    // the post-player needs to size the WebGL texture correctly.
    expect(frameGop2.length).toBe(16 * 16 * bpp);
  });
});

// ── typed-shape contract test ───────────────────────────────────
//
// Locks the per-GOP dim propagation through the bundled-shape API:
// `Decoder.decodeFrameAt(index)` returns `{ pixels, width, height,
// audio, audioStartFrame }` so the simple-player can size the WebGL
// texture + canvas per frame for multi-res files. ROADMAP / §6.34.
describe("Decoder.decodeFrameAt", () => {
  it("returns per-GOP width/height for each frame in a 2-GOP multi-res fixture", async () => {
    const wasmPath = fileURLToPath(
      new URL("../pkg-dev/zmbc_decoder_wasm_bg.wasm", import.meta.url),
    );
    const wasmModule = new WebAssembly.Module(readFileSync(wasmPath));

    const fixturePath = fileURLToPath(
      new URL("../tests/fixtures/multi_res_2gops.zmbc", import.meta.url),
    );
    const buf = readFileSync(fixturePath);

    const decoder = new Decoder();
    await decoder.initWasm(wasmModule);
    decoder.loadFromArrayBuffer(
      buf.buffer.slice(buf.byteOffset, buf.byteOffset + buf.byteLength),
    );

    // Fixture: header dims = max(32, 16) = 32×32 (multi-res semantics).
    // GOP 1 (32×32) maps to absolute frame 0; GOP 2 (16×16) maps to
    // absolute frame 1. 1 frame per input × 2 inputs == 2 frames total.
    expect(decoder.frameCount).toBe(2);

    // Bundled-shape contract:
    //  - GOP 1 frame 0: pixels buffer for 32×32, dims returned = 32×32.
    //  - GOP 2 frame 1: pixels buffer for 16×16, dims returned = 16×16.
    //  - audio / audioStartFrame carry through symmetric with last_audio.
    const packed0 = await decoder.decodeFrameAt(0);
    expect(packed0.width).toBe(32);
    expect(packed0.height).toBe(32);
    expect(packed0.pixels.length).toBe(32 * 32 * 4);
    expect(typeof packed0.audioStartFrame).toBe("number");
    // audio may be null for fixture with no FLAC payload (audio_codec=None).

    const packed1 = await decoder.decodeFrameAt(1);
    expect(packed1.width).toBe(16);
    expect(packed1.height).toBe(16);
    expect(packed1.pixels.length).toBe(16 * 16 * 4);
    expect(typeof packed1.audioStartFrame).toBe("number");
  });

  it("exposes lastGopWidth / lastGopHeight accessors matching the bundled shape", async () => {
    const wasmPath = fileURLToPath(
      new URL("../pkg-dev/zmbc_decoder_wasm_bg.wasm", import.meta.url),
    );
    const wasmModule = new WebAssembly.Module(readFileSync(wasmPath));

    const fixturePath = fileURLToPath(
      new URL("../tests/fixtures/multi_res_2gops.zmbc", import.meta.url),
    );
    const buf = readFileSync(fixturePath);

    const decoder = new Decoder();
    await decoder.initWasm(wasmModule);
    decoder.loadFromArrayBuffer(
      buf.buffer.slice(buf.byteOffset, buf.byteOffset + buf.byteLength),
    );

    // Before any decode: the accessors fall back to header dims
    // (single-res contract). ROADMAP getter hover state.
    expect(decoder.lastGopWidth).toBe(32);
    expect(decoder.lastGopHeight).toBe(32);

    // After decoding GOP 1: accessors reflect GOP 1's actual dims.
    await decoder.decodeFrameAt(0);
    expect(decoder.lastGopWidth).toBe(32);
    expect(decoder.lastGopHeight).toBe(32);

    // After decoding GOP 2: accessors reflect GOP 2's actual dims.
    await decoder.decodeFrameAt(1);
    expect(decoder.lastGopWidth).toBe(16);
    expect(decoder.lastGopHeight).toBe(16);
  });
});
