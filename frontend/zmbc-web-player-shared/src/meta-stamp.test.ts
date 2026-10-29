/**
 * @vitest-environment node
 *
 * Unit tests for `meta-stamp.ts` — the META-chunk writer used by the
 * upload portal (no WASM, no DOM; Blob is a Node global).
 *
 * Covers:
 *   - content serialization (null-separated `name=value`, no trailing null,
 *     null-byte stripping)
 *   - chunk envelope (fourcc, LE length, CRC-32C over the content)
 *   - payload → META key mapping (camelCase → farm snake_case, arrays → first)
 *   - append after the last GOP when no META exists
 *   - merge over an existing trailing META chunk (unknown keys preserved,
 *     replaced keys overridden — `tags set` semantics)
 *   - passthrough + console.warn for empty entries / unparseable files /
 *     files with no GOPs
 */
import { describe, expect, it, vi } from "vitest";
import { crc32c } from "./decoder";
import { parseGopStats } from "./gop-stats";
import {
  buildMetaChunk,
  metaEntriesFromPayload,
  readMetaPairs,
  serializeMetaContent,
  withMetaChunk,
} from "./meta-stamp";

const CHUNK_HEADER_SIZE = 12;

/** Build a minimal chunked-format .zmbc: header chunk (12+32, version 1),
 *  at-start ZIDX chunk (12 + 4 + 5·N), then N real GOP\0 chunks whose ZIDX
 *  entry sizes are the full on-disk chunk size (12-byte envelope + content).
 *  Each GOP content's first byte is stamped with its index so slices can be
 *  verified exactly. */
function buildZmbc(gopCount: number, gopSize: number): Uint8Array {
  const gopContentLen = Math.max(1, gopSize - 12);
  const gopChunkLen = 12 + gopContentLen;
  const zidxLen = 4 + gopCount * 5;
  const gopBase = 44 + 12 + zidxLen;
  const total = gopBase + gopCount * gopChunkLen;
  const buf = new Uint8Array(total);
  const dv = new DataView(buf.buffer);

  // ZMBC header chunk: 12-byte envelope + 32-byte content (version 1).
  buf.set([0x5a, 0x4d, 0x42, 0x43], 0);
  dv.setUint32(4, 32, true);
  dv.setUint32(8, 0, true);
  const h = new DataView(buf.buffer, 12, 32);
  h.setUint16(0, 1, true); // version = 1
  h.setUint16(2, 64, true); // width
  h.setUint16(4, 48, true); // height

  // At-start ZIDX chunk.
  const zidxStart = 44;
  const contentStart = zidxStart + 12;
  buf.set([0x5a, 0x49, 0x44, 0x58], zidxStart); // "ZIDX"
  dv.setUint32(zidxStart + 4, zidxLen, true);
  dv.setUint32(contentStart, gopCount, true);
  for (let i = 0; i < gopCount; i++) {
    dv.setUint32(contentStart + 4 + i * 5, gopChunkLen, true);
    dv.setUint8(contentStart + 4 + i * 5 + 4, 0);
  }
  dv.setUint32(zidxStart + 8, crc32c(buf.subarray(contentStart, contentStart + zidxLen)), true);

  // GOP chunks with real "GOP\0" envelopes.
  for (let i = 0; i < gopCount; i++) {
    const b = gopBase + i * gopChunkLen;
    buf.set([0x47, 0x4f, 0x50, 0x00], b); // "GOP\0"
    dv.setUint32(b + 4, gopContentLen, true);
    const content = buf.subarray(b + 12, b + gopChunkLen);
    dv.setUint32(b + 8, crc32c(content), true);
    content[0] = i;
  }
  return buf;
}

function blobOf(bytes: Uint8Array): Blob {
  return new Blob([bytes as BlobPart]);
}

async function bytesOf(blob: Blob): Promise<Uint8Array> {
  return new Uint8Array(await blob.arrayBuffer());
}

/** Find the first META chunk in a buffer, if any. Returns its start offset. */
function findMeta(bytes: Uint8Array): number {
  for (let i = 0; i + 4 <= bytes.length; i++) {
    if (bytes[i] === 0x4d && bytes[i + 1] === 0x45 && bytes[i + 2] === 0x54 && bytes[i + 3] === 0x41) {
      return i;
    }
  }
  return -1;
}

describe("serializeMetaContent", () => {
  it("writes null-separated name=value pairs without a trailing null", () => {
    const out = serializeMetaContent([
      ["title", "My Demo"],
      ["author", "Fairlight"],
    ]);
    expect(new TextDecoder().decode(out)).toBe("title=My Demo\0author=Fairlight");
  });

  it("returns empty bytes for no pairs", () => {
    expect(serializeMetaContent([]).length).toBe(0);
  });

  it("strips null bytes from keys and values", () => {
    const out = serializeMetaContent([
      ["ti\0tle", "My\0Demo"],
      ["plain", "value"],
    ]);
    expect(new TextDecoder().decode(out)).toBe("title=MyDemo\0plain=value");
  });
});

describe("buildMetaChunk", () => {
  it("emits a well-formed META envelope with a CRC-32C over the content", () => {
    const content = serializeMetaContent([["title", "X"]]);
    const chunk = buildMetaChunk([["title", "X"]]);
    expect(chunk.length).toBe(CHUNK_HEADER_SIZE + content.length);
    expect(String.fromCharCode(chunk[0], chunk[1], chunk[2], chunk[3])).toBe("META");
    const dv = new DataView(chunk.buffer, chunk.byteOffset, chunk.byteLength);
    expect(dv.getUint32(4, true)).toBe(content.length);
    expect(dv.getUint32(8, true)).toBe(crc32c(content));
    expect(chunk.subarray(12)).toEqual(content);
  });
});

describe("metaEntriesFromPayload", () => {
  it("maps upload payload keys to the farm's snake_case META keys", () => {
    const pairs = metaEntriesFromPayload({
      title: "My Demo",
      groups: ["Fairlight", "TRSI"],
      type: "demo",
      platforms: ["MS-DOS", "Amiga"],
      pouet_id: 26623,
      releaseDate: "2026-08-07",
      releaseParty: "The Gathering",
      compo: "Wild",
      ranked: 1,
      popularity: 9.5,
      visibility: "public", // not a META key — must be dropped
    });
    expect(pairs).toEqual([
      ["title", "My Demo"],
      ["author", "Fairlight"],
      ["type", "demo"],
      ["platform", "MS-DOS"],
      ["pouet_id", "26623"],
      ["release_date", "2026-08-07"],
      ["release_party", "The Gathering"],
      ["compo", "Wild"],
      ["ranked", "1"],
      ["popularity", "9.5"],
    ]);
  });

  it("maps a compo result status to the farm's rank_status key", () => {
    const pairs = metaEntriesFromPayload({
      compo: "pc demo",
      rankStatus: "disqualified",
    });
    expect(pairs).toEqual([
      ["compo", "pc demo"],
      ["rank_status", "disqualified"],
    ]);
  });

  it("drops empty values and legacy single group/platform fallbacks", () => {
    expect(
      metaEntriesFromPayload({ title: "", group: "Solo", platforms: [] }),
    ).toEqual([["author", "Solo"]]);
    expect(metaEntriesFromPayload({})).toEqual([]);
  });
});

describe("readMetaPairs", () => {
  it("reads the trailing META chunk back, last occurrence winning", async () => {
    const src = buildZmbc(8, 256);
    const meta = buildMetaChunk([
      ["compression", "zstd"],
      ["compression_level", "19"],
      ["title", "Old"],
      ["title", "New"],
    ]);
    const file = new Uint8Array(src.length + meta.length);
    file.set(src, 0);
    file.set(meta, src.length);

    expect(await readMetaPairs(blobOf(file))).toEqual([
      ["compression", "zstd"],
      ["compression_level", "19"],
      ["title", "Old"],
      ["title", "New"],
    ]);
  });

  it("returns [] when the file carries no META chunk", async () => {
    expect(await readMetaPairs(blobOf(buildZmbc(4, 128)))).toEqual([]);
  });

  it("returns [] rather than throwing on input it cannot parse", async () => {
    expect(await readMetaPairs(blobOf(new TextEncoder().encode("not a .zmbc")))).toEqual([]);
    expect(await readMetaPairs(blobOf(new Uint8Array(0)))).toEqual([]);
  });

  it("reads back exactly what withMetaChunk wrote", async () => {
    const stamped = await withMetaChunk(blobOf(buildZmbc(8, 256)), [
      ["title", "Demo"],
      ["compression_level", "19"],
    ]);
    expect(await readMetaPairs(stamped)).toEqual([
      ["title", "Demo"],
      ["compression_level", "19"],
    ]);
  });
});

describe("withMetaChunk", () => {
  it("appends a META chunk right after the last GOP when none exists", async () => {
    const gopSize = 4096;
    const file = blobOf(buildZmbc(60, gopSize));
    const stamped = await withMetaChunk(file, [["title", "Demo"]]);

    const src = await bytesOf(file);
    const out = await bytesOf(stamped);

    const stats = parseGopStats(src, src.length)!;
    const streamEnd = stats.gops.at(-1)!.offset + stats.gops.at(-1)!.chunkSize;

    // GOP region byte-identical, META chunk sits exactly at the stream end.
    expect(out.length).toBe(streamEnd + CHUNK_HEADER_SIZE + "title=Demo".length);
    expect(out.subarray(0, streamEnd)).toEqual(src.subarray(0, streamEnd));
    expect(String.fromCharCode(out[streamEnd], out[streamEnd + 1], out[streamEnd + 2], out[streamEnd + 3])).toBe("META");
    const dv = new DataView(out.buffer, out.byteOffset + streamEnd, CHUNK_HEADER_SIZE);
    expect(dv.getUint32(4, true)).toBe("title=Demo".length);
    expect(dv.getUint32(8, true)).toBe(crc32c(out.subarray(streamEnd + 12)));
    expect(new TextDecoder().decode(out.subarray(streamEnd + 12))).toBe("title=Demo");

    // The stamped file still parses (stream end unchanged, one META chunk).
    expect(parseGopStats(out, out.length)).not.toBeNull();
    expect(findMeta(out)).toBe(streamEnd);
  });

  it("merges over an existing META chunk: replaces given keys, preserves unknown ones", async () => {
    const gopSize = 4096;
    const src = buildZmbc(60, gopSize);
    // A farm-stamped file: provenance + capture_date the form doesn't carry.
    const oldMeta = buildMetaChunk([
      ["title", "Old Title"],
      ["author", "Farm Author"],
      ["capture_date", "2026-08-01T00:00:00Z"],
    ]);
    const withOld = new Uint8Array(src.length + oldMeta.length);
    withOld.set(src, 0);
    withOld.set(oldMeta, src.length);

    const stamped = await withMetaChunk(blobOf(withOld), [
      ["title", "New Title"],
      ["ranked", "3"],
    ]);
    const out = await bytesOf(stamped);

    const stats = parseGopStats(src, src.length)!;
    const streamEnd = stats.gops.at(-1)!.offset + stats.gops.at(-1)!.chunkSize;

    expect(findMeta(out)).toBe(streamEnd); // still exactly one META chunk
    expect(out.length).toBe(
      streamEnd + CHUNK_HEADER_SIZE + "author=Farm Author\0capture_date=2026-08-01T00:00:00Z\0title=New Title\0ranked=3".length,
    );
    expect(new TextDecoder().decode(out.subarray(streamEnd + 12))).toBe(
      "author=Farm Author\0capture_date=2026-08-01T00:00:00Z\0title=New Title\0ranked=3",
    );
  });

  it("passes through empty entries without touching the blob", async () => {
    const file = blobOf(buildZmbc(10, 100));
    expect(await withMetaChunk(file, [])).toBe(file);
  });

  it("warns and passes through for unparseable input", async () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    const file = blobOf(new TextEncoder().encode("this is not a .zmbc at all"));
    expect(await withMetaChunk(file, [["title", "X"]])).toBe(file);
    expect(warn).toHaveBeenCalled();
    warn.mockRestore();
  });

  it("warns and passes through when the file has no GOP stream", async () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    // Valid header (version 1) + empty at-start ZIDX (entry_count = 0) —
    // parseGopStats succeeds with zero GOPs, so nothing anchors the stream end.
    const zidxLen = 4;
    const buf = new Uint8Array(44 + 12 + zidxLen);
    buf.set([0x5a, 0x4d, 0x42, 0x43], 0);
    new DataView(buf.buffer).setUint32(4, 32, true);
    new DataView(buf.buffer).setUint16(12, 1, true); // version = 1
    buf.set([0x5a, 0x49, 0x44, 0x58], 44); // "ZIDX"
    new DataView(buf.buffer).setUint32(48, zidxLen, true);
    const file = blobOf(buf);
    expect(await withMetaChunk(file, [["title", "X"]])).toBe(file);
    expect(warn).toHaveBeenCalled();
    warn.mockRestore();
  });
});
