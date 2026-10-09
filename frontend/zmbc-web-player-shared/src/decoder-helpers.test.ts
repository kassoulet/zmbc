/**
 * @vitest-environment node
 *
 * Unit tests for the pure helper exports in decoder.ts:
 *
 *   - `INNER_CHUNK_FLAGS` bit-flag constant values
 *   - Top-level `INNER_FLAG_*` aliases (cross-language Rust symmetry)
 *   - `classifyInnerChunkFlag()` pure function
 *
 * These are wire-format introspection helpers with no DOM, no async,
 * and no WASM dependency — they can run in any environment.
 */
import { describe, expect, it } from "vitest";
import {
  INNER_CHUNK_FLAGS,
  INNER_FLAG_KEYFRAME,
  INNER_FLAG_HAS_PALETTE,
  INNER_FLAG_SUB_FILTER,
  INNER_FLAG_SKIP_FRAME,
  classifyInnerChunkFlag,
} from "./decoder";

// ═══════════════════════════════════════════════════════════════════════
// INNER_CHUNK_FLAGS constants
// ═══════════════════════════════════════════════════════════════════════

describe("INNER_CHUNK_FLAGS", () => {
  it("KEYFRAME is 0x01", () => {
    expect(INNER_CHUNK_FLAGS.KEYFRAME).toBe(0x01);
  });

  it("HAS_PALETTE is 0x02", () => {
    expect(INNER_CHUNK_FLAGS.HAS_PALETTE).toBe(0x02);
  });

  it("SUB_FILTER is 0x04", () => {
    expect(INNER_CHUNK_FLAGS.SUB_FILTER).toBe(0x04);
  });

  it("SKIP_FRAME is 0x08", () => {
    expect(INNER_CHUNK_FLAGS.SKIP_FRAME).toBe(0x08);
  });

  it("each flag occupies a distinct bit (no overlap)", () => {
    const all = INNER_CHUNK_FLAGS.KEYFRAME
             | INNER_CHUNK_FLAGS.HAS_PALETTE
             | INNER_CHUNK_FLAGS.SUB_FILTER
             | INNER_CHUNK_FLAGS.SKIP_FRAME;
    expect(all).toBe(0x0F);
    // Verify pairwise: any two distinct flags AND to zero
    expect(INNER_CHUNK_FLAGS.KEYFRAME  & INNER_CHUNK_FLAGS.HAS_PALETTE).toBe(0);
    expect(INNER_CHUNK_FLAGS.KEYFRAME  & INNER_CHUNK_FLAGS.SUB_FILTER).toBe(0);
    expect(INNER_CHUNK_FLAGS.KEYFRAME  & INNER_CHUNK_FLAGS.SKIP_FRAME).toBe(0);
    expect(INNER_CHUNK_FLAGS.HAS_PALETTE & INNER_CHUNK_FLAGS.SUB_FILTER).toBe(0);
    expect(INNER_CHUNK_FLAGS.HAS_PALETTE & INNER_CHUNK_FLAGS.SKIP_FRAME).toBe(0);
    expect(INNER_CHUNK_FLAGS.SUB_FILTER  & INNER_CHUNK_FLAGS.SKIP_FRAME).toBe(0);
  });

  it("bits 4-7 are zero (reserved per FORMAT.md §Spec Notes E2)", () => {
    // All defined flags fit in the lower nibble.
    const lowerNibble = 0x0F;
    expect(INNER_CHUNK_FLAGS.KEYFRAME).toBeLessThanOrEqual(lowerNibble);
    expect(INNER_CHUNK_FLAGS.HAS_PALETTE).toBeLessThanOrEqual(lowerNibble);
    expect(INNER_CHUNK_FLAGS.SUB_FILTER).toBeLessThanOrEqual(lowerNibble);
    expect(INNER_CHUNK_FLAGS.SKIP_FRAME).toBeLessThanOrEqual(lowerNibble);
  });
});

// ═══════════════════════════════════════════════════════════════════════
// INNER_FLAG_* top-level aliases
// ═══════════════════════════════════════════════════════════════════════

describe("INNER_FLAG_* top-level aliases", () => {
  it("INNER_FLAG_KEYFRAME matches INNER_CHUNK_FLAGS.KEYFRAME", () => {
    expect(INNER_FLAG_KEYFRAME).toBe(INNER_CHUNK_FLAGS.KEYFRAME);
  });

  it("INNER_FLAG_HAS_PALETTE matches INNER_CHUNK_FLAGS.HAS_PALETTE", () => {
    expect(INNER_FLAG_HAS_PALETTE).toBe(INNER_CHUNK_FLAGS.HAS_PALETTE);
  });

  it("INNER_FLAG_SUB_FILTER matches INNER_CHUNK_FLAGS.SUB_FILTER", () => {
    expect(INNER_FLAG_SUB_FILTER).toBe(INNER_CHUNK_FLAGS.SUB_FILTER);
  });

  it("INNER_FLAG_SKIP_FRAME matches INNER_CHUNK_FLAGS.SKIP_FRAME", () => {
    expect(INNER_FLAG_SKIP_FRAME).toBe(INNER_CHUNK_FLAGS.SKIP_FRAME);
  });
});

// ═══════════════════════════════════════════════════════════════════════
// classifyInnerChunkFlag — valid inputs
// ═══════════════════════════════════════════════════════════════════════

describe("classifyInnerChunkFlag (valid inputs)", () => {
  it("0x00 → all false (empty chunk — no flags set)", () => {
    const result = classifyInnerChunkFlag(0x00);
    expect(result.isKeyframe).toBe(false);
    expect(result.hasPalette).toBe(false);
    expect(result.subFilter).toBe(false);
    expect(result.isSkipFrame).toBe(false);
  });

  it("0x01 → isKeyframe only", () => {
    const result = classifyInnerChunkFlag(0x01);
    expect(result.isKeyframe).toBe(true);
    expect(result.hasPalette).toBe(false);
    expect(result.subFilter).toBe(false);
    expect(result.isSkipFrame).toBe(false);
  });

  it("0x02 → hasPalette only", () => {
    const result = classifyInnerChunkFlag(0x02);
    expect(result.isKeyframe).toBe(false);
    expect(result.hasPalette).toBe(true);
    expect(result.subFilter).toBe(false);
    expect(result.isSkipFrame).toBe(false);
  });

  it("0x03 → isKeyframe + hasPalette (keyframe with embedded palette)", () => {
    const result = classifyInnerChunkFlag(0x03);
    expect(result.isKeyframe).toBe(true);
    expect(result.hasPalette).toBe(true);
    expect(result.subFilter).toBe(false);
    expect(result.isSkipFrame).toBe(false);
  });

  it("0x04 → subFilter only (PNG-Sub pre-filter applied)", () => {
    const result = classifyInnerChunkFlag(0x04);
    expect(result.isKeyframe).toBe(false);
    expect(result.hasPalette).toBe(false);
    expect(result.subFilter).toBe(true);
    expect(result.isSkipFrame).toBe(false);
  });

  it("0x05 → isKeyframe + subFilter (keyframe with PNG-Sub)", () => {
    const result = classifyInnerChunkFlag(0x05);
    expect(result.isKeyframe).toBe(true);
    expect(result.hasPalette).toBe(false);
    expect(result.subFilter).toBe(true);
    expect(result.isSkipFrame).toBe(false);
  });

  it("0x08 → isSkipFrame only (SKIP-frame short-circuit delta)", () => {
    const result = classifyInnerChunkFlag(0x08);
    expect(result.isKeyframe).toBe(false);
    expect(result.hasPalette).toBe(false);
    expect(result.subFilter).toBe(false);
    expect(result.isSkipFrame).toBe(true);
  });

  it("0x0F → all four flags set (every bit in the lower nibble)", () => {
    const result = classifyInnerChunkFlag(0x0F);
    expect(result.isKeyframe).toBe(true);
    expect(result.hasPalette).toBe(true);
    expect(result.subFilter).toBe(true);
    expect(result.isSkipFrame).toBe(true);
  });

  it("0xFF → all flags set (upper nibble bits are ignored safely)", () => {
    // Bits 4-7 are reserved per spec, but setting them shouldn't crash.
    // classifyInnerChunkFlag only checks the 4 known flag bits via &.
    const result = classifyInnerChunkFlag(0xFF);
    expect(result.isKeyframe).toBe(true);
    expect(result.hasPalette).toBe(true);
    expect(result.subFilter).toBe(true);
    expect(result.isSkipFrame).toBe(true);
  });

  it("0xF0 → all false (reserved upper nibble only, no known flags)", () => {
    const result = classifyInnerChunkFlag(0xF0);
    expect(result.isKeyframe).toBe(false);
    expect(result.hasPalette).toBe(false);
    expect(result.subFilter).toBe(false);
    expect(result.isSkipFrame).toBe(false);
  });
});

// ═══════════════════════════════════════════════════════════════════════
// classifyInnerChunkFlag — boundary / valid edge cases
// ═══════════════════════════════════════════════════════════════════════

describe("classifyInnerChunkFlag (boundary)", () => {
  it("accepts the minimum valid value 0", () => {
    expect(() => classifyInnerChunkFlag(0)).not.toThrow();
  });

  it("accepts the maximum valid value 0xFF", () => {
    expect(() => classifyInnerChunkFlag(0xFF)).not.toThrow();
  });
});

// ═══════════════════════════════════════════════════════════════════════
// classifyInnerChunkFlag — invalid input → RangeError
// ═══════════════════════════════════════════════════════════════════════

describe("classifyInnerChunkFlag (invalid — RangeError)", () => {
  const expectedMsg = /requires an integer byte \(0\.\.=0xFF\)/;

  it("throws for NaN", () => {
    expect(() => classifyInnerChunkFlag(NaN)).toThrow(RangeError);
    expect(() => classifyInnerChunkFlag(NaN)).toThrow(expectedMsg);
  });

  it("throws for negative numbers", () => {
    expect(() => classifyInnerChunkFlag(-1)).toThrow(RangeError);
    expect(() => classifyInnerChunkFlag(-128)).toThrow(RangeError);
  });

  it("throws for values > 0xFF", () => {
    expect(() => classifyInnerChunkFlag(256)).toThrow(RangeError);
    expect(() => classifyInnerChunkFlag(1024)).toThrow(RangeError);
  });

  it("throws for non-integer floats", () => {
    expect(() => classifyInnerChunkFlag(1.5)).toThrow(RangeError);
    expect(() => classifyInnerChunkFlag(0.1)).toThrow(RangeError);
  });

  it("throws for Infinity", () => {
    expect(() => classifyInnerChunkFlag(Infinity)).toThrow(RangeError);
    expect(() => classifyInnerChunkFlag(-Infinity)).toThrow(RangeError);
  });

  it("includes the offending value in the error message", () => {
    expect(() => classifyInnerChunkFlag(-5)).toThrow("-5");
    expect(() => classifyInnerChunkFlag(300)).toThrow("300");
    expect(() => classifyInnerChunkFlag(NaN)).toThrow("NaN");
  });
});
