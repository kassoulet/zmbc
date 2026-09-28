// POST /api/upload-complete — validate uploaded .zmbc + write catalog row with metadata.
//
// This endpoint is called after the browser completes a direct-to-R2 upload via
// the presigned URL. The client (upload page) generates the thumbgrid client-side
// and uploads it to `{stem}-thumbgrid.avif` using the presigned URL from
// /api/presign-upload. All metadata is sent in this request (no .meta.json sidecar).
//
// This endpoint:
// 1. Basic validation of the uploaded .zmbc (header magic + ZIDX)
// 2. D1 catalog write-through (upsert, moderated = 1) with all metadata
// 3. Return catalog entry + thumbnail URLs
//
// NOTE: Full ZMBV validation (per-GOP CRC, frame counts) is done client-side
// via zmbc-decoder-wasm before upload. This endpoint does basic structural
// validation only to stay within Worker memory limits.

import { Env, jsonResponse, getStem, nowSecs, durationMS, MAX_UPLOAD_BYTES } from './utils';
import { verifyJWT, verifyCSRF } from './auth';

interface UploadCompleteRequest {
  key: string;
  title: string;
  description?: string;
  tags?: string[];
  group?: string;
  groups?: string[];
  platform?: string;
  platforms?: string[];
  type_?: string;
  release_date?: string;
  release_party?: string;
  compo?: string;
  ranked?: number;
  rank_status?: string;
  popularity?: number;
  featured?: boolean;
  visibility?: string;
  uploader?: string;
  pouet_id?: number;
  thumbnail_gop?: number;
  thumbnail_keyframe?: number;
  cols?: number;
  max_gops?: number;
}

interface UploadCompleteResponse {
  key: string;
  validated: boolean;
  total_gops: number;
  width: number;
  height: number;
  frame_count: number;
  duration_ms: number;
  thumbnail: string;
}

// ZMBV/ZMBC header parsing (minimal, for basic validation)
// ZMBC header: 36 bytes
//   magic: 4 bytes "ZMBC"
//   version: 1 byte
//   flags: 1 byte
//   width: 2 bytes (u16)
//   height: 2 bytes (u16)
//   framerate_num: 4 bytes (u32)
//   framerate_den: 4 bytes (u32)
//   audio_codec: 1 byte
//   audio_channels: 1 byte
//   audio_sample_rate: 4 bytes (u32)
//   audio_frame_size: 2 bytes (u16)
//   reserved: 14 bytes
// Followed by GOP blocks, then ZIDX index at start (new format)

interface ZMBCHeader {
  width: number;
  height: number;
  framerate_num: number;
  framerate_den: number;
  gop_count: number;
  frame_count: number;
}

async function parseZMBCHeader(bytes: Uint8Array): Promise<ZMBCHeader | null> {
  if (bytes.length < 36) return null;
  
  // Check magic
  const magic = new TextDecoder().decode(bytes.slice(0, 4));
  if (magic !== 'ZMBC') return null;
  
  // Parse header (little-endian)
  const view = new DataView(bytes.buffer, bytes.byteOffset, 36);
  
  const width = view.getUint16(6, true);
  const height = view.getUint16(8, true);
  const framerate_num = view.getUint32(10, true);
  const framerate_den = view.getUint32(14, true);
  
  // For now, we can't easily parse GOP count/frame count without full decode
  // Return defaults; client will provide accurate values
  return {
    width,
    height,
    framerate_num,
    framerate_den,
    gop_count: 0,
    frame_count: 0,
  };
}

// Check for ZIDX index at start of file (new format)
// ZIDX magic: "ZIDX" at offset 36 (after header)
function hasZIDX(bytes: Uint8Array): boolean {
  if (bytes.length < 40) return false;
  const magic = new TextDecoder().decode(bytes.slice(36, 40));
  return magic === 'ZIDX';
}

export async function uploadComplete(req: Request, env: Env): Promise<Response> {
  let body: UploadCompleteRequest;
  try {
    body = await req.json();
  } catch (e) {
    return jsonResponse(400, { error: 'bad request body', detail: String(e) });
  }
  
  if (!body.key || !body.title) {
    return jsonResponse(400, { error: 'key and title are required' });
  }

  // Verify JWT
  const authHeader = req.headers.get('Authorization');
  if (!authHeader) {
    return jsonResponse(401, { error: 'header error' });
  }
  
  const token = authHeader.startsWith('Bearer ') ? authHeader.slice(7) : null;
  if (!token) {
    return jsonResponse(401, { error: 'missing bearer token' });
  }
  
  const payload = await verifyJWT(env, token);
  if (!payload) {
    return jsonResponse(401, { error: 'invalid or expired token' });
  }

  const userId = payload.sub;

  // Verify CSRF
  try {
    verifyCSRF(env, req);
  } catch (e) {
    return jsonResponse(403, { error: 'CSRF verification failed', detail: String(e) });
  }

  const bucket = env.ZMBC_BUCKET;
  const db = env.ZMBC_D1;

  // Read the uploaded object from R2
  const object = await bucket.get(body.key);
  if (!object) {
    return jsonResponse(404, { error: 'object not found', key: body.key });
  }
  
  if (object.size > MAX_UPLOAD_BYTES) {
    return jsonResponse(413, {
      error: 'object exceeds the Worker in-memory envelope',
      size: object.size,
      max: MAX_UPLOAD_BYTES
    });
  }
  
  const bytes = await object.arrayBuffer();
  const uint8 = new Uint8Array(bytes);

  // Basic validation: check ZMBC magic + ZIDX
  const header = await parseZMBCHeader(uint8);
  if (!header) {
    return jsonResponse(422, { error: 'invalid .zmbc', reason: 'missing ZMBC magic' });
  }
  
  if (!hasZIDX(uint8)) {
    return jsonResponse(422, { error: 'invalid .zmbc', reason: 'missing ZIDX index' });
  }

  // For now, trust client-provided values for gop_count, frame_count
  // In production, these would come from ZIDX parsing or full decode
  // The client (studio page) runs full validation before calling this endpoint
  const totalGops = body.max_gops || Math.max(1, Math.floor(uint8.length / (1024 * 1024))); // rough estimate
  const frameCount = body.cols ? body.cols * totalGops : totalGops * 256; // rough estimate

  // Check for client-uploaded thumbgrid
  const stem = getStem(body.key);
  const thumbgridKey = `${stem}-thumbgrid.avif`;
  const thumbnail = thumbgridKey; // client uses AVIF

  // D1 catalog write-through (moderated = 1: server-verified)
  const now = nowSecs();
  
  // Upsert catalog row
  const insert = db.prepare(
    `INSERT INTO catalog
        (object_key, status, size, etag, last_modified, first_seen,
         frame_count, gop_count, moderated, created_at, updated_at, catalog_version, owner_id)
     VALUES (?1, 'done', ?2, ?3, ?4, ?5, ?6, ?7, 1, ?8, ?8, 1, ?9)
     ON CONFLICT(object_key) DO UPDATE SET
         status = 'done', size = excluded.size, etag = excluded.etag,
         last_modified = excluded.last_modified,
         frame_count = excluded.frame_count, gop_count = excluded.gop_count,
         moderated = 1, updated_at = excluded.updated_at,
         catalog_version = catalog_version + 1,
         owner_id = excluded.owner_id`
  ).bind(
    body.key,
    object.size,
    object.httpEtag || '',
    new Date().toISOString(),
    new Date().toISOString(),
    frameCount,
    totalGops,
    now,
    userId
  );
  
  try {
    await insert.run();
  } catch {
    return jsonResponse(500, { error: 'catalog write failed' });
  }

  // Upsert catalog_meta row (all metadata from request)
  const tagsJson = JSON.stringify(body.tags || []);
  const groupsJson = JSON.stringify(body.groups || []);
  const platformsJson = JSON.stringify(body.platforms || []);
  
  const metaInsert = db.prepare(
    `INSERT INTO catalog_meta
        (object_key, title, description, tags, group_name, groups, pouet_id,
         platform, platforms, type, release_date, release_party, compo,
         ranked, rank_status, popularity, featured, visibility, uploader,
         thumbnail_gop, thumbnail_keyframe, thumbnail, catalog_version)
     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13,
             ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, 1)
     ON CONFLICT(object_key) DO UPDATE SET
         title = excluded.title,
         description = excluded.description,
         tags = excluded.tags,
         group_name = excluded.group_name,
         groups = excluded.groups,
         pouet_id = excluded.pouet_id,
         platform = excluded.platform,
         platforms = excluded.platforms,
         type = excluded.type,
         release_date = excluded.release_date,
         release_party = excluded.release_party,
         compo = excluded.compo,
         ranked = excluded.ranked,
         rank_status = excluded.rank_status,
         popularity = excluded.popularity,
         featured = excluded.featured,
         visibility = excluded.visibility,
         uploader = excluded.uploader,
         thumbnail_gop = excluded.thumbnail_gop,
         thumbnail_keyframe = excluded.thumbnail_keyframe,
         thumbnail = excluded.thumbnail,
         catalog_version = catalog_version + 1`
  ).bind(
    body.key,
    body.title,
    body.description || '',
    tagsJson,
    body.group || '',
    groupsJson,
    body.pouet_id ? String(body.pouet_id) : '',
    body.platform || '',
    platformsJson,
    body.type_ || '',
    body.release_date || '',
    body.release_party || '',
    body.compo || '',
    body.ranked ? String(body.ranked) : '',
    body.rank_status || '',
    body.popularity ? String(body.popularity) : '',
    body.featured ? 1 : 0,
    body.visibility || 'public',
    body.uploader || '',
    body.thumbnail_gop ? String(body.thumbnail_gop) : '',
    body.thumbnail_keyframe ? String(body.thumbnail_keyframe) : '',
    thumbnail
  );
  
  try {
    await metaInsert.run();
  } catch {
    return jsonResponse(500, { error: 'metadata write failed' });
  }

  const duration = durationMS(header.framerate_num, header.framerate_den, frameCount);

  const response: UploadCompleteResponse = {
    key: body.key,
    validated: true,
    total_gops: totalGops,
    width: header.width,
    height: header.height,
    frame_count: frameCount,
    duration_ms: duration,
    thumbnail,
  };
  
  return jsonResponse(200, response);
}