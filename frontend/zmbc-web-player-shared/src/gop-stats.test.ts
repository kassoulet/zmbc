/**
 * Unit tests for `.zmbc` head parsing.
 *
 * The upload page must be able to inspect a multi-gigabyte file without reading
 * it into memory, which works only because everything it needs — the header and
 * the complete §E.7 at-start ZIDX — lives at the front of the file. These tests
 * pin that: the same buffer truncated to a head slice must still report every
 * GOP's size and frame count, and must not silently under-report totals the way
 * deriving them from a partial lead-in walk would.
 */
import { describe, it, expect } from "vitest";
import { parseGopStats, parseZmbcHeader } from "./gop-stats";

const HEADER_CHUNK = 44; // 12-byte envelope + 32-byte content
const GOP_LEADIN = 28;

interface GopSpec {
  frames: number;
  /** Total on-disk chunk size (12-byte envelope + content). */
  chunkSize: number;
  width?: number;
  height?: number;
}

/** Build a minimal but structurally valid `.zmbc`: header, at-start ZIDX, GOPs. */
function buildZmbc(gops: GopSpec[], opts: { width?: number; height?: number } = {}): Uint8Array {
  const width = opts.width ?? 320;
  const height = opts.height ?? 200;
  const totalFrames = gops.reduce((s, g) => s + g.frames, 0);

  const zidxContent = 4 + gops.length * 5;
  const total =
    HEADER_CHUNK + 12 + zidxContent + gops.reduce((s, g) => s + g.chunkSize, 0);
  const buf = new Uint8Array(total);
  const dv = new DataView(buf.buffer);

  // ── header chunk ──
  buf.set([0x5a, 0x4d, 0x42, 0x43], 0); // "ZMBC"
  dv.setUint32(4, 32, true);
  dv.setUint16(12 + 0, 1, true); // version
  dv.setUint16(12 + 2, width, true);
  dv.setUint16(12 + 4, height, true);
  buf[12 + 6] = 0x10; // pixel_format RGB565
  buf[12 + 7] = 1; // compression
  dv.setUint32(12 + 23, totalFrames, true);
  buf[12 + 27] = 0; // flags: no per-GOP blocks
  buf[12 + 29] = gops.length & 0xff;

  // ── ZIDX chunk (at-start, §E.7) ──
  let p = HEADER_CHUNK;
  buf.set([0x5a, 0x49, 0x44, 0x58], p); // "ZIDX"
  dv.setUint32(p + 4, zidxContent, true);
  const zc = p + 12;
  dv.setUint32(zc, gops.length, true);
  gops.forEach((g, i) => {
    dv.setUint32(zc + 4 + i * 5, g.chunkSize, true);
    buf[zc + 4 + i * 5 + 4] = g.frames;
  });

  // ── GOP chunks ──
  p = zc + zidxContent;
  for (const g of gops) {
    buf.set([0x47, 0x4f, 0x50, 0x00], p); // "GOP\0"
    dv.setUint32(p + 4, g.chunkSize - 12, true);
    const c = p + 12;
    dv.setUint16(c + 13, g.frames, true);
    dv.setUint16(c + 23, g.width ?? width, true);
    dv.setUint16(c + 25, g.height ?? height, true);
    buf[c + 27] = 0xff; // par: inherit
    p += g.chunkSize;
  }
  return buf;
}

const SPEC: GopSpec[] = [
  { frames: 10, chunkSize: 12 + GOP_LEADIN + 100 },
  { frames: 20, chunkSize: 12 + GOP_LEADIN + 200 },
  { frames: 5, chunkSize: 12 + GOP_LEADIN + 50 },
];

describe("parseZmbcHeader", () => {
  it("parses a header from the first 44 bytes alone", () => {
    const full = buildZmbc(SPEC, { width: 640, height: 480 });
    const header = parseZmbcHeader(full.subarray(0, HEADER_CHUNK));
    expect(header).not.toBeNull();
    expect(header!.width).toBe(640);
    expect(header!.height).toBe(480);
    expect(header!.frame_count).toBe(35);
  });

  it("rejects a short buffer, bad magic and an unknown version", () => {
    const full = buildZmbc(SPEC);
    expect(parseZmbcHeader(full.subarray(0, 20))).toBeNull();

    const badMagic = full.slice();
    badMagic[0] = 0x00;
    expect(parseZmbcHeader(badMagic)).toBeNull();

    const badVersion = full.slice();
    new DataView(badVersion.buffer).setUint16(12, 99, true);
    expect(parseZmbcHeader(badVersion)).toBeNull();
  });
});

describe("parseGopStats on a complete buffer", () => {
  it("reports every GOP and reads every lead-in", () => {
    const full = buildZmbc(SPEC);
    const stats = parseGopStats(full)!;
    expect(stats.totalGops).toBe(3);
    expect(stats.totalFrames).toBe(35);
    expect(stats.totalSize).toBe(full.length);
    expect(stats.leadinsRead).toBe(3);
    expect(stats.gops.map((g) => g.chunkSize)).toEqual(SPEC.map((s) => s.chunkSize));
    expect(stats.gops.map((g) => g.frameCount)).toEqual([10, 20, 5]);
  });

  it("reads per-GOP dimensions from the lead-in, not the header", () => {
    const full = buildZmbc([
      { frames: 4, chunkSize: 12 + GOP_LEADIN + 10, width: 640, height: 400 },
      { frames: 4, chunkSize: 12 + GOP_LEADIN + 10, width: 320, height: 200 },
    ]);
    const stats = parseGopStats(full)!;
    expect(stats.gops[0].width).toBe(640);
    expect(stats.gops[1].width).toBe(320);
  });
});

describe("parseGopStats on a head slice", () => {
  /** Head that reaches the first GOP's lead-in but stops before the second. */
  function headSlice(full: Uint8Array): Uint8Array {
    const firstGop = HEADER_CHUNK + 12 + (4 + SPEC.length * 5);
    return full.subarray(0, firstGop + 12 + GOP_LEADIN);
  }

  it("still reports totals for GOPs beyond the slice", () => {
    // This is the whole point: a partial lead-in walk must not become a
    // partial answer. Sizes and frame counts come from the ZIDX, which is
    // complete at the head, and the total frame count from the header.
    const full = buildZmbc(SPEC);
    const stats = parseGopStats(headSlice(full), full.length)!;
    expect(stats.totalGops).toBe(3);
    expect(stats.totalFrames).toBe(35);
    expect(stats.gops).toHaveLength(3);
    expect(stats.gops.map((g) => g.chunkSize)).toEqual(SPEC.map((s) => s.chunkSize));
    expect(stats.gops.map((g) => g.frameCount)).toEqual([10, 20, 5]);
  });

  it("reports the real file size, not the slice length", () => {
    const full = buildZmbc(SPEC);
    const head = headSlice(full);
    expect(head.length).toBeLessThan(full.length);
    expect(parseGopStats(head, full.length)!.totalSize).toBe(full.length);
    // Without the hint it can only report what it was given.
    expect(parseGopStats(head)!.totalSize).toBe(head.length);
  });

  it("says how many lead-ins it actually read", () => {
    const full = buildZmbc(SPEC);
    const stats = parseGopStats(headSlice(full), full.length)!;
    expect(stats.leadinsRead).toBe(1);
  });

  it("falls back to the header's dimensions for unread GOPs", () => {
    const full = buildZmbc(SPEC, { width: 640, height: 480 });
    const stats = parseGopStats(headSlice(full), full.length)!;
    // GOP 0's lead-in was read; the rest inherit, and a null pixelFormat is
    // exactly how an inherited format is already reported.
    expect(stats.gops[0].width).toBe(640);
    expect(stats.gops[2].width).toBe(640);
    expect(stats.gops[2].height).toBe(480);
    expect(stats.gops[2].pixelFormat).toBeNull();
    expect(stats.gops[2].par).toBe(0xff);
  });

  it("keeps per-GOP offsets absolute so they address the whole file", () => {
    const full = buildZmbc(SPEC);
    const stats = parseGopStats(headSlice(full), full.length)!;
    const firstGop = HEADER_CHUNK + 12 + (4 + SPEC.length * 5);
    expect(stats.gops[0].offset).toBe(firstGop);
    expect(stats.gops[1].offset).toBe(firstGop + SPEC[0].chunkSize);
    // The last GOP's offset is past the slice, which is the point.
    expect(stats.gops[2].offset).toBeGreaterThan(stats.totalSize - full.length + firstGop);
  });
});

describe("degenerate input", () => {
  it("returns null without a ZIDX", () => {
    const full = buildZmbc(SPEC);
    full[HEADER_CHUNK] = 0x00; // corrupt the "ZIDX" fourcc
    expect(parseGopStats(full)).toBeNull();
  });

  it("handles a zero-GOP index", () => {
    const stats = parseGopStats(buildZmbc([]), 12345);
    expect(stats).not.toBeNull();
    expect(stats!.totalGops).toBe(0);
    expect(stats!.gops).toEqual([]);
    expect(stats!.totalSize).toBe(12345);
  });
});
