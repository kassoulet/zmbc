/**
 * @vitest-environment node
 *
 * Unit tests for the shared format-enum label helpers.
 *
 * These are pure functions (no DOM, no async) so no special test
 * environment is needed. Every exported function is tested for:
 *   - All known enum values → expected human-readable label
 *   - Unknown / out-of-range values → default fallback (hex or 32)
 *   - Edge cases: zero, negative, very large numbers
 */
import { describe, it, expect } from "vitest";
import {
  PER_GOP_PIXEL_FORMAT,
  pixelFormatLabel,
  pixelFormatShortLabel,
  audioLabel,
  compressionLabel,
  aspectRatioLabel,
  bppFromPixelFormat,
} from "./format-helpers";

// ═══════════════════════════════════════════════════════════════════════
// pixelFormatLabel
// ═══════════════════════════════════════════════════════════════════════

describe("pixelFormatLabel", () => {
  it("returns 'pal8 (8-bit indexed)' for 0x08", () => {
    expect(pixelFormatLabel(0x08)).toBe("pal8 (8-bit indexed)");
  });

  it("returns 'RGB555 (15-bit)' for 0x0F", () => {
    expect(pixelFormatLabel(0x0F)).toBe("RGB555 (15-bit)");
  });

  it("returns 'RGB565 (16-bit)' for 0x10", () => {
    expect(pixelFormatLabel(0x10)).toBe("RGB565 (16-bit)");
  });

  it("returns 'RGB888 (24-bit)' for 0x18", () => {
    expect(pixelFormatLabel(0x18)).toBe("RGB888 (24-bit)");
  });

  it("returns 'XRGB8888 (32-bit)' for 0x20", () => {
    expect(pixelFormatLabel(0x20)).toBe("XRGB8888 (32-bit)");
  });

  it("returns hex fallback for unknown values", () => {
    expect(pixelFormatLabel(0x99)).toBe("0x99");
    expect(pixelFormatLabel(255)).toBe("0xff");
    expect(pixelFormatLabel(0)).toBe("0x0");
  });

  it("handles negative numbers defensively (coerced to unsigned hex)", () => {
    // JavaScript bitwise ops work on signed 32-bit, but switch uses === so
    // the raw value is compared. A negative number falls through to default.
    const result = pixelFormatLabel(-1);
    expect(result).toBe("0x-1");
  });

  it("labels an absent file-level format as per-GOP instead of crashing", () => {
    // A full-file header leaves `pixel_format` empty when every GOP carries
    // its own; reading it used to throw on undefined.toString(16).
    expect(pixelFormatLabel(undefined)).toBe(PER_GOP_PIXEL_FORMAT);
    expect(pixelFormatLabel(null)).toBe(PER_GOP_PIXEL_FORMAT);
    expect(pixelFormatShortLabel(undefined)).toBe("per-gop");
  });

  it("labels absent audio/compression fields as unknown", () => {
    expect(audioLabel(undefined)).toBe("unknown");
    expect(compressionLabel(null)).toBe("unknown");
  });
});

// ═══════════════════════════════════════════════════════════════════════
// pixelFormatShortLabel
// ═══════════════════════════════════════════════════════════════════════

describe("pixelFormatShortLabel", () => {
  it("returns 'pal8' for 0x08", () => {
    expect(pixelFormatShortLabel(0x08)).toBe("pal8");
  });

  it("returns 'rgb555' for 0x0F", () => {
    expect(pixelFormatShortLabel(0x0f)).toBe("rgb555");
  });

  it("returns 'rgb565' for 0x10", () => {
    expect(pixelFormatShortLabel(0x10)).toBe("rgb565");
  });

  it("returns 'rgb888' for 0x18", () => {
    expect(pixelFormatShortLabel(0x18)).toBe("rgb888");
  });

  it("returns 'xrgb8888' for 0x20", () => {
    expect(pixelFormatShortLabel(0x20)).toBe("xrgb8888");
  });

  it("returns zero-padded hex for unknown values", () => {
    expect(pixelFormatShortLabel(0x99)).toBe("0x99");
    expect(pixelFormatShortLabel(0x01)).toBe("0x01"); // single-digit → padded
    expect(pixelFormatShortLabel(0x00)).toBe("0x00");
  });

  it("handles large values", () => {
    expect(pixelFormatShortLabel(0xFF)).toBe("0xff");
  });
});

// ═══════════════════════════════════════════════════════════════════════
// audioLabel
// ═══════════════════════════════════════════════════════════════════════

describe("audioLabel", () => {
  it("returns 'None' for 0x00", () => {
    expect(audioLabel(0x00)).toBe("None");
  });

  it("returns 'FLAC' for 0x01", () => {
    expect(audioLabel(0x01)).toBe("FLAC");
  });

  it("returns 'PCM' for 0x02", () => {
    expect(audioLabel(0x02)).toBe("PCM");
  });

  it("returns 'Opus' for 0x03", () => {
    expect(audioLabel(0x03)).toBe("Opus");
  });

  it("returns 'Unknown (0x..)' for unknown values", () => {
    expect(audioLabel(0xFF)).toBe("Unknown (0xff)");
    expect(audioLabel(99)).toBe("Unknown (0x63)");
    expect(audioLabel(-1)).toBe("Unknown (0x-1)");
  });
});

// ═══════════════════════════════════════════════════════════════════════
// compressionLabel
// ═══════════════════════════════════════════════════════════════════════

describe("compressionLabel", () => {
  it("returns 'Zlib' for 0x00", () => {
    expect(compressionLabel(0x00)).toBe("Zlib");
  });

  it("returns 'Zstd' for 0x01", () => {
    expect(compressionLabel(0x01)).toBe("Zstd");
  });

  it("returns 'Unknown (0x..)' for unknown values", () => {
    expect(compressionLabel(0x02)).toBe("Unknown (0x2)");
    expect(compressionLabel(255)).toBe("Unknown (0xff)");
    expect(compressionLabel(-1)).toBe("Unknown (0x-1)");
  });
});

// ═══════════════════════════════════════════════════════════════════════
// aspectRatioLabel
// ═══════════════════════════════════════════════════════════════════════

describe("aspectRatioLabel", () => {
  it("returns '1:1 (square pixels)' for 0x00", () => {
    expect(aspectRatioLabel(0x00)).toBe("1:1 (square pixels)");
  });

  it("returns '4:3' for 0x01", () => {
    expect(aspectRatioLabel(0x01)).toBe("4:3");
  });

  it("returns 'Unknown (0x..)' for unknown values", () => {
    expect(aspectRatioLabel(0x02)).toBe("Unknown (0x2)");
    expect(aspectRatioLabel(255)).toBe("Unknown (0xff)");
  });
});

// ═══════════════════════════════════════════════════════════════════════
// bppFromPixelFormat
// ═══════════════════════════════════════════════════════════════════════

describe("bppFromPixelFormat", () => {
  it("returns 8 for pixel format 8 (pal8)", () => {
    expect(bppFromPixelFormat(8)).toBe(8);
  });

  it("returns 15 for pixel format 15 (RGB555)", () => {
    expect(bppFromPixelFormat(15)).toBe(15);
  });

  it("returns 16 for pixel format 16 (RGB565)", () => {
    expect(bppFromPixelFormat(16)).toBe(16);
  });

  it("returns 24 for pixel format 24 (RGB888)", () => {
    expect(bppFromPixelFormat(24)).toBe(24);
  });

  it("returns 32 for pixel format 32 (XRGB8888)", () => {
    expect(bppFromPixelFormat(32)).toBe(32);
  });

  it("returns 32 (fallback) for unknown pixel formats", () => {
    expect(bppFromPixelFormat(0)).toBe(32);
    expect(bppFromPixelFormat(99)).toBe(32);
    expect(bppFromPixelFormat(255)).toBe(32);
  });

  it("returns 32 for negative or NaN-like values (coerced via default)", () => {
    // JavaScript switch uses strict equality, so -1 and NaN fall to default.
    expect(bppFromPixelFormat(-1)).toBe(32);
    // NaN !== NaN, so switch case NaN will fall through to default.
    expect(bppFromPixelFormat(NaN)).toBe(32);
  });
});
