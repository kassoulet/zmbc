// PATCH /api/catalog/:key — update catalog metadata for a video.
//
// Used by the studio page for metadata editing.
//
// Fixes the 2026-09-28 review findings:
// - W10 (correctness): `stmt.bind(...)` returns a NEW statement on the D1
//   HTTP client — the old code discarded it and ran unbound SQL (always 500).
//   Bind values are now pushed in the same loop as their SET fragments and
//   chained through `.bind(...).run()`.
// - W9 (mass assignment): owners may set only descriptive fields; `featured`
//   / `popularity` / `ranked` / `rank_status` / `thumbnail` are admin-only or
//   server-derived; `visibility` is an enum.
// - Ownership is checked against `catalog` (404 when the video does not
//   exist at all — the old meta-only check passed for orphan rows).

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
  visibility?: string;
}

const VISIBILITIES = new Set(['public', 'unlisted', 'private']);

export async function updateMetadata(req: Request, env: Env, params: Record<string, string>): Promise<Response> {
  // Extract key from path (route params are percent-encoded).
  let key = params.key || '';
  try {
    key = decodeURIComponent(key);
  } catch {
    // Malformed escape — treat as the literal key.
  }
  if (!key) {
    return jsonResponse(400, { error: 'missing key parameter' });
  }

  // Verify JWT
  const authHeader = req.headers.get('Authorization');
  if (!authHeader || !authHeader.startsWith('Bearer ')) {
    return jsonResponse(401, { error: 'missing bearer token' });
  }

  const payload = await verifyJWT(env, authHeader.slice(7));
  if (!payload) {
    return jsonResponse(401, { error: 'invalid or expired token' });
  }

  const userId = payload.sub;

  // Origin check (W14).
  try {
    verifyCSRF(env, req);
  } catch {
    return jsonResponse(403, { error: 'origin verification failed' });
  }

  let body: UpdateMetadataRequest;
  try {
    body = await req.json();
  } catch {
    return jsonResponse(400, { error: 'bad request body' });
  }

  // Type-check scalar fields before touching the DB (a non-string `title`
  // used to throw AFTER the catalog row was written elsewhere).
  if (body.title !== undefined && typeof body.title !== 'string') {
    return jsonResponse(400, { error: 'invalid title' });
  }

  const db = env.ZMBC_D1;

  // Existence + ownership in one query against the owning table.
  const owner = await db
    .prepare('SELECT c.owner_id FROM catalog c WHERE c.object_key = ?1')
    .bind(key)
    .first<{ owner_id: string | null }>();

  if (!owner) {
    return jsonResponse(404, { error: 'video not found' });
  }
  if (owner.owner_id !== userId) {
    return jsonResponse(403, { error: 'not authorized to modify this video' });
  }

  // W9: owner-editable field allowlist. Everything else (featured,
  // popularity, ranked, rank_status, uploader, thumbnail) is admin-only or
  // server-derived and silently ignored here.
  const updates: string[] = [];
  const bindValues: (string | number)[] = [];

  const addField = (column: string, value: unknown): void => {
    if (value === undefined) return;
    updates.push(`${column} = ?`);
    if (typeof value === 'boolean') {
      bindValues.push(value ? 1 : 0);
    } else if (Array.isArray(value)) {
      bindValues.push(JSON.stringify(value.map(x => String(x))));
    } else {
      bindValues.push(String(value));
    }
  };

  addField('title', body.title);
  addField('description', body.description);
  addField('tags', body.tags);
  addField('group_name', body.group);
  addField('groups', body.groups);
  if (body.pouet_id !== undefined) addField('pouet_id', String(Number(body.pouet_id) || 0));
  addField('platform', body.platform);
  addField('platforms', body.platforms);
  addField('type', body.type_);
  addField('release_date', body.release_date);
  addField('release_party', body.release_party);
  addField('compo', body.compo);
  if (body.visibility !== undefined) {
    if (!VISIBILITIES.has(body.visibility)) {
      return jsonResponse(400, { error: 'invalid visibility', allowed: [...VISIBILITIES] });
    }
    addField('visibility', body.visibility);
  }

  // Always bump catalog_version
  updates.push('catalog_version = catalog_version + 1');

  if (updates.length === 1) {
    return jsonResponse(200, { ok: true, message: 'no changes' });
  }

  const sql = `UPDATE catalog_meta SET ${updates.join(', ')} WHERE object_key = ?`;
  bindValues.push(key);

  try {
    // W10: `.bind()` returns a new statement — chain it.
    await db.prepare(sql).bind(...bindValues).run();
    return jsonResponse(200, { ok: true });
  } catch {
    return jsonResponse(500, { error: 'metadata update failed' });
  }
}
