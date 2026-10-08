/**
 * GOP-level statistics extracted from a .zmbc file's ZIDX chunk and GOP lead-ins.
 *
 * Used by the upload portal's advanced info panel — renders a bar chart of
 * per-GOP compressed sizes and a table of per-GOP configuration changes
 * (dimensions, pixel format, audio config) after upload or transcode.
 */

import { HeaderInfo } from "./decoder";

// ── Constants ───────────────────────────────────────────────────────────────

const CHUNK_HEADER_SIZE = 12;
/** 32-byte header content (version→display_aspect_ratio, excluding the 4-byte fourcc in the chunk envelope). */
const HEADER_CONTENT_SIZE = 32;
const GOP_LEADIN_SIZE = 28;
const TIME_AUDIO_SIZE = 15;

/** Per-GOP flag values from header flags byte. */
const FLAG_PER_GOP_PIXEL_FORMAT = 0x20; // bit 5
const FLAG_PER_GOP_FRAMERATE = 0x08; // bit 3
const FLAG_PER_GOP_AUDIO = 0x10; // bit 4
/** §E.7 at-start entry: `u32 size | u8 frame_count` = 5 bytes. */
const AT_START_ENTRY_SIZE = 5;
/** §E.7 at-start count prefix size. */
const AT_START_COUNT_SIZE = 4;

// ── Types ───────────────────────────────────────────────────────────────────

export interface GopStat {
  /** Zero-based GOP index. */
  index: number;
  /** File-absolute byte offset of this GOP chunk (after the ZMBC header chunk). */
  offset: number;
  /** Total on-disk size of this GOP chunk (12-byte header + content), in bytes. */
  chunkSize: number;
  /** Number of video frames in this GOP. */
  frameCount: number;
  /** Actual width of this GOP's frames (may differ from header width in multi-res files). */
  width: number;
  /** Actual height of this GOP's frames (may differ from header height in multi-res files). */
  height: number;
  /** Pixel aspect ratio byte (0xFF = inherit from header). */
  par: number;
  /** Per-GOP pixel format byte, or null if inherited from header. */
  pixelFormat: number | null;
  /** §6.35 per-GOP framerate numerator, or null if inherited. */
  framerateNum: number | null;
  /** §6.35 per-GOP framerate denominator, or null if inherited. */
  framerateDen: number | null;
  /** §6.35 per-GOP audio codec byte, or null if inherited. */
  audioCodec: number | null;
  /** §6.35 per-GOP audio channels, or null if inherited. */
  audioChannels: number | null;
  /** §6.35 per-GOP audio sample rate, or null if inherited. */
  audioSampleRate: number | null;
}

export interface GopStatsResult {
  gops: GopStat[];
  header: HeaderInfo;
  totalGops: number;
  totalFrames: number;
  totalSize: number;
  /**
   * How many of `gops` had their 28-byte lead-in inside the supplied buffer.
   *
   * The ZIDX at the file's head describes every GOP, but a GOP's lead-in lives
   * with the GOP itself, spread through the file. Callers that pass only a head
   * slice (see [`parseGopStats`]) therefore get authoritative sizes and counts
   * for all GOPs but per-GOP dimensions/format only for the first
   * `leadinsRead`; the rest inherit the header's values.
   */
  leadinsRead: number;
}

// ── Pixel format labels ─────────────────────────────────────────────────────

const PIXEL_FORMAT_LABELS: Record<number, string> = {
  0x08: "PAL8",
  0x0F: "RGB555",
  0x10: "RGB565",
  0x18: "RGB888",
  0x20: "XRGB8888",
};

export function pixelFormatLabel(b: number): string {
  return PIXEL_FORMAT_LABELS[b] ?? `0x${b.toString(16).toUpperCase()}`;
}

// ── Parsing ─────────────────────────────────────────────────────────────────

/**
 * Extract per-GOP statistics from a .zmbc byte buffer.
 *
 * Reads the §E.7 at-start ZIDX chunk for per-GOP compressed sizes and frame
 * counts, then walks each GOP chunk's 28-byte lead-in (plus optional 
 * pixel format byte and §6.35 time-audio block) for per-GOP configuration.
 *
 * **`bytes` may be only the head of the file.** Everything authoritative —
 * the header and the complete ZIDX — lives at the front, so a few MB of prefix
 * is enough to report every GOP's size and frame count. Pass the real
 * `fileSize` in that case: `totalSize` reports it, and `leadinsRead` says how
 * many GOPs got their per-GOP lead-in detail (the rest inherit the header's
 * dimensions and format). This is what lets the upload page inspect a
 * multi-gigabyte file without reading it into memory.
 */
export function parseGopStats(bytes: Uint8Array, fileSize?: number): GopStatsResult | null {
  if (bytes.length < 12 + 32) return null;

  // 1. Parse header (36-byte chunk envelope: 4B fourcc + 4B len + 4B CRC + 32B content).
  const header = parseHeaderFromBytes(bytes);
  if (!header) return null;

  const hasPerGopPf = (header.flags & FLAG_PER_GOP_PIXEL_FORMAT) !== 0;
  const hasPerGopTimeAudio = (header.flags & FLAG_PER_GOP_FRAMERATE) !== 0
                          || (header.flags & FLAG_PER_GOP_AUDIO) !== 0;

  // 2. Find and parse the ZIDX chunk. §E.7: it sits right after the ZMBC
  //    header, before any GOP — so it is present in a head slice.
  const zidx = findZidx(bytes);
  if (!zidx) return null;

  // §E.7 at-start: `u32 entry_count` + 5-byte entries, no sentinel.
  if (zidx.contentLen < AT_START_COUNT_SIZE) return null;
  const entryCount = (bytes[zidx.contentStart]
    | (bytes[zidx.contentStart + 1] << 8)
    | (bytes[zidx.contentStart + 2] << 16)
    | (bytes[zidx.contentStart + 3] << 24)) >>> 0;
  if (AT_START_COUNT_SIZE + entryCount * AT_START_ENTRY_SIZE > zidx.contentLen) return null;
  const gopSizes: number[] = [];
  const gopFrameCounts: number[] = [];
  for (let i = 0; i < entryCount; i++) {
    const off = zidx.contentStart + AT_START_COUNT_SIZE + i * AT_START_ENTRY_SIZE;
    gopSizes.push(
      (bytes[off] | (bytes[off + 1] << 8) | (bytes[off + 2] << 16) | (bytes[off + 3] << 24)) >>> 0,
    );
    gopFrameCounts.push(bytes[off + 4]);
  }
  const reportedSize = fileSize ?? bytes.length;
  if (entryCount === 0) {
    return { gops: [], header, totalGops: 0, totalFrames: 0, totalSize: reportedSize, leadinsRead: 0 };
  }

  // 3. Locate the first GOP chunk, which anchors the per-GOP offsets the ZIDX
  //    sizes accumulate from. Only needed once the index says GOPs exist.
  const firstGopOffset = findFirstGop(bytes, zidx);
  if (firstGopOffset === null) return null;

  // 4. Walk each GOP chunk to extract lead-in metadata. A GOP's lead-in sits
  //    with the GOP, so it is only available for GOPs inside `bytes` — which
  //    is the whole file for a full buffer and the first few for a head slice.
  //    GOPs past the end still get their ZIDX size/frame count, and inherit the
  //    header's dimensions and format (`pixelFormat: null` = inherit, exactly
  //    as a file without per-GOP formats reports).
  const gops: GopStat[] = [];
  let cumulativeOffset = firstGopOffset;
  let leadinsRead = 0;

  for (let i = 0; i < gopSizes.length; i++) {
    const chunkStart = cumulativeOffset;
    const chunkSize = gopSizes[i];
    const contentStart = chunkStart + CHUNK_HEADER_SIZE;

    if (contentStart + GOP_LEADIN_SIZE > bytes.length) {
      gops.push({
        index: i,
        offset: chunkStart,
        chunkSize,
        frameCount: gopFrameCounts[i],
        width: header.width,
        height: header.height,
        par: 0xff,
        pixelFormat: null,
        framerateNum: null,
        framerateDen: null,
        audioCodec: null,
        audioChannels: null,
        audioSampleRate: null,
      });
      cumulativeOffset += chunkSize;
      continue;
    }
    leadinsRead++;

    // Parse 28-byte lead-in.
    // Offset 0x01: frame count is at bytes 13-14 (0x0D from lead-in start).
    // §E.7 at-start entries also carry an authoritative u8 frame count;
    // prefer it when non-zero (matches the encoder's per-GOP count).
    const leadinFrameCount = (bytes[contentStart + 13] | (bytes[contentStart + 14] << 8));
    const frameCount = gopFrameCounts[i] > 0 ? gopFrameCounts[i] : leadinFrameCount;
    const width = (bytes[contentStart + 23] | (bytes[contentStart + 24] << 8));
    const height = (bytes[contentStart + 25] | (bytes[contentStart + 26] << 8));
    const par = bytes[contentStart + 27];

    // Optional pixel format byte at offset 28.
    let pixelFormat: number | null = null;
    let extraOffset = GOP_LEADIN_SIZE;
    if (hasPerGopPf && contentStart + extraOffset < bytes.length) {
      pixelFormat = bytes[contentStart + extraOffset];
      extraOffset += 1;
    }

    // Optional §6.35 time-audio block (15 bytes).
    let framerateNum: number | null = null;
    let framerateDen: number | null = null;
    let audioCodec: number | null = null;
    let audioChannels: number | null = null;
    let audioSampleRate: number | null = null;

    if (hasPerGopTimeAudio && contentStart + extraOffset + TIME_AUDIO_SIZE <= bytes.length) {
      const dv = new DataView(bytes.buffer, bytes.byteOffset + contentStart + extraOffset, TIME_AUDIO_SIZE);
      framerateNum = dv.getUint32(0, true);
      framerateDen = dv.getUint32(4, true);
      audioCodec = dv.getUint8(8);
      audioChannels = dv.getUint8(9);
      audioSampleRate = dv.getUint32(10, true);
      extraOffset += TIME_AUDIO_SIZE;
    }

    gops.push({
      index: i,
      offset: chunkStart,
      chunkSize,
      frameCount,
      width,
      height,
      par,
      pixelFormat,
      framerateNum,
      framerateDen,
      audioCodec,
      audioChannels,
      audioSampleRate,
    });

    cumulativeOffset += chunkSize;
  }

  // Totals come from the head, never from how far the lead-in walk got: the
  // ZIDX entry count covers every GOP, and the header's frame_count is the
  // file's authoritative total. Deriving them from `gops` would silently
  // under-report on a head slice (and on a truncated file).
  const zidxFrames = gopFrameCounts.reduce((sum, n) => sum + n, 0);
  return {
    gops,
    header,
    totalGops: entryCount,
    totalFrames: header.frame_count || zidxFrames,
    totalSize: reportedSize,
    leadinsRead,
  };
}

// ── Internal helpers ────────────────────────────────────────────────────────

/**
 * Parse a `.zmbc` header from the first 44 bytes of a file.
 *
 * Pure TypeScript, so callers that only want the header do not have to
 * instantiate the wasm decoder — which copies the entire file into wasm linear
 * memory and is therefore unusable for large files. Returns `null` when the
 * buffer is too short, the `ZMBC` magic is missing, or the version is unknown.
 */
export function parseZmbcHeader(bytes: Uint8Array): HeaderInfo | null {
  return parseHeaderFromBytes(bytes);
}

function parseHeaderFromBytes(bytes: Uint8Array): HeaderInfo | null {
  if (bytes.length < 4) return null;
  if (bytes[0] !== 0x5A || bytes[1] !== 0x4D || bytes[2] !== 0x42 || bytes[3] !== 0x43) {
    return null;
  }
  // Skip 12-byte chunk header to get content.
  const contentOff = CHUNK_HEADER_SIZE;
  if (bytes.length < contentOff + 32) return null;

  const dv = new DataView(bytes.buffer, bytes.byteOffset + contentOff, 32);
  const version = dv.getUint16(0, true);
  if (version !== 1) return null;

  return {
    width: dv.getUint16(2, true),
    height: dv.getUint16(4, true),
    pixel_format: dv.getUint8(6),
    compression: dv.getUint8(7),
    audio_codec: dv.getUint8(8),
    audio_channels: dv.getUint8(9),
    audio_bits_per_sample: dv.getUint8(10),
    audio_sample_rate: dv.getUint32(11, true),
    framerate_num: dv.getUint32(15, true),
    framerate_den: dv.getUint32(19, true),
    frame_count: dv.getUint32(23, true),
    flags: dv.getUint8(27),
    display_aspect_ratio: dv.getUint8(28),
    // §E.7: u24 LE GOP count at content offset 29..31 (0 = unknown).
    gop_count: dv.getUint8(29) | (dv.getUint8(30) << 8) | (dv.getUint8(31) << 16),
  };
}

interface ZidxInfo {
  contentStart: number;
  contentLen: number;
}

/** Find the first GOP chunk using the ZIDX chunk's length (not byte search).
 *  D12: byte-searching for "GOP\0" can match a ZIDX entry that happens to
 *  contain those bytes, shifting every offset and skipping META stamping.
 *  The ZIDX chunk's declared length lets us jump directly to the first GOP.
 */
function findFirstGop(bytes: Uint8Array, zidx: ZidxInfo): number | null {
  const firstGopOffset = zidx.contentStart + zidx.contentLen;
  if (firstGopOffset + CHUNK_HEADER_SIZE > bytes.length) return null;
  // Verify it's actually a GOP chunk.
  if (bytes[firstGopOffset] === 0x47 && bytes[firstGopOffset + 1] === 0x4F &&
      bytes[firstGopOffset + 2] === 0x50 && bytes[firstGopOffset + 3] === 0x00) {
    return firstGopOffset;
  }
  return null;
}

/**
 * Find the ZIDX chunk. §E.7: it always sits immediately after the ZMBC
 * header chunk (before the first GOP).
 */
function findZidx(bytes: Uint8Array): ZidxInfo | null {
  const pos = CHUNK_HEADER_SIZE + HEADER_CONTENT_SIZE;
  if (pos + CHUNK_HEADER_SIZE > bytes.length) return null;
  if (bytes[pos] !== 0x5A || bytes[pos + 1] !== 0x49 ||
      bytes[pos + 2] !== 0x44 || bytes[pos + 3] !== 0x58) return null;
  const contentLen = (bytes[pos + 4] | (bytes[pos + 5] << 8) |
                      (bytes[pos + 6] << 16) | (bytes[pos + 7] << 24)) >>> 0;
  const contentStart = pos + CHUNK_HEADER_SIZE;
  if (contentStart + contentLen > bytes.length || contentLen < 4) return null;
  return { contentStart, contentLen };
}
