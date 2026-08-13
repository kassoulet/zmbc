/**
 * meta-stamping for the upload portal: write the `"META"` chunk into an
 * existing `.zmbc` Blob without materialising the file in JS memory.
 *
 * ## Wire layout (FORMAT.md / zmbc-core `chunk.rs`, `metadata.rs`)
 *
 * Every chunk is a 12-byte envelope `[4B fourcc][u32 LE length][u32 LE
 * CRC-32C]` followed by `length` content bytes — no padding. The `"META"`
 * chunk content is a flat UTF-8 string of null-separated `name=value` pairs
 * with **no trailing null** and **no padding**.
 *
 * Since §E.7 moved the ZIDX index to the START of the file, readers derive
 * the GOP stream end as `ZIDX end + Σ entry sizes`; the canonical encoder
 * layout therefore **appends the META chunk after the last GOP**. Writing
 * it there never shifts a GOP, and the wasm decoder finds it by walking the
 * trailing chunks (decoder `parse_metadata_json`). Because the META chunk is
 * canonical only at the tail, the existing-chunk scan reads `[stream end,
 * file.size)` and nothing else — no production path currently writes a META
 * chunk before the GOPs (the `thumbnail_frame` layout in `seekable.rs` is a
 * test helper), so a leading META would go undetected and shadow the new one.
 *
 * Re-stamping a file that already carries a META chunk **merges** over it,
 * preserving keys it doesn't provide — matching the CLI's `tags set`
 * semantics, so the farm's provenance fields (e.g. `capture_date`) survive a
 * portal re-upload. The farm additionally stamps `capture_date` (encode
 * provenance); the portal leaves that to the farm and preserves it via merge.
 *
 * ## Memory model
 *
 * All reads are bounded (an 8 MiB head for the header + complete at-start
 * ZIDX, a 1 MiB tail scan for an existing META chunk) and all assembly is
 * lazy `Blob.slice` composition — a multi-gigabyte `.zmbc` is never loaded
 * into an `ArrayBuffer`, preserving the upload page's streaming guarantee.
 */
import { crc32c } from "./decoder";
import { parseGopStats } from "./gop-stats";

/** A `name=value` metadata pair (order is preserved, as in the encoder). */
export type MetaPair = [key: string, value: string];

/** Head bytes read to locate the GOP stream end: header + complete §E.7
 *  at-start ZIDX (5 bytes per entry; 8 MiB covers > 1.6 M GOPs). */
const HEAD_BYTES = 8 * 1024 * 1024;
/** Cap on the trailing byte span scanned for an existing META chunk. */
const TAIL_BYTES = 1 * 1024 * 1024;
/** Chunk envelope size: fourcc + u32 LE length + u32 LE CRC-32C. */
const CHUNK_HEADER_SIZE = 12;

/** Serialize `name=value` pairs into the META content format:
 *  null-separated pairs, insertion order preserved, no trailing null.
 *  Null bytes would corrupt the null-separated pair list, so they are
 *  stripped from both keys and values (the Rust parser splits on `\0`). */
export function serializeMetaContent(pairs: MetaPair[]): Uint8Array<ArrayBuffer> {
  if (pairs.length === 0) return new Uint8Array(0);
  const clean = pairs
    .map(([k, v]) => `${k.replace(/\0/g, "")}=${v.replace(/\0/g, "")}`)
    .join("\0");
  return new TextEncoder().encode(clean);
}

/** Parse META content (null-separated `name=value`) back into pairs. */
function parseMetaContent(bytes: Uint8Array): MetaPair[] {
  const text = new TextDecoder().decode(bytes);
  if (text === "") return [];
  const pairs: MetaPair[] = [];
  for (const pair of text.split("\0")) {
    if (pair === "") continue;
    const eq = pair.indexOf("=");
    pairs.push(eq === -1 ? [pair, ""] : [pair.slice(0, eq), pair.slice(eq + 1)]);
  }
  return pairs;
}

/** Merge `next` over `prev` by key, preserving order and unknown keys —
 *  matches the CLI's `tags set` semantics (no data loss on re-stamp). */
function mergeMeta(prev: MetaPair[], next: MetaPair[]): MetaPair[] {
  if (prev.length === 0) return next;
  const seen = new Set(next.map(([k]) => k));
  return [...prev.filter(([k]) => !seen.has(k)), ...next];
}

/** Build a complete `"META"` chunk: 12-byte envelope + content. */
export function buildMetaChunk(pairs: MetaPair[]): Uint8Array<ArrayBuffer> {
  const content = serializeMetaContent(pairs);
  const out = new Uint8Array(CHUNK_HEADER_SIZE + content.length);
  out.set([0x4d, 0x45, 0x54, 0x41], 0); // "META"
  const dv = new DataView(out.buffer);
  dv.setUint32(4, content.length, true);
  dv.setUint32(8, crc32c(content), true);
  out.set(content, CHUNK_HEADER_SIZE);
  return out;
}

/**
 * Map an upload/catalog metadata payload to the META keys the farm's
 * `_stamp_zmbc_meta_chunk` / `tags set` write (snake_case), so browser- and
 * CLI-produced files carry the same keys. Only non-empty values are emitted;
 * array values (groups/platforms) contribute their first element; numbers are
 * stringified.
 */
export function metaEntriesFromPayload(payload: Record<string, unknown>): MetaPair[] {
  const first = (v: unknown): string | null => {
    if (v === undefined || v === null) return null;
    const s = typeof v === "string" ? v : Array.isArray(v) ? (v[0] ?? "") : String(v);
    const t = s.trim();
    return t === "" ? null : t;
  };
  const out: MetaPair[] = [];
  const add = (key: string, v: unknown): void => {
    const s = first(v);
    if (s !== null) out.push([key, s]);
  };
  add("title", payload.title);
  add("author", Array.isArray(payload.groups) ? payload.groups[0] : payload.group);
  add("type", payload.type);
  add("platform", Array.isArray(payload.platforms) ? payload.platforms[0] : payload.platform);
  add("pouet_id", payload.pouet_id);
  add("release_date", payload.releaseDate);
  add("release_party", payload.releaseParty);
  add("compo", payload.compo);
  add("ranked", payload.ranked);
  add("rank_status", payload.rankStatus);
  add("popularity", payload.popularity);
  return out;
}

/**
 * Return `file` with its trailing `"META"` chunk written (merged over an
 * existing one, appended otherwise). Returns the original blob unchanged
 * when `entries` is empty, the file cannot be parsed, or no GOP stream end
 * can be derived — and warns on the unparseable paths so uploads don't go
 * tag-less silently.
 */
export async function withMetaChunk(file: Blob, entries: MetaPair[]): Promise<Blob> {
  if (entries.length === 0) return file;
  if (file.size < 44 + CHUNK_HEADER_SIZE) {
    // Can't hold a header + a chunk; upload unchanged, sidecar still carries meta.
    console.warn("[meta-stamp] file too small to stamp a META chunk", file.size);
    return file;
  }

  // 1. Locate the GOP stream end from the at-start ZIDX (head only).
  const headLen = Math.min(file.size, HEAD_BYTES);
  const head = new Uint8Array(await file.slice(0, headLen).arrayBuffer());
  const stats = parseGopStats(head, file.size);
  const last = stats?.gops.at(-1);
  if (!stats || !last) {
    console.warn("[meta-stamp] cannot parse GOP stream; META chunk not stamped");
    return file;
  }
  const streamEnd = last.offset + last.chunkSize;
  if (streamEnd <= 44 || streamEnd > file.size) {
    console.warn("[meta-stamp] implausible stream end; META chunk not stamped", streamEnd);
    return file;
  }

  // 2. Existing META chunk? Canonical layout puts it last, so [streamEnd,
  //    file.size) is exactly one META chunk when present.
  let existingStart: number | null = null;
  let existingContent: Uint8Array | null = null;
  const tailLen = file.size - streamEnd;
  if (tailLen > 0 && tailLen <= TAIL_BYTES) {
    const tail = new Uint8Array(await file.slice(streamEnd, file.size).arrayBuffer());
    if (
      tail.length >= CHUNK_HEADER_SIZE &&
      tail[0] === 0x4d && tail[1] === 0x45 && tail[2] === 0x54 && tail[3] === 0x41
    ) {
      const len = new DataView(tail.buffer, tail.byteOffset, tail.byteLength).getUint32(4, true);
      if (CHUNK_HEADER_SIZE + len === tail.length) {
        existingStart = streamEnd;
        existingContent = tail.subarray(CHUNK_HEADER_SIZE);
      }
    }
  }

  // 3. Lazy blob composition: never materialise the video bytes. When an
  //    existing META chunk is present, merge the new entries over it so
  //    keys the form doesn't carry (e.g. the farm's `capture_date`) survive.
  if (existingStart !== null && existingContent !== null) {
    const existing = parseMetaContent(existingContent);
    return new Blob([file.slice(0, existingStart), buildMetaChunk(mergeMeta(existing, entries))]);
  }
  return new Blob([file, buildMetaChunk(entries)]);
}
