/**
 * Shared format-enum label helpers.
 *
 * These were previously duplicated across browse.ts, upload.ts, studio.ts,
 * details-overlay.ts, and decoder.ts (~3–4 copies each). All callers now
 * import from this single source of truth.
 *
 * Pixel-format / audio / compression byte values correspond to the Rust
 * enums in `zmbc-core/src/header.rs` (PixelFormat, AudioCodec, CompressionType).
 * bppFromPixelFormat maps a pixel-format byte to its bits-per-pixel value.
 */

/** What a file's pixel format reads as when every GOP carries its own. */
export const PER_GOP_PIXEL_FORMAT = "per-GOP (stamped)";

/**
 * Human-readable pixel-format label (e.g. "pal8 (8-bit indexed)").
 *
 * A file carries no header-level pixel format when every GOP is stamped with
 * its own (flag bit 5), and the full-file header object leaves the field empty
 * for exactly that reason — so a missing value is a real answer here, not a
 * bug to throw on.
 */
export function pixelFormatLabel(fmt: number | null | undefined): string {
  if (typeof fmt !== "number") return PER_GOP_PIXEL_FORMAT;
  switch (fmt) {
    case 0x08: return "pal8 (8-bit indexed)";
    case 0x0F: return "RGB555 (15-bit)";
    case 0x10: return "RGB565 (16-bit)";
    case 0x18: return "RGB888 (24-bit)";
    case 0x20: return "XRGB8888 (32-bit)";
    default: return `0x${fmt.toString(16)}`;
  }
}

/** Short pixel-format label for browse cards (lowercase, no bit-count suffix). */
export function pixelFormatShortLabel(fmt: number | null | undefined): string {
  if (typeof fmt !== "number") return "per-gop";
  switch (fmt) {
    case 0x08: return "pal8";
    case 0x0f: return "rgb555";
    case 0x10: return "rgb565";
    case 0x18: return "rgb888";
    case 0x20: return "xrgb8888";
    default: return `0x${fmt.toString(16).padStart(2, "0")}`;
  }
}

/** Human-readable audio-codec label (e.g. "FLAC", "Opus"). */
export function audioLabel(codec: number | null | undefined): string {
  if (typeof codec !== "number") return "unknown";
  switch (codec) {
    case 0x00: return "None";
    case 0x01: return "FLAC";
    case 0x02: return "PCM";
    case 0x03: return "Opus";
    default: return `Unknown (0x${codec.toString(16)})`;
  }
}

/** Human-readable compression-type label. */
export function compressionLabel(c: number | null | undefined): string {
  if (typeof c !== "number") return "unknown";
  switch (c) {
    case 0x00: return "Zlib";
    case 0x01: return "Zstd";
    default: return `Unknown (0x${c.toString(16)})`;
  }
}

/** Human-readable display-aspect-ratio label. */
export function aspectRatioLabel(dar: number): string {
  switch (dar) {
    case 0x00: return "1:1 (square pixels)";
    case 0x01: return "4:3";
    default: return `Unknown (0x${dar.toString(16)})`;
  }
}

/** Map a pixel-format byte to its bits-per-pixel value.
 *  Returns 32 (XRGB8888) as the default/fallback. */
export function bppFromPixelFormat(pixelFormat: number): number {
  switch (pixelFormat) {
    case 8:  return 8;
    case 15: return 15;
    case 16: return 16;
    case 24: return 24;
    case 32: return 32;
    default: return 32;
  }
}
