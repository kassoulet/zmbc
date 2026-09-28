// PATCH /api/catalog/:key — update catalog metadata for a video.
//
// This endpoint allows updating the catalog_meta fields for a video.
// Used by the studio page for metadata editing.

import { Env, jsonResponse } from './utils';
import { verifyJWT, verifyCSRF } from './auth';

interface UpdateMetadataRequest {
  title?: string;
  description?: string;
  tags?: string[];
  group?: string;
  groups?: string[];
  pouet_id?: number;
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
  thumbnail_gop?: number;
  thumbnail_keyframe?: number;
  thumbnail?: string;
}

export async function updateMetadata(req: Request, env: Env, params: Record<string, string>): Promise<Response> {
  // Extract key from path
  const key = params.key;
  if (!key) {
    return jsonResponse(400, { error: 'missing key parameter' });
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

  let body: UpdateMetadataRequest;
  try {
    body = await req.json();
  } catch (e) {
    return jsonResponse(400, { error: 'bad request body', detail: String(e) });
  }

  const db = env.ZMBC_D1;

  // Check if entry exists
  const existing = await db
    .prepare('SELECT object_key FROM catalog_meta WHERE object_key = ?1')
    .bind(key)
    .first<{ object_key: string }>();

  if (!existing) {
    return jsonResponse(404, { error: 'video not found' });
  }

  // Check ownership
  const ownerCheck = await db
    .prepare('SELECT owner_id FROM catalog WHERE object_key = ?1')
    .bind(key)
    .first<{ owner_id: string }>();

  if (ownerCheck?.owner_id !== userId) {
    return jsonResponse(403, { error: 'not authorized to modify this video' });
  }

  // Build update query
  const updates: string[] = [];
  const bindValues: (string | number)[] = [];

  const addField = (field: string, value: unknown) => {
    if (value === undefined) return;
    updates.push(`${field} = ?`);
    if (typeof value === 'boolean') {
      bindValues.push(value ? 1 : 0);
    } else if (typeof value === 'object' && value !== null) {
      bindValues.push(JSON.stringify(value));
    } else {
      bindValues.push(String(value));
    }
  };

  addField('title', body.title);
  addField('description', body.description);
  addField('tags', body.tags);
  addField('group_name', body.group);
  addField('groups', body.groups);
  addField('pouet_id', body.pouet_id);
  addField('platform', body.platform);
  addField('platforms', body.platforms);
  addField('type', body.type_);
  addField('release_date', body.release_date);
  addField('release_party', body.release_party);
  addField('compo', body.compo);
  addField('ranked', body.ranked);
  addField('rank_status', body.rank_status);
  addField('popularity', body.popularity);
  addField('featured', body.featured);
  addField('visibility', body.visibility);
  addField('uploader', body.uploader);
  addField('thumbnail_gop', body.thumbnail_gop);
  addField('thumbnail_keyframe', body.thumbnail_keyframe);
  addField('thumbnail', body.thumbnail);

  // Always bump catalog_version
  updates.push('catalog_version = catalog_version + 1');

  if (updates.length === 1) { // Only catalog_version
    return jsonResponse(200, { ok: true, message: 'no changes' });
  }

  const sql = `UPDATE catalog_meta SET ${updates.join(', ')} WHERE object_key = ?`;
  bindValues.push(key);

  const stmt = db.prepare(sql);
  stmt.bind(...bindValues);

  try {
    await stmt.run();
    return jsonResponse(200, { ok: true });
  } catch {
    return jsonResponse(500, { error: 'metadata update failed' });
  }
}