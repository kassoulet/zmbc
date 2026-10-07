/**
 * @vitest-environment node
 *
 * Unit tests for `ZmbcRemoteFile`'s read batching against a mocked HTTP
 * range server (no WASM, no DOM).
 *
 * Covers:
 *   - open() issues ONE request (header + file size + §E.7 index + first
 *     GOP blocks), not the old four-request sequence
 *   - fetchFrameRange fetches the exact GOP-aligned byte span in ONE
 *     request — no fixed 1 MiB grid alignment (request sizing is the
 *     decoder's job: ≥2 GOPs, 1 MiB floor)
 *   - fetchFrameRange serves the overlap with the initial read from cache
 *     and fetches only the uncovered suffix (the first GOP batch never
 *     re-downloads the initial chunk)
 *   - block slices are exact (length + first/last byte)
 *   - a server that ignores Range (whole-file 200) is refused
 *   - files smaller than 1 MiB open with a single clamped request
 */
import { describe, expect, it, vi, beforeEach, afterEach } from "vitest";
import { ZmbcRemoteFile, crc32c, MAX_GOP_BLOCK_BYTES } from "./decoder";
import { DEFAULT_FETCH_POLICY } from "./fetch-policy";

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

/** Overwrite ZIDX entry `i`'s block size and re-stamp the chunk CRC so the
 *  index still passes the checksum (a hostile-but-valid file). */
function setEntrySize(file: Uint8Array, i: number, size: number): void {
  const dv = new DataView(file.buffer);
  const zidxLen = dv.getUint32(44 + 4, true);
  dv.setUint32(56 + 4 + i * 5, size, true);
  dv.setUint32(44 + 8, crc32c(file.subarray(56, 56 + zidxLen)), true);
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

  it("open() sizes the initial read to the caller's fetch-policy floor", async () => {
    const gopCount = 300;
    const gopSize = 4096;
    const file = buildZmbc(gopCount, gopSize);
    const { fetchMock, calls } = makeRangeServer(file);
    vi.stubGlobal("fetch", fetchMock);

    // A power user dropped the floor to 256 KB: the one up-front request
    // follows it (the decoder passes its configured minBatchFetchSize).
    // Small GOPs never exceed the floor, so there is no extension request.
    const floor = 256 * 1024;
    const rf = await ZmbcRemoteFile.open("mock://video.zmbc", {
      ...DEFAULT_FETCH_POLICY,
      minBatchFetchSize: floor,
    });

    expect(calls).toHaveLength(1);
    expect(calls[0]).toEqual({ method: "GET", start: 0, end: floor - 1 });
    // The smaller initial read still covers header + index + first GOPs.
    expect(rf.headerBytes!.length).toBe(44);
    expect(rf.indexEntries).toHaveLength(gopCount);
  });

  it("open() extends the initial read to the policy's GOP depth when large GOPs leave the floor short", async () => {
    // 2 GOPs = 1.6 MB > the 1 MiB floor: the default depth-2 policy's first
    // batch spans past the floor, so open() must fetch the exact tail and
    // append it to the initial chunk BEFORE resolving.
    const gopCount = 4;
    const gopSize = 800_000;
    const file = buildZmbc(gopCount, gopSize);
    const { fetchMock, calls } = makeRangeServer(file);
    vi.stubGlobal("fetch", fetchMock);

    const rf = await ZmbcRemoteFile.open("mock://video.zmbc");

    const gopBase = 44 + 12 + (4 + gopCount * 5);
    expect(calls).toHaveLength(2);
    // Request 1: the floor read. Request 2: the exact tail through the
    // end of the 2nd GOP (start of the 3rd).
    expect(calls[0]).toEqual({ method: "GET", start: 0, end: CHUNK - 1 });
    expect(calls[1]).toEqual({ method: "GET", start: CHUNK, end: gopBase + 2 * gopSize - 1 });
    // The initial chunk now spans the full first-batch region.
    expect(rf["_initialChunk"]!.length).toBe(gopBase + 2 * gopSize);
    expect(rf.indexEntries).toHaveLength(gopCount);
  });

  it("open() clamps the initial-read extension to the policy cap", async () => {
    // depth 4 with 900 KB GOPs: 4 GOPs = 3.6 MB, but the 2 MiB cap stops
    // the extension at 3 GOPs (2.7 MB) — the same span the batch planner
    // would cap at.
    const gopCount = 5;
    const gopSize = 900_000;
    const file = buildZmbc(gopCount, gopSize);
    const { fetchMock, calls } = makeRangeServer(file);
    vi.stubGlobal("fetch", fetchMock);

    const policy = {
      ...DEFAULT_FETCH_POLICY,
      minUndecodedGops: 4,
      maxBatchFetchBytes: 2 * 1024 * 1024,
    };
    const rf = await ZmbcRemoteFile.open("mock://video.zmbc", policy);

    expect(calls).toHaveLength(2);
    expect(calls[0]).toEqual({ method: "GET", start: 0, end: CHUNK - 1 });
    expect(calls[1]).toEqual({
      method: "GET",
      start: CHUNK,
      end: policy.maxBatchFetchBytes - 1,
    });
    expect(rf["_initialChunk"]!.length).toBe(policy.maxBatchFetchBytes);
  });

  it("open() does not extend the initial read when the floor already covers the policy depth", async () => {
    // Small GOPs: 2 GOPs = 8 KB << the 1 MiB floor, so the floor read
    // already covers far more than the depth-2 policy needs — one request.
    const gopCount = 300;
    const gopSize = 4096;
    const file = buildZmbc(gopCount, gopSize);
    const { fetchMock, calls } = makeRangeServer(file);
    vi.stubGlobal("fetch", fetchMock);

    const rf = await ZmbcRemoteFile.open("mock://video.zmbc");

    expect(calls).toHaveLength(1);
    expect(calls[0]).toEqual({ method: "GET", start: 0, end: CHUNK - 1 });
    expect(rf["_initialChunk"]!.length).toBe(CHUNK);
  });

  it("fetchFrameRange fetches the exact GOP-aligned span in one request", async () => {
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

    // ONE exact request for the span — not a 1 MiB grid-aligned chunk.
    // (The 180 KB span is below the 1 MiB floor only because this test
    // drives the raw API; the decoder's `_planBlockBatch` enforces the
    // floor for real playback requests.)
    expect(calls).toHaveLength(2);
    expect(calls[1]).toEqual({ method: "GET", start, end });
  });

  it("fetchFrameRange serves the seeded prefix from cache and fetches only the suffix", async () => {
    const gopSize = 60000;
    const gopCount = 40;
    const file = buildZmbc(gopCount, gopSize); // ~2.3 MiB
    const { fetchMock, calls } = makeRangeServer(file);
    vi.stubGlobal("fetch", fetchMock);

    const rf = await ZmbcRemoteFile.open("mock://video.zmbc");
    expect(calls).toHaveLength(1); // initial 1 MiB chunk only

    const gopBase = 44 + 12 + (4 + gopCount * 5); // 260
    const end = gopBase + 21 * gopSize - 1;
    const span = await rf.fetchFrameRange(0, 20);

    // The span's prefix (inside the seeded 1 MiB chunk) is served from
    // cache; ONE exact request covers only the uncovered suffix — the
    // first GOP batch must not re-download what open() already fetched.
    expect(span).toHaveLength(end - gopBase + 1);
    expect(span[0]).toBe(0);
    expect(span[end - gopBase]).toBe(0xee);
    expect(calls).toHaveLength(2);
    expect(calls[1].start).toBe(CHUNK); // first byte past chunk 0
    expect(calls[1].end).toBe(end);
  });

  it("refuses an index entry larger than MAX_GOP_BLOCK_BYTES (D13)", async () => {
    const file = buildZmbc(20, 4096);
    setEntrySize(file, 0, MAX_GOP_BLOCK_BYTES + 1);
    vi.stubGlobal("fetch", makeRangeServer(file).fetchMock);

    await expect(ZmbcRemoteFile.open("mock://video.zmbc")).rejects.toThrow(/GOP 0 declares/);
  });

  it("drops an index whose GOPs run past the end of the file (D6)", async () => {
    const file = buildZmbc(20, 4096);
    setEntrySize(file, 19, 4096 * 2); // last GOP ends one GOP past EOF
    vi.stubGlobal("fetch", makeRangeServer(file).fetchMock);

    const rf = await ZmbcRemoteFile.open("mock://video.zmbc");
    expect(rf.indexEntries).toHaveLength(0);
  });

  it("never fetches a ZIDX chunk declared longer than the file (D6)", async () => {
    const file = buildZmbc(20, 4096);
    new DataView(file.buffer).setUint32(44 + 4, 0xfffffff0, true);
    const { fetchMock, calls } = makeRangeServer(file);
    vi.stubGlobal("fetch", fetchMock);

    const rf = await ZmbcRemoteFile.open("mock://video.zmbc");
    expect(rf.indexEntries).toHaveLength(0);
    // Initial read + the 12-byte chunk header — no multi-GiB content fetch.
    expect(calls.every((c) => c.end - c.start < CHUNK)).toBe(true);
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

    // The whole file sits inside the initial read — a full-GOP-stream
    // fetch costs no additional request.
    const all = await rf.fetchFrameRange(0, gopCount - 1);
    expect(all).toHaveLength(gopCount * gopSize);
    expect(all[0]).toBe(0);
    expect(calls).toHaveLength(1);
  });
});
