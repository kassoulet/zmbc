// POST /api/upload-complete — validate the uploaded video + write the catalog row.
//
// `.zmbc` uploads are validated (header + ZIDX + CRC) and catalogued. An AV1
// `.mkv` rendition is validated with a bounded Matroska walk and catalogued
// too (`completeAv1Upload`): whatever a user uploads and we accept, they can
// watch and find in browse. A thumbgrid and poster the browser rendered while
// encoding are PUT beside the video, so its card has a thumbnail; an upload
// that arrives without one is catalogued regardless, and its card shows no
// thumbnail until a grid is rendered for it.
//
// Called after the browser completes the direct-to-R2 presigned PUT. This is
// the security boundary between "bytes in a bucket" and "public catalog row".
//
// Security properties:
// - The caller cannot name an arbitrary key. The key
//   must match a `pending_uploads` grant issued to *this* user and not yet
//   consumed; ownership is never taken over on conflict (`owner_id` is left
//   untouched by the upsert and a conflicting owner is rejected outright).
// - The header and at-start ZIDX index are parsed with the real
//   FORMAT.md offsets (32-byte header content inside the 12-byte "ZMBC"
//   chunk; "ZIDX" chunk immediately after, u32 count + 5-byte entries), the
//   chunk CRC-32C fields are verified, and every count (gops, frames, dims)
//   comes from the file — never from the request body.
// - The client cannot set `featured` / `popularity` / `ranked` /
//   `rank_status` / `uploader` / arbitrary `thumbnail`; visibility is an
//   enum; catalog + meta are written in one `db.batch`.

import { Env, jsonResponse, nowSecs, durationMS, MAX_UPLOAD_BYTES, MAX_THUMBGRID_BYTES, MAX_POSTER_BYTES, MAX_REPORT_BYTES, posterKey, reportKey, sourceSuffix, generateShortId } from './utils';


import { authenticate, verifyCSRF } from './auth';
import { metadataError, readJsonObject } from './metadata';
import { MKV_SCAN_BYTES, checkAv1Matroska } from './matroska';
import { objectStore, trashKey, moveToTrash, listRetainedSources } from './s3';
import { SIDECARS } from './report';
import { audit } from './audit';

interface UploadCompleteRequest {
  key: string;
  title: string;
  description?: string;
  notes?: string;
  tags?: string[];
  groups?: string[];
  platforms?: string[];
  type_?: string;
  release_date?: string;
  release_party?: string;
  compo?: string;
  pouet_id?: number;
  thumbnail_gop?: number;
  thumbnail_keyframe?: number;
  visibility?: string;
  /** Browser-encoded AV1 renditions only: the keyframe (GOP) count the
   *  encoder produced. A display hint for the watch thumbgrid, clamped
   *  server-side; ignored for `.zmbc` (whose header carries the real count). */
  gop_count?: number;
  /** Replace this video's rendition instead of cataloguing a new video: the
   *  `catalog_meta.id` behind `#/watch?id=`. The uploaded object takes the
   *  video's place — its id, short id and owner are inherited — so a
   *  recompression may change the container (and therefore the object key)
   *  without changing the watch URL the video is published at. */
  replace_id?: string;
  /** The original capture this rendition was made from: file name, codecs,
   *  source size and bitrate. Client-reported provenance, sanitised here and
   *  never used as a catalog/identity field. */
  source?: unknown;
}

interface SourceInfo {
  name: string;
  video_codec: string;
  audio_codec: string | null;
  size_bytes: number;
  bitrate_kbps: number | null;
}

/** Sanitise the optional `source` block. A missing/invalid name or video
 *  codec means "no source info"; the columns stay NULL rather than storing
 *  a half-description. */
function parseSourceInfo(value: unknown): SourceInfo | null {
  if (!value || typeof value !== 'object') return null;
  const raw = value as Record<string, unknown>;
  const str = (v: unknown, max: number): string =>
    typeof v === 'string' ? v.trim().slice(0, max) : '';
  const name = str(raw.name, 255);
  const videoCodec = str(raw.video_codec, 32);
  if (!name || !videoCodec) return null;
  const audioCodec = str(raw.audio_codec, 32) || null;
  const size = Math.max(0, Math.min(Number.MAX_SAFE_INTEGER, Math.floor(Number(raw.size_bytes) || 0)));
  const bitrate = Number(raw.bitrate_kbps);
  return {
    name,
    video_codec: videoCodec,
    audio_codec: audioCodec,
    size_bytes: size,
    bitrate_kbps: Number.isFinite(bitrate) && bitrate >= 0 ? Math.min(1_000_000, Math.floor(bitrate)) : null,
  };
}

interface UploadCompleteResponse {
  key: string;
  validated: boolean;
  total_gops: number;
  frame_count: number;
  width: number;
  height: number;
  duration_ms: number;
  thumbnail: string;
}

/** An AV1 rendition's answer. Every accepted rendition is catalogued (a
 *  `catalog` / `catalog_meta` row, so it is listed in browse and watchable),
 *  with or without a thumbgrid; `catalogued` stays in the response for
 *  clients that predate that rule and is always `true`. */
export interface Av1CompleteResponse {
  key: string;
  validated: boolean;
  catalogued: boolean;
  container: 'matroska';
  video_codec: 'V_AV1';
  audio_codec: 'A_OPUS';
  width: number;
  height: number;
  duration_ms: number;
}

// ── Container parsing ────────────────────────────────────────────────
//
// Fourcc-chunked container (docs/FORMAT.md):
//   [12-byte chunk header: name(4) length(u32 LE) crc32c(u32 LE)][content]
// The first chunk is "ZMBC" (file magic) with a 32-byte header content;
// the second chunk is always "ZIDX" (the at-start index).

const HEADER_CONTENT_SIZE = 32;
const CHUNK_HEADER_SIZE = 12;
/** Largest single GOP block an index entry may declare. A GOP is
 *  fetched and buffered whole by every viewer, so one upload-sized entry
 *  would cost gigabytes in the tab. Real high-entropy captures reach
 *  ~134 MiB in a 255-frame GOP (hplus_003), hence 256 MiB, not 64. */
const MAX_GOP_BLOCK_BYTES = 256 * 1024 * 1024;
/** Bytes upload-complete reads: header chunk + a ZIDX of MAX_GOP_COUNT
 *  entries (u32 count + 5 B each). A larger index fails as 'truncated ZIDX',
 *  which MAX_GOP_COUNT would reject anyway. */
const HEAD_READ_BYTES = 2 * CHUNK_HEADER_SIZE + HEADER_CONTENT_SIZE + 4 + 5 * 65535;

interface ParsedFile {
  width: number;
  height: number;
  framerate_num: number;
  framerate_den: number;
  gop_count: number;
  frame_count: number;
  pixel_format: number;
  audio_codec: number;
  compression: number;
  flags: number;
  /** Body offset where GOP blocks start (after header + ZIDX chunks). */
  gops_start: number;
}

/** CRC-32C (Castagnoli, reflected, poly 0x1EDC6F41). Table-driven. */
const CRC32C_TABLE = (() => {
  const table = new Uint32Array(256);
  for (let n = 0; n < 256; n++) {
    let c = n;
    for (let k = 0; k < 8; k++) {
      c = c & 1 ? 0x82f63b78 ^ (c >>> 1) : c >>> 1;
    }
    table[n] = c >>> 0;
  }
  return table;
})();

function crc32c(bytes: Uint8Array): number {
  let crc = 0xffffffff;
  for (let i = 0; i < bytes.length; i++) {
    crc = CRC32C_TABLE[(crc ^ bytes[i]) & 0xff] ^ (crc >>> 8);
  }
  return (crc ^ 0xffffffff) >>> 0;
}

/**
 * Parse + validate the container start: "ZMBC" header chunk (CRC verified),
 * then the "ZIDX" chunk (CRC verified, entry count sane, size consistent).
 * Every value comes from the file.
 */
function parseZmbcStart(bytes: Uint8Array, fileSize: number): ParsedFile | string {
  if (bytes.length < CHUNK_HEADER_SIZE + HEADER_CONTENT_SIZE + CHUNK_HEADER_SIZE) {
    return 'file too short';
  }

  const dv = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const td = new TextDecoder();

  // ── "ZMBC" header chunk ────────────────────────────────────────────
  const magic = td.decode(bytes.slice(0, 4));
  if (magic !== 'ZMBC') return 'missing ZMBC magic';
  const headerLen = dv.getUint32(4, true);
  const headerCrc = dv.getUint32(8, true);
  if (headerLen !== HEADER_CONTENT_SIZE) return 'bad header chunk length';

  const headerContent = bytes.slice(CHUNK_HEADER_SIZE, CHUNK_HEADER_SIZE + headerLen);
  if (crc32c(headerContent) !== headerCrc) return 'header CRC mismatch';

  // Header content offsets (FORMAT.md field reference, content-relative):
  // 0x00 u16 version · 0x02 u16 width · 0x04 u16 height · 0x06 u8 pixel fmt
  // 0x07 u8 compression · 0x08 u8 audio codec · 0x09 u8 channels
  // 0x0A u8 bits/sample · 0x0B u32 audio rate · 0x0F u32 fps num
  // 0x13 u32 fps den · 0x17 u32 frame count · 0x1B u8 flags
  // 0x1C u8 PAR · 0x1D u24 gop count
  const version = dv.getUint16(CHUNK_HEADER_SIZE + 0x00, true);
  if (version !== 1) return 'unsupported version';

  const width = dv.getUint16(CHUNK_HEADER_SIZE + 0x02, true);
  const height = dv.getUint16(CHUNK_HEADER_SIZE + 0x04, true);
  const framerate_num = dv.getUint32(CHUNK_HEADER_SIZE + 0x0f, true);
  const framerate_den = dv.getUint32(CHUNK_HEADER_SIZE + 0x13, true);
  const frame_count = dv.getUint32(CHUNK_HEADER_SIZE + 0x17, true);
  const flags = dv.getUint8(CHUNK_HEADER_SIZE + 0x1b);
  const gop_count_u24 =
    dv.getUint8(CHUNK_HEADER_SIZE + 0x1d) |
    (dv.getUint8(CHUNK_HEADER_SIZE + 0x1e) << 8) |
    (dv.getUint8(CHUNK_HEADER_SIZE + 0x1f) << 16);

  if (width === 0 || height === 0) return 'invalid dimensions';
  if (framerate_den === 0 || framerate_num === 0) return 'invalid framerate';

  // ── "ZIDX" chunk (immediately after the header chunk) ──────────────
  const zidxOff = CHUNK_HEADER_SIZE + headerLen;
  const zidxName = td.decode(bytes.slice(zidxOff, zidxOff + 4));
  if (zidxName !== 'ZIDX') return 'missing ZIDX index';
  const zidxLen = dv.getUint32(zidxOff + 4, true);
  const zidxCrc = dv.getUint32(zidxOff + 8, true);

  if (zidxLen < 4) return 'bad ZIDX length';
  const zidxContent = bytes.slice(zidxOff + CHUNK_HEADER_SIZE, zidxOff + CHUNK_HEADER_SIZE + zidxLen);
  if (zidxContent.length !== zidxLen) return 'truncated ZIDX';
  if (crc32c(zidxContent) !== zidxCrc) return 'ZIDX CRC mismatch';

  const entryCount = dv.getUint32(zidxOff + CHUNK_HEADER_SIZE, true);
  // 5 bytes per entry (u32 keyframe_block_size + u8 frame_count), no sentinel.
  if (zidxLen !== 4 + entryCount * 5) return 'ZIDX entry count mismatch';
  if (gop_count_u24 !== 0 && entryCount !== gop_count_u24) return 'ZIDX/header GOP count mismatch';
  if (entryCount === 0) return 'empty index';

  // Sum of entry keyframe sizes must fit inside the remaining file — a cheap
  // whole-file consistency check that catches truncated/corrupt indices.
  let totalKeyframeBytes = 0;
  let indexFrameCount = 0;
  for (let i = 0; i < entryCount; i++) {
    const entryOff = zidxOff + CHUNK_HEADER_SIZE + 4 + i * 5;
    const blockSize = dv.getUint32(entryOff, true);
    if (blockSize > MAX_GOP_BLOCK_BYTES) return 'ZIDX entry exceeds max GOP block size';
    totalKeyframeBytes += blockSize;
    // Cross-check header frame_count against sum of per-GOP frame counts.
    const gopFrameCount = dv.getUint8(entryOff + 4);
    indexFrameCount += gopFrameCount;
  }
  // If header declares a non-zero frame_count, it must match the index sum.
  if (frame_count !== 0 && frame_count !== indexFrameCount) {
    return 'header frame_count does not match ZIDX sum';
  }
  // Against the whole object (`bytes` is only its head).
  const gopsAvailable = fileSize - (zidxOff + CHUNK_HEADER_SIZE + zidxLen);
  if (totalKeyframeBytes > gopsAvailable) return 'ZIDX sizes exceed file';

  return {
    width,
    height,
    framerate_num,
    framerate_den,
    gop_count: entryCount,
    // Header frame count: 0 = unknown; then cross-check against the index.
    frame_count: frame_count || indexFrameCount,
    pixel_format: dv.getUint8(CHUNK_HEADER_SIZE + 0x06),
    audio_codec: dv.getUint8(CHUNK_HEADER_SIZE + 0x08),
    compression: dv.getUint8(CHUNK_HEADER_SIZE + 0x07),
    flags,
    gops_start: zidxOff + CHUNK_HEADER_SIZE + zidxLen,
  };
}

const MAX_GOP_COUNT = 65535;
const VISIBILITIES = new Set(['public', 'unlisted', 'private']);

function jsonStr(v: unknown, fallback = '[]'): string {
  if (!Array.isArray(v)) return fallback;
  return JSON.stringify(v.map(x => String(x)));
}

/** Stable `#/watch?id=` key: `<title-slug>-<4 hex>`, FNV-1a 32 over the
 *  object key. Same algorithm as the operator catalog tooling's `make_media_id()` and the
 *  player's `titleSlug()`, so every writer assigns the same id. */
export function makeMediaId(title: string, key: string): string {
  const slug = title.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-+|-+$/g, '')
    .slice(0, 48).replace(/-+$/g, '') || 'video';
  let h = 0x811c9dc5;
  for (const b of new TextEncoder().encode(key)) h = Math.imul(h ^ b, 0x01000193) >>> 0;
  return `${slug}-${(h & 0xffff).toString(16).padStart(4, '0')}`;
}

/** Browser + edge TTL for published media (the edge honours it via the
 *  Cache Rule in scripts/cf-media-cache-rule.sh). NOT `immutable`:
 *  the operator tooling's recompress rewrites a key in place and purges the edge, so
 *  one day bounds how long a browser may still hold Range responses of the
 *  old bytes (per-GOP CRC-32C catches a mix), while replays stay free. */
export { MEDIA_CACHE_CONTROL } from './utils';

/** `catalog_meta` upsert, shared by the `.zmbc` and AV1 paths. */
const META_UPSERT_SQL = `
    INSERT INTO catalog_meta
        (object_key, title, description, notes, tags, groups, pouet_id,
         platforms, type, release_date, release_party, compo,
         visibility, uploader, thumbnail_gop, thumbnail_keyframe, thumbnail, catalog_version, id)
     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, 1, ?18)
     ON CONFLICT(object_key) DO UPDATE SET
         id = COALESCE(catalog_meta.id, excluded.id),
         title = excluded.title,
         description = excluded.description,
         -- operator-written notes survive a re-upload that carries none
         notes = COALESCE(NULLIF(excluded.notes, ''), catalog_meta.notes),
         tags = excluded.tags,
         groups = excluded.groups,
         pouet_id = excluded.pouet_id,
         platforms = excluded.platforms,
         type = excluded.type,
         release_date = excluded.release_date,
         release_party = excluded.release_party,
         compo = excluded.compo,
         visibility = excluded.visibility,
         uploader = excluded.uploader,
         thumbnail_gop = excluded.thumbnail_gop,
         thumbnail_keyframe = excluded.thumbnail_keyframe,
         thumbnail = excluded.thumbnail,
         catalog_version = catalog_version + 1`;

/** Bind values for `META_UPSERT_SQL`. Server-owned fields (`visibility`,
 *  `uploader`, `thumbnail`) are passed in, never read off the request, and
 *  `id` is the video's stable key — inherited when this upload replaces a
 *  rendition, derived from the object key otherwise. */
function metaBindValues(
  key: string,
  body: UploadCompleteRequest,
  uploader: string,
  visibility: string,
  thumbnail: string,
  id: string,
): (string | number)[] {
  return [
    key,
    body.title,
    String(body.description || ''),
    String(body.notes || ''),
    jsonStr(body.tags),
    jsonStr(body.groups),
    body.pouet_id ? String(body.pouet_id) : '',
    jsonStr(body.platforms),
    String(body.type_ || ''),
    String(body.release_date || ''),
    String(body.release_party || ''),
    String(body.compo || ''),
    visibility,
    uploader,
    body.thumbnail_gop !== undefined ? String(Math.max(0, Math.floor(Number(body.thumbnail_gop) || 0))) : '0',
    body.thumbnail_keyframe !== undefined ? String(Math.max(0, Math.floor(Number(body.thumbnail_keyframe) || 0))) : '0',
    thumbnail,
    id,
  ];
}

/**
 * The catalog writes for one rendition: retire the replaced rows, then upsert
 * the new one.
 *
 * The deletes go first, in the same `db.batch`, because `catalog.short_id` is
 * unique: a replacement inherits its video's short id, so inserting first
 * would collide with the row it is replacing.
 */
function catalogBatch(
  db: Env['ZMBC_D1'],
  replacement: Replacement | null,
  newKey: string,
  catalogSql: string,
  catalogBind: (string | number | null)[],
): D1PreparedStatement[] {
  const retire = replacement && replacement.oldKey !== newKey
    ? [
        db.prepare('DELETE FROM catalog_meta WHERE object_key = ?1').bind(replacement.oldKey),
        db.prepare('DELETE FROM catalog WHERE object_key = ?1').bind(replacement.oldKey),
      ]
    : [];
  return [...retire, db.prepare(catalogSql).bind(...catalogBind)];
}

/** A rendition replacement in flight: the video this upload takes the place
 *  of. Its id and short id are what the watch URL is built from, so they must
 *  survive a container change. */
interface Replacement {
  /** `catalog_meta.id` — the `#/watch?id=` key. */
  id: string;
  /** `catalog.short_id` — the `#/watch?v=` key. */
  shortId: string;
  /** The object key this upload retires. */
  oldKey: string;
  /** The video's owner. An admin replacing someone else's rendition must not
   *  make it theirs. */
  ownerId: string | null;
  /** The original uploader's display name, kept across a replacement. */
  uploader: string;
  /** The video's current visibility, kept when the request does not name one. */
  visibility: string | null;
}

/**
 * Resolve `replace_id` to the video it names, or refuse.
 *
 * The id is looked up through `catalog_meta` (the same column `?id=` reads),
 * and only its owner or an admin may replace it: publishing a rendition is a
 * different act from taking over somebody else's video. A missing video is a
 * 404 rather than a silent second copy — the caller asked to replace one.
 */
async function resolveReplacement(
  env: Env,
  body: UploadCompleteRequest,
  userId: string,
  isAdmin: boolean,
): Promise<Replacement | Response | null> {
  if (body.replace_id === undefined || body.replace_id === null) return null;
  const id = typeof body.replace_id === 'string' ? body.replace_id.trim() : '';
  if (!id || id.length > 200) {
    return jsonResponse(400, { error: 'invalid replace_id' });
  }

  const row = await env.ZMBC_D1
    .prepare(
      `SELECT c.object_key, c.owner_id, c.short_id, m.uploader, m.visibility
         FROM catalog c JOIN catalog_meta m ON m.object_key = c.object_key
        WHERE m.id = ?1`
    )
    .bind(id)
    .first<{
      object_key: string;
      owner_id: string | null;
      short_id: string | null;
      uploader: string | null;
      visibility: string | null;
    }>();
  if (!row) return jsonResponse(404, { error: 'video to replace not found' });
  if (!isAdmin && row.owner_id !== userId) {
    return jsonResponse(403, { error: 'video belongs to another user' });
  }

  return {
    id,
    shortId: row.short_id || (await generateShortId(env)),
    oldKey: row.object_key,
    ownerId: row.owner_id,
    uploader: row.uploader || '',
    visibility: row.visibility,
  };
}

/**
 * Retire the replaced rendition's objects: the video, its thumbgrids and its
 * encoding report move to `trash/` (the same retention an admin delete uses)
 * rather than being destroyed — a mistaken replacement should stay
 * recoverable, and the sidecars document bytes that no longer exist.
 *
 * The catalog rows are already gone by now (they are deleted in the same
 * batch that inserts the new key, because `short_id` is unique). Object moves
 * are best-effort: the new rendition is catalogued and playable, which a
 * failed trash copy must not undo.
 */
async function retireObjects(env: Env, replacement: Replacement, newKey: string): Promise<void> {
  if (replacement.oldKey === newKey) return;
  const bucket = objectStore(env);
  const prefix = env.R2_PREFIX || 'lowres-stream/';
  const stem = replacement.oldKey.replace(/\.(zmbc|mkv)$/, '');
  // A retained source leaves with the rendition it was kept for; a listing
  // finds however many parts that upload stored.
  let sources: string[] = [];
  try {
    sources = await listRetainedSources(bucket, stem);
  } catch (e) {
    console.error('[upload-complete] could not list the replaced sources', replacement.oldKey, e);
  }
  for (const key of [replacement.oldKey, ...SIDECARS.map((s) => stem + s), ...sources]) {
    try {
      await moveToTrash(env, bucket, key, trashKey(key, prefix));
    } catch (e) {
      console.error('[upload-complete] could not trash the replaced object', key, e);
    }
  }
}

/**
 * Check the client-written encoding report (`<stem>.report.json`) the upload
 * PUT beside the video.
 *
 * Nothing is published here: the report is written straight to its final key
 * and is never read back for catalog fields. It is size-capped all the same,
 * and an oversized one is deleted so a rejected report does not linger on the
 * public bucket. Best-effort by design: an absent report leaves the video
 * catalogued without one.
 */
async function checkEncodingReport(
  bucket: ReturnType<typeof objectStore>,
  key: string
): Promise<void> {
  try {
    const report = await bucket.head(key);
    if (report && report.size > MAX_REPORT_BYTES) await bucket.delete(key);
  } catch (e) {
    console.error('[upload-complete] encoding report check failed:', e);
  }
}

/**
 * Confirm the object at `key` is still the one that was validated, and return
 * its etag.
 *
 * The PUT lands at its final key, so there is no copy and no conditional copy
 * to pin it: a second PUT during the validation would leave the catalog row
 * describing bytes that are no longer there. Re-reading the metadata catches
 * that and asks the uploader to send it again, which is the guarantee the
 * staging copy's `x-amz-copy-source-if-match` used to provide.
 */
async function stillMatches(
  bucket: ReturnType<typeof objectStore>,
  key: string,
  etag: string
): Promise<{ httpEtag: string } | null> {
  const current = await bucket.head(key);
  if (!current || current.etag !== etag) return null;
  return { httpEtag: current.httpEtag };
}

/**
 * What deferred work needs from the request's ExecutionContext: `waitUntil`
 * and nothing else. Structural on purpose — the global `ExecutionContext`
 * name collides with the copy Hono's types resolve (a different
 * `workers-types` version), and a test double only has to provide this.
 */
export interface DeferContext {
  waitUntil(promise: Promise<unknown>): void;
}

/**
 * The source captures the uploader kept beside `stem`.
 *
 * Each one is PUT straight at its final key (`<stem>-source.avi`, or one
 * `-source-<part>.avi` per part of a joined capture), so there is nothing to
 * copy or publish here: a listing finds however many parts arrived, for the
 * audit trail. Keys are checked against the source pattern, so a listing can
 * never pick up an object that is not a retained capture.
 */
async function retainedSourceKeys(
  bucket: ReturnType<typeof objectStore>,
  stem: string,
  key: string
): Promise<string[]> {
  try {
    return await listRetainedSources(bucket, stem);
  } catch (e) {
    console.error('[upload-complete] could not list the retained sources', key, e);
    return [];
  }
}

/**
 * Run best-effort work after the response when the runtime allows it.
 *
 * `upload-complete` no longer moves any object: every upload is PUT straight
 * at its final key by the browser (`presign.ts`), so what is validated here is
 * already what will be served. The only deferred work left is retiring the
 * rendition a replacement superseded. Without an ExecutionContext (tests) it
 * simply runs inline.
 */
async function defer(ctx: DeferContext | undefined, work: Promise<unknown>): Promise<void> {
  if (ctx) {
    ctx.waitUntil(work);
    return;
  }
  await work;
}

/**
 * Finish an AV1 `.mkv` rendition upload: check it where the browser PUT it,
 * consume its grant, and catalogue it.
 *
 * The in-pass thumbgrid the browser captured while encoding is PUT beside the
 * rendition and becomes the card's thumbnail. A `.mkv` that arrives without
 * one is catalogued all the same: it shows no thumbnail until a grid is
 * rendered for it, rather than staying out of the library. `gop_count` is a
 * display hint from the client, clamped — `frame_count` is left 0 (WebCodecs
 * never reports it) and the browser's encode fixes the GOP size client-side.
 */
async function completeAv1Upload(
  env: Env,
  body: UploadCompleteRequest,
  userId: string,
  uploader: string,
  prefix: string,
  replacement: Replacement | null,
  ctx: DeferContext | undefined
): Promise<Response> {
  const db = env.ZMBC_D1;
  const bucket = objectStore(env);
  const key = body.key;

  // Grid/poster beside the `.mkv` (absent for a plain `.mkv`, which is
  // catalogued without a thumbnail). The browser PUTs each of these at its
  // final key, so nothing below copies an object.
  const finalGrid = `${key.replace(/\.mkv$/, '')}-thumbgrid.avif`;
  const finalPoster = posterKey(key);
  const finalReport = reportKey(key);

  // A refused upload is deleted at its final keys, never left serving.
  const reject = async (status: number, payload: unknown): Promise<Response> => {
    await Promise.allSettled([
      bucket.delete(key),
      bucket.delete(finalGrid),
      bucket.delete(finalPoster),
      bucket.delete(finalReport),
    ]);
    return jsonResponse(status, payload);
  };

  // Head only: `Info`/`Tracks` precede the first `Cluster`, so the first
  // `MKV_SCAN_BYTES` decide the question and `object.size` still reports the
  // full object's size. A rendition is far too large to buffer.
  const object = await bucket.get(key, { range: { offset: 0, length: MKV_SCAN_BYTES } });
  if (!object) {
    return jsonResponse(404, { error: 'object not found' });
  }
  if (object.size > MAX_UPLOAD_BYTES) {
    return reject(413, { error: 'object too large', max: MAX_UPLOAD_BYTES });
  }

  const bytes = new Uint8Array(await object.arrayBuffer());
  const checked = checkAv1Matroska(bytes, object.size);
  if (typeof checked === 'string') {
    return reject(422, { error: 'invalid .mkv', reason: checked });
  }

  // Ownership / duplicate guard — a re-upload of a catalogued rendition hits
  // the same rules as .zmbc.
  const existing = await db
    .prepare('SELECT owner_id FROM catalog WHERE object_key = ?1')
    .bind(key)
    .first<{ owner_id: string | null }>();
  if (existing && existing.owner_id !== null && existing.owner_id !== userId) {
    return jsonResponse(403, { error: 'video belongs to another user' });
  }
  const duplicate = await db
    .prepare(
      "SELECT object_key FROM catalog WHERE owner_id = ?1 AND etag = ?2 AND status = 'done' AND object_key != ?3"
    )
    .bind(userId, object.httpEtag, key)
    .first<{ object_key: string }>();
  if (duplicate) {
    return reject(409, { error: 'already uploaded', key: duplicate.object_key });
  }

  // The PUT landed here, so what the check read is what will be served — there
  // is nothing to publish. `stillMatches` re-reads the metadata so a re-PUT
  // during the check is refused rather than catalogued.
  const published = await stillMatches(bucket, key, object.etag);
  if (!published) {
    return reject(409, { error: 'upload changed during validation — upload again' });
  }

  // The sidecars are already at their final keys; only their size caps still
  // apply, and an oversized one is deleted rather than left on the bucket.
  const grid = await bucket.head(finalGrid);
  let thumbnail = '';
  if (grid) {
    if (grid.size <= MAX_THUMBGRID_BYTES) thumbnail = finalGrid;
    else await bucket.delete(finalGrid);
  }
  const poster = await bucket.head(finalPoster);
  if (poster && poster.size > MAX_POSTER_BYTES) await bucket.delete(finalPoster);
  await checkEncodingReport(bucket, finalReport);
  // The captures the uploader kept are already at their final keys
  // (`-source.avi`, one per part); a listing names them for the audit trail.
  const sourceKeys = await retainedSourceKeys(bucket, key.replace(/\.mkv$/, ''), key);

  const visibility =
    body.visibility && VISIBILITIES.has(body.visibility)
      ? body.visibility
      : replacement?.visibility || 'public';
  const gopCount = Math.max(
    0,
    Math.min(MAX_GOP_COUNT, Math.floor(Number(body.gop_count) || 0))
  );
  const shortId = replacement?.shortId ?? (await generateShortId(env));
  const now = nowSecs();
  const source = parseSourceInfo(body.source);

  const catalogSql = `
    INSERT INTO catalog
        (object_key, status, size, etag, last_modified, first_seen,
         frame_count, gop_count, moderated, created_at, updated_at, catalog_version, owner_id, short_id, media_type,
         source_name, source_video_codec, source_audio_codec, source_size, source_bitrate_kbps,
         width, height, duration_ms)
     VALUES (?1, 'done', ?2, ?3, ?4, ?4, ?5, ?6, 0, ?7, ?7, 1, ?8, ?9, 'av1_mkv',
             ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)
     ON CONFLICT(object_key) DO UPDATE SET
         status = 'done', size = excluded.size, etag = excluded.etag,
         last_modified = excluded.last_modified,
         frame_count = excluded.frame_count, gop_count = excluded.gop_count,
         source_name = COALESCE(excluded.source_name, source_name),
         source_video_codec = COALESCE(excluded.source_video_codec, source_video_codec),
         source_audio_codec = COALESCE(excluded.source_audio_codec, source_audio_codec),
         source_size = COALESCE(excluded.source_size, source_size),
         source_bitrate_kbps = COALESCE(excluded.source_bitrate_kbps, source_bitrate_kbps),
         width = excluded.width, height = excluded.height, duration_ms = excluded.duration_ms,
         moderated = 0, updated_at = excluded.updated_at,
         catalog_version = catalog_version + 1`;
  const catalogBind = [
    key,
    object.size,
    published?.httpEtag || '',
    new Date().toISOString(),
    0,
    gopCount,
    now,
    replacement?.ownerId ?? userId,
    shortId,
    source?.name ?? null,
    source?.video_codec ?? null,
    source?.audio_codec ?? null,
    source?.size_bytes ?? null,
    source?.bitrate_kbps ?? null,
    checked.width,
    checked.height,
    checked.durationMs,
  ];

  try {
    await db.batch([
      ...catalogBatch(db, replacement, key, catalogSql, catalogBind),
      db.prepare(META_UPSERT_SQL).bind(
        ...metaBindValues(key, body, uploader, visibility, thumbnail, replacement?.id ?? makeMediaId(body.title, key))
      ),
      db.prepare('UPDATE pending_uploads SET consumed = 1 WHERE key = ?1').bind(key),
    ]);
  } catch (e) {
    console.error('upload-complete AV1 catalog write failed', key, e);
    // Nothing is left at a reachable key without a catalog row: the upload is
    // dropped and the uploader presigns again.
    await Promise.allSettled([
      bucket.delete(key),
      bucket.delete(finalGrid),
      bucket.delete(finalPoster),
      bucket.delete(finalReport),
    ]);
    return jsonResponse(500, { error: 'catalog write failed' });
  }
  await audit(env, {
    action: 'video.upload',
    actorId: userId,
    objectKey: key,
    detail: {
      media_type: 'av1_mkv',
      size: object.size,
      gop_count: gopCount,
      ...(sourceKeys.length ? { sources: sourceKeys } : {}),
      ...(replacement ? { replaced: replacement.oldKey } : {}),
    },
  });
  if (replacement) await defer(ctx, retireObjects(env, replacement, key));

  const response: Av1CompleteResponse = {
    key,
    validated: true,
    catalogued: true,
    container: 'matroska',
    video_codec: 'V_AV1',
    audio_codec: 'A_OPUS',
    width: checked.width,
    height: checked.height,
    duration_ms: checked.durationMs,
  };
  return jsonResponse(200, response);
}

export async function uploadComplete(
  req: Request,
  env: Env,
  ctx?: DeferContext
): Promise<Response> {
  // ── Auth first (never parse the body before auth) ──────────────────
  const payload = await authenticate(env, req);
  if (!payload) {
    return jsonResponse(401, { error: 'invalid or expired token' });
  }
  const userId = payload.sub;

  // Origin check.
  try {
    verifyCSRF(env, req);
  } catch {
    return jsonResponse(403, { error: 'origin verification failed' });
  }

  const parsedBody = await readJsonObject<UploadCompleteRequest>(req);
  if (parsedBody instanceof Response) return parsedBody;
  const body = parsedBody;

  if (!body.key || typeof body.key !== 'string' || !body.title || typeof body.title !== 'string') {
    return jsonResponse(400, { error: 'key and title are required' });
  }
  const metaProblem = metadataError(body as unknown as Record<string, unknown>);
  if (metaProblem) {
    return jsonResponse(400, { error: metaProblem });
  }

  // ── The key must be this user's unconsumed pending grant ───────────
  const prefix = env.R2_PREFIX || 'lowres-stream/';
  const expectedPrefix = `${prefix}u/${userId}/`;
  const isAv1 = body.key.endsWith('.mkv');
  if (!body.key.startsWith(expectedPrefix) || !(body.key.endsWith('.zmbc') || isAv1)) {
    return jsonResponse(403, { error: 'key not granted to this user' });
  }
  if (body.key.includes('..') || body.key.includes('//')) {
    return jsonResponse(403, { error: 'key not granted to this user' });
  }

  const db = env.ZMBC_D1;
  const bucket = objectStore(env);

  // A moderated (deleted) key must never be re-catalogued.
  const tombstoned = await db
    .prepare('SELECT 1 FROM moderation_tombstones WHERE object_key = ?1')
    .bind(body.key)
    .first();
  if (tombstoned) {
    return jsonResponse(403, { error: 'this video was removed by moderation' });
  }

  const pending = await db
    .prepare('SELECT user_id, expires_at, consumed FROM pending_uploads WHERE key = ?1')
    .bind(body.key)
    .first<{ user_id: string; expires_at: number; consumed: number }>();

  if (!pending || pending.user_id !== userId || pending.consumed) {
    return jsonResponse(403, { error: 'no pending upload for this key' });
  }
  if (pending.expires_at <= nowSecs()) {
    return jsonResponse(410, { error: 'upload grant expired' });
  }

  // Replacing a rendition keeps the video it belongs to: same id, same short
  // id, same owner, same attribution. Resolved before either path writes a
  // row, so a bad `replace_id` fails before anything is written.
  const replacement = await resolveReplacement(env, body, userId, payload.isAdmin === true);
  if (replacement instanceof Response) return replacement;

  // Derive a display uploader from the token's own identity — never accept
  // it from the request (used by both the AV1 and `.zmbc` catalog writes).
  // A replacement keeps the original attribution, even when an admin ran it.
  const uploader = replacement?.uploader || payload.name || payload.email || '';

  // An AV1 `.mkv` rendition: checked where it was PUT, and catalogued. Its
  // card's thumbnail is the in-pass grid when the browser sent one.
  if (isAv1) {
    return completeAv1Upload(env, body, userId, uploader, prefix, replacement, ctx);
  }

  // ── Read + validate the object ──────────────────────────────────────
  // Head only: the parse needs < 330 KiB, so object size never touches Worker
  // memory. `object.size` is still the full object's size. The upload was PUT
  // at its final key, so this reads what will actually be served.
  const finalGrid = `${body.key.slice(0, -'.zmbc'.length)}-thumbgrid.avif`;
  const finalPoster = posterKey(body.key);
  const finalReport = reportKey(body.key);
  // A refused upload is deleted at its final keys, never left serving.
  const reject = async (status: number, payload: unknown): Promise<Response> => {
    await Promise.allSettled([
      bucket.delete(body.key),
      bucket.delete(finalGrid),
      bucket.delete(finalPoster),
      bucket.delete(finalReport),
    ]);
    return jsonResponse(status, payload);
  };

  const object = await bucket.get(body.key, { range: { offset: 0, length: HEAD_READ_BYTES } });
  if (!object) {
    return jsonResponse(404, { error: 'object not found' });
  }
  if (object.size > MAX_UPLOAD_BYTES) {
    return reject(413, { error: 'object too large', max: MAX_UPLOAD_BYTES });
  }

  const bytes = new Uint8Array(await object.arrayBuffer());
  const parsed = parseZmbcStart(bytes, object.size);
  if (typeof parsed === 'string') {
    return reject(422, { error: 'invalid .zmbc', reason: parsed });
  }
  if (parsed.gop_count > MAX_GOP_COUNT) {
    return reject(422, { error: 'too many GOPs' });
  }

  // Ownership. An existing row with a different owner is a takeover
  // attempt — reject instead of rebinding `owner_id`.
  const existing = await db
    .prepare('SELECT owner_id FROM catalog WHERE object_key = ?1')
    .bind(body.key)
    .first<{ owner_id: string | null }>();
  if (existing && existing.owner_id !== null && existing.owner_id !== userId) {
    return jsonResponse(403, { error: 'video belongs to another user' });
  }

  // The same bytes already published by this user (a resubmit): refuse a
  // second copy. R2's single-PUT etag is the content MD5, so the object's
  // etag equals the one stored for the earlier publish.
  const duplicate = await db
    .prepare(
      "SELECT object_key FROM catalog WHERE owner_id = ?1 AND etag = ?2 AND status = 'done' AND object_key != ?3"
    )
    .bind(userId, object.httpEtag, body.key)
    .first<{ object_key: string }>();
  if (duplicate) {
    return reject(409, { error: 'already uploaded', key: duplicate.object_key });
  }

  // ── Server-owned fields; client may set only descriptive metadata ───
  const visibility =
    body.visibility && VISIBILITIES.has(body.visibility)
      ? body.visibility
      : replacement?.visibility || 'public';

  // ── Confirm the validated version is the one at the key ────────────
  // There is nothing to publish: the bytes are already here, and the catalog
  // row describes what the parse read. `stillMatches` re-reads the metadata so
  // a re-PUT during the parse is refused instead of catalogued.
  const published = await stillMatches(bucket, body.key, object.etag);
  if (!published) {
    return reject(409, { error: 'upload changed during validation — upload again' });
  }
  // The sidecars are already at their final keys; only their size caps still
  // apply, and an oversized one is deleted rather than left on the bucket.
  const grid = await bucket.head(finalGrid);
  let thumbnail = '';
  if (grid) {
    if (grid.size <= MAX_THUMBGRID_BYTES) thumbnail = finalGrid;
    else await bucket.delete(finalGrid);
  }
  // The browse-card poster. Optional — browse falls back to the
  // grid when it 404s — and size-capped like the grid.
  const poster = await bucket.head(finalPoster);
  if (poster && poster.size > MAX_POSTER_BYTES) await bucket.delete(finalPoster);
  await checkEncodingReport(bucket, finalReport);
  // The captures the uploader kept are already at their final keys
  // (`-source.avi`, one per part); a listing names them for the audit trail.
  const sourceKeys = await retainedSourceKeys(bucket, body.key.replace(/\.zmbc$/, ''), body.key);

  const now = nowSecs();
  const frameCount = parsed.frame_count;
  const duration = durationMS(parsed.framerate_num, parsed.framerate_den, frameCount);

  // Generate short ID for shareable URLs
  const shortId = replacement?.shortId ?? (await generateShortId(env));
  const source = parseSourceInfo(body.source);

  const catalogSql = `
    INSERT INTO catalog
        (object_key, status, size, etag, last_modified, first_seen,
         frame_count, gop_count, moderated, created_at, updated_at, catalog_version, owner_id, short_id, media_type,
         source_name, source_video_codec, source_audio_codec, source_size, source_bitrate_kbps,
         width, height, duration_ms)
     VALUES (?1, 'done', ?2, ?3, ?4, ?4, ?5, ?6, 0, ?7, ?7, 1, ?8, ?9, 'zmbc',
             ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)
     ON CONFLICT(object_key) DO UPDATE SET
         status = 'done', size = excluded.size, etag = excluded.etag,
         last_modified = excluded.last_modified,
         frame_count = excluded.frame_count, gop_count = excluded.gop_count,
         source_name = COALESCE(excluded.source_name, source_name),
         source_video_codec = COALESCE(excluded.source_video_codec, source_video_codec),
         source_audio_codec = COALESCE(excluded.source_audio_codec, source_audio_codec),
         source_size = COALESCE(excluded.source_size, source_size),
         source_bitrate_kbps = COALESCE(excluded.source_bitrate_kbps, source_bitrate_kbps),
         width = excluded.width, height = excluded.height, duration_ms = excluded.duration_ms,
         moderated = 0, updated_at = excluded.updated_at,
         catalog_version = catalog_version + 1`;
  const catalogBind = [
    body.key,
    object.size,
    published?.httpEtag || '',
    new Date().toISOString(),
    frameCount,
    parsed.gop_count,
    now,
    replacement?.ownerId ?? userId,
    shortId,
    source?.name ?? null,
    source?.video_codec ?? null,
    source?.audio_codec ?? null,
    source?.size_bytes ?? null,
    source?.bitrate_kbps ?? null,
    parsed.width,
    parsed.height,
    duration,
  ];

  // Catalog + meta + grant consumption in ONE atomic batch: a
  // partial write can never leave a catalogued-but-unowned row.
  try {
    await db.batch([
      ...catalogBatch(db, replacement, body.key, catalogSql, catalogBind),
      db.prepare(META_UPSERT_SQL).bind(
        ...metaBindValues(
          body.key, body, uploader, visibility, thumbnail,
          replacement?.id ?? makeMediaId(body.title, body.key)
        )
      ),
      db.prepare('UPDATE pending_uploads SET consumed = 1 WHERE key = ?1').bind(body.key),
    ]);
  } catch (e) {
    // Logged (visible in `wrangler tail`), never echoed — D1 messages leak schema.
    console.error('upload-complete catalog write failed', body.key, e);
    // Nothing is left at a reachable key without a catalog row: the upload is
    // dropped and the uploader presigns again.
    await Promise.allSettled([
      bucket.delete(body.key),
      bucket.delete(finalGrid),
      bucket.delete(finalPoster),
      bucket.delete(finalReport),
    ]);
    return jsonResponse(500, { error: 'catalog write failed' });
  }
  await audit(env, {
    action: 'video.upload',
    actorId: userId,
    objectKey: body.key,
    detail: {
      media_type: 'zmbc',
      size: object.size,
      frame_count: frameCount,
      gop_count: parsed.gop_count,
      ...(sourceKeys.length ? { sources: sourceKeys } : {}),
      ...(replacement ? { replaced: replacement.oldKey } : {}),
    },
  });
  if (replacement) await defer(ctx, retireObjects(env, replacement, body.key));

  const response: UploadCompleteResponse = {
    key: body.key,
    validated: true,
    total_gops: parsed.gop_count,
    frame_count: frameCount,
    width: parsed.width,
    height: parsed.height,
    duration_ms: duration,
    thumbnail,
  };

  return jsonResponse(200, response);
}
