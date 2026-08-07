/**
 * @vitest-environment node
 *
 * Unit tests for `ZmbcRemoteFile`'s read batching against a mocked HTTP
 * range server (no WASM, no DOM).
 *
 * Covers:
 *   - open() issues ONE request (header + file size + §E.7 index + first
 *     GOP blocks), not the old four-request sequence
 *   - GOP block reads inside an already-fetched aligned chunk cost no
 *     request (chunk-cache hits)
 *   - a read beyond the initial chunk fetches one whole aligned chunk of
 *     at least `MIN_BATCH_FETCH_SIZE` (1 MiB), never a small range
 *   - block slices are exact (length + first/last byte)
 *   - a server that ignores Range (whole-file 200) is refused
 *   - files smaller than 1 MiB open with a single clamped request
 */
import { describe, expect, it, vi, beforeEach, afterEach } from "vitest";
import { ZmbcRemoteFile, crc32c } from "./decoder";

const CHUNK = 1024 * 1024; // MIN_BATCH_FETCH_SIZE

/** Build a minimal chunked-format .zmbc: header chunk (12+32), §E.7 ZIDX
 *  chunk (12 + 4 + 5·N), then N GOP blocks. Each block's first byte is
 *  stamped with its block index and its last byte with 0xEE so tests can
 *  verify slices land exactly. */
function buildZmbc(gopCount: number, gopSize: number): Uint8Array {
  const zidxLen = 4 + gopCount * 5;
  const gopBase = 44 + 12 + zidxLen;
  const total = gopBase + gopCount * gopSize;
  const buf = new Uint8Array(total);
  const dv = new DataView(buf.buffer);

  // Header chunk at 0: name "ZMBC", content length 32, CRC unused.
  buf.set([0x5a, 0x4d, 0x42, 0x43], 0);
  dv.setUint32(4, 32, true);
  dv.setUint32(8, 0, true);
  buf.set([0x5a, 0x4d, 0x42, 0x43], 12); // chunked content begins with magic

  // §E.7 ZIDX chunk at 44: name, length, CRC-32C of the content.
  const zidxStart = 44;
  const contentStart = zidxStart + 12;
  buf.set([0x5a, 0x49, 0x44, 0x58], zidxStart); // "ZIDX"
  dv.setUint32(zidxStart + 4, zidxLen, true);
  const zidxContent = buf.subarray(contentStart, contentStart + zidxLen);
  dv.setUint32(contentStart, gopCount, true);
  for (let i = 0; i < gopCount; i++) {
    dv.setUint32(contentStart + 4 + i * 5, gopSize, true);
    dv.setUint8(contentStart + 4 + i * 5 + 4, 0); // unknown frame count
  }
  dv.setUint32(zidxStart + 8, crc32c(zidxContent), true);

  // GOP blocks.
  for (let i = 0; i < gopCount; i++) {
    const b = contentStart + zidxLen + i * gopSize;
    buf[b] = i;
    buf[b + gopSize - 1] = 0xee;
  }
  return buf;
}

interface RangeCall {
  method: string;
  start: number;
  end: number;
}

/** A mock HTTP server honouring byte ranges. Records every request's
 *  [start, end] so tests can assert request sizes and counts. */
function makeRangeServer(file: Uint8Array, opts: { ignoreRange?: boolean } = {}) {
  const calls: RangeCall[] = [];
  const fetchMock = vi.fn(async (_url: string, init?: RequestInit): Promise<unknown> => {
    const headers = (init?.headers ?? {}) as Record<string, string>;
    const range = headers["Range"];

    if (init?.method === "HEAD") {
      return {
        ok: true,
        status: 200,
        headers: {
          get: (name: string) => (name === "Content-Length" ? String(file.length) : null),
        },
        arrayBuffer: async () => new ArrayBuffer(0),
      };
    }

    if (!range) {
      throw new Error("mock server: expected a Range header");
    }
    const m = range.match(/bytes=(\d+)-(\d+)/);
    if (!m) throw new Error(`mock server: unparseable Range ${range}`);
    const reqStart = parseInt(m[1], 10);
    const reqEnd = parseInt(m[2], 10);

    if (opts.ignoreRange) {
      // Server ignores the Range header and sends the whole file (HTTP 200).
      const buf = file.buffer.slice(file.byteOffset, file.byteOffset + file.byteLength) as ArrayBuffer;
      return {
        ok: true,
        status: 200,
        headers: { get: () => null },
        arrayBuffer: async () => buf,
      };
    }

    const start = reqStart;
    const end = Math.min(reqEnd, file.length - 1);
    calls.push({ method: "GET", start, end });
    const slice = file.subarray(start, end + 1);
    const buf = slice.buffer.slice(slice.byteOffset, slice.byteOffset + slice.byteLength) as ArrayBuffer;
    return {
      ok: true,
      status: 206,
      headers: {
        get: (name: string) =>
          name === "Content-Range" ? `bytes ${start}-${end}/${file.length}` : null,
      },
      arrayBuffer: async () => buf,
    };
  });
  return { fetchMock, calls };
}

describe("ZmbcRemoteFile read batching", () => {
  beforeEach(() => {
    vi.restoreAllMocks();
  });

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it("open() issues ONE request covering header, index and first GOP blocks", async () => {
    const gopCount = 300;
    const gopSize = 4096;
    const file = buildZmbc(gopCount, gopSize);
    const { fetchMock, calls } = makeRangeServer(file);
    vi.stubGlobal("fetch", fetchMock);

    const rf = await ZmbcRemoteFile.open("mock://video.zmbc");

    // Exactly one network request, for the initial 1 MiB chunk.
    expect(calls).toHaveLength(1);
    expect(calls[0]).toEqual({ method: "GET", start: 0, end: CHUNK - 1 });

    // File size from Content-Range on that same response.
    expect(rf.fileSize).toBe(file.length);
    // Header bytes and the full index parsed from the same buffer.
    expect(rf.headerBytes!.length).toBe(44);
    expect(rf.supportsRange).toBe(true);
    expect(rf.indexEntries).toHaveLength(gopCount);
    expect(rf.indexEntries[0].offset).toBe(44 + 12 + (4 + gopCount * 5));
    // End of the GOP stream derived from the index Σ.
    expect(rf["_frameRegionEnd"]).toBe(44 + 12 + (4 + gopCount * 5) + gopCount * gopSize);
  });

  it("serves blocks inside the initial chunk from cache — no extra request", async () => {
    const gopSize = 4096;
    const file = buildZmbc(60, gopSize); // ~250 KB file, fully inside chunk 0
    const { fetchMock, calls } = makeRangeServer(file);
    vi.stubGlobal("fetch", fetchMock);

    const rf = await ZmbcRemoteFile.open("mock://video.zmbc");
    expect(calls).toHaveLength(1);

    for (let i = 0; i < 5; i++) {
      const block = await rf.fetchFrameBlock(i);
      expect(block).toHaveLength(gopSize);
      expect(block[0]).toBe(i);
      expect(block[block.length - 1]).toBe(0xee);
    }
    // All five blocks came from the seeded chunk — zero new requests.
    expect(calls).toHaveLength(1);
  });

  it("a read beyond the initial chunk fetches one aligned >=1 MiB chunk; neighbours are cache hits", async () => {
    const gopSize = 60000; // ~58.6 KB blocks
    const gopCount = 40; // ~2.3 MiB file
    const file = buildZmbc(gopCount, gopSize);
    const { fetchMock, calls } = makeRangeServer(file);
    vi.stubGlobal("fetch", fetchMock);

    const rf = await ZmbcRemoteFile.open("mock://video.zmbc");
    expect(calls).toHaveLength(1); // initial chunk only

    const gopBase = 44 + 12 + (4 + gopCount * 5);
    const off20 = gopBase + 20 * gopSize; // 1200260 — past 1 MiB
    expect(off20).toBeGreaterThan(CHUNK);

    const block20 = await rf.fetchFrameBlock(20);
    expect(block20).toHaveLength(gopSize);
    expect(block20[0]).toBe(20);

    // One aligned request: rounded down to the 1 MiB boundary, full chunk.
    expect(calls).toHaveLength(2);
    const [chunkCall] = calls.slice(1);
    expect(chunkCall.start).toBe(Math.floor(off20 / CHUNK) * CHUNK);
    expect(chunkCall.end - chunkCall.start + 1).toBe(CHUNK); // full 1 MiB

    // Block 21 lives in the same aligned chunk — served from cache.
    const block21 = await rf.fetchFrameBlock(21);
    expect(block21[0]).toBe(21);
    expect(calls).toHaveLength(2);
  });

  it("assembles a block that spans two aligned chunks", async () => {
    const gopSize = 60000;
    const gopCount = 40;
    const file = buildZmbc(gopCount, gopSize); // ~2.3 MiB
    const { fetchMock, calls } = makeRangeServer(file);
    vi.stubGlobal("fetch", fetchMock);

    const rf = await ZmbcRemoteFile.open("mock://video.zmbc");

    const gopBase = 44 + 12 + (4 + gopCount * 5); // 260
    const start = gopBase + 17 * gopSize; // 1020260 — inside chunk 0
    const end = gopBase + 18 * gopSize - 1; // 1080259 — inside chunk 1
    expect(start).toBeLessThan(CHUNK);
    expect(end).toBeGreaterThanOrEqual(CHUNK); // block crosses the 1 MiB boundary

    const block = await rf.fetchFrameBlock(17);

    // Exact block bytes assembled from the seeded chunk 0 + one new fetch
    // of chunk 1 (which, being aligned, is a full 1 MiB request).
    expect(block).toHaveLength(gopSize);
    expect(block[0]).toBe(17);
    expect(block[block.length - 1]).toBe(0xee);
    expect(calls).toHaveLength(2);
    expect(calls[1].start).toBe(CHUNK);
    expect(calls[1].end - calls[1].start + 1).toBe(CHUNK);
  });

  it("shares one request between concurrent readers of the same chunk", async () => {
    const gopSize = 60000;
    const gopCount = 40;
    const file = buildZmbc(gopCount, gopSize);
    const { fetchMock, calls } = makeRangeServer(file);
    vi.stubGlobal("fetch", fetchMock);

    const rf = await ZmbcRemoteFile.open("mock://video.zmbc");
    expect(calls).toHaveLength(1);

    // Two blocks in chunk 1 fetched concurrently — one network request.
    const [a, b] = await Promise.all([rf.fetchFrameBlock(20), rf.fetchFrameBlock(21)]);
    expect(a[0]).toBe(20);
    expect(b[0]).toBe(21);
    expect(calls).toHaveLength(2); // initial chunk + ONE aligned fetch
    expect(calls[1].start).toBe(CHUNK);
  });

  it("fetchFrameRange returns an exact span and shares the chunk cache", async () => {
    const gopSize = 60000;
    const gopCount = 40;
    const file = buildZmbc(gopCount, gopSize);
    const { fetchMock, calls } = makeRangeServer(file);
    vi.stubGlobal("fetch", fetchMock);

    const rf = await ZmbcRemoteFile.open("mock://video.zmbc");

    const gopBase = 44 + 12 + (4 + gopCount * 5);
    const start = gopBase + 20 * gopSize;
    // fetchFrameRange(20, 22) spans blocks 20..22 → ends at block 23's offset - 1.
    const end = gopBase + 23 * gopSize - 1;
    const span = await rf.fetchFrameRange(20, 22);

    // Exact requested span (block 20 start .. block 23 start - 1).
    expect(span).toHaveLength(end - start + 1);
    expect(span[0]).toBe(20);
    expect(span[end - start]).toBe(0xee);

    // The underlying request was still a full aligned 1 MiB chunk.
    expect(calls).toHaveLength(2);
    expect(calls[1].end - calls[1].start + 1).toBe(CHUNK);
  });

  it("refuses a server that ignores Range (whole-file 200) when the file is large", async () => {
    const file = buildZmbc(300, 4096); // ~1.3 MiB — larger than the request
    const { fetchMock } = makeRangeServer(file, { ignoreRange: true });
    vi.stubGlobal("fetch", fetchMock);

    const rf = await ZmbcRemoteFile.open("mock://video.zmbc");
    expect(rf.supportsRange).toBe(false);
  });

  it("opens a file smaller than 1 MiB with one clamped request", async () => {
    const gopSize = 4096;
    const gopCount = 20;
    const file = buildZmbc(gopCount, gopSize); // ~82 KB
    expect(file.length).toBeLessThan(CHUNK);
    const { fetchMock, calls } = makeRangeServer(file);
    vi.stubGlobal("fetch", fetchMock);

    const rf = await ZmbcRemoteFile.open("mock://video.zmbc");

    expect(calls).toHaveLength(1);
    expect(calls[0].start).toBe(0);
    expect(calls[0].end).toBe(file.length - 1); // server clamps to EOF
    expect(rf.fileSize).toBe(file.length);
    expect(rf.indexEntries).toHaveLength(gopCount);
  });
});
