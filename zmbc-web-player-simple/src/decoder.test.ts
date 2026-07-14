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
      new URL("../pkg-dev/zmbc_server_bg.wasm", import.meta.url),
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
