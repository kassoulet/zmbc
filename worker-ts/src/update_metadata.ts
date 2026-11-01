// PATCH /api/catalog/:key — update catalog metadata for a video.
//
// Used by the studio page for metadata editing.
//
// Notes:
// - Correctness: `stmt.bind(...)` returns a NEW statement on the D1
//   HTTP client — the old code discarded it and ran unbound SQL (always 500).
//   Bind values are now pushed in the same loop as their SET fragments and
//   chained through `.bind(...).run()`.
// - Mass assignment: owners may set only descriptive fields; `featured`
//   / `popularity` / `ranked` / `rank_status` / `thumbnail` are admin-only or
//   server-derived; `visibility` is an enum. `thumbnail_gop` (with its
//   `thumbnail_keyframe`) IS owner-editable: picking the thumbnail is what
//   the studio exists for, and leaving it out of this allowlist made the
//   picker answer 200 while dropping the choice.
// - Ownership is checked against `catalog` (404 when the video does not
//   exist at all — the old meta-only check passed for orphan rows).

import { Env, jsonResponse } from './utils';
import { authenticate, verifyCSRF } from './auth';
import { metadataError, readJsonObject } from './metadata';
import { audit, diffFields } from './audit';
import { purgeCatalogCache } from './catalog';

interface UpdateMetadataRequest {
  title?: string;
  description?: string;
  notes?: string;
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
  /** Thumbnail picker: the GOP (thumbgrid cell) the studio user chose. */
  thumbnail_gop?: number;
  /** Its keyframe, kept in sync for older consumers (browse cards). */
  thumbnail_keyframe?: number;
}

const VISIBILITIES = new Set(['public', 'unlisted', 'private']);

export async function updateMetadata(req: Request, env: Env, params: Record<string, string>): Promise<Response> {
  // Already decoded by Hono; decoding again mangled `%` keys.
  const key = params.key || '';
  if (!key) {
    return jsonResponse(400, { error: 'missing key parameter' });
  }

  // Verify the session (cookie or Bearer)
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

  const parsedBody = await readJsonObject<UpdateMetadataRequest>(req);
  if (parsedBody instanceof Response) return parsedBody;
  const body = parsedBody;

  // Type- and length-check every field before touching the DB (PATCH
  // used to accept any length, title included).
  const metaProblem = metadataError(body as unknown as Record<string, unknown>);
  if (metaProblem) {
    return jsonResponse(400, { error: metaProblem });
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

  // Owner-editable field allowlist. Everything else (featured,
  // popularity, ranked, rank_status, uploader, thumbnail) is admin-only or
  // server-derived and silently ignored here.
  const updates: string[] = [];
  const bindValues: (string | number)[] = [];
  /** As-stored values, for the audit trail's old → new diff. */
  const newValues: Record<string, unknown> = {};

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
    newValues[column] = bindValues[bindValues.length - 1];
  };

  addField('title', body.title);
  addField('description', body.description);
  addField('notes', body.notes);
  addField('tags', body.tags);
  addField('group_name', body.group);
  addField('groups', body.groups);
  if (body.pouet_id !== undefined) addField('pouet_id', body.pouet_id ? String(body.pouet_id) : '');
  addField('platform', body.platform);
  addField('platforms', body.platforms);
  addField('type', body.type_);
  addField('release_date', body.release_date);
  addField('release_party', body.release_party);
  addField('compo', body.compo);
  // Thumbnail picker. Non-negative integers only (`Math.floor`), refused
  // rather than clamped so a bad client cannot silently store nonsense.
  for (const field of ['thumbnail_gop', 'thumbnail_keyframe'] as const) {
    const raw = body[field];
    if (raw === undefined || raw === null) continue;
    const n = Number(raw);
    if (!Number.isFinite(n) || n < 0) {
      return jsonResponse(400, { error: `invalid ${field}` });
    }
    addField(field, Math.floor(n));
  }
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

  // The columns the update touches are an allowlist, so naming them in the
  // read-back is safe. Read first: a diff needs the row as it stands. `id`
  // rides along (never updated) only so the cache purge below can name the
  // cached `?id=` lookup this edit invalidates.
  const columns = [...Object.keys(newValues), 'id'];
  const before = await db
    .prepare(`SELECT ${columns.join(', ')} FROM catalog_meta WHERE object_key = ?1`)
    .bind(key)
    .first<Record<string, unknown>>();

  const sql = `UPDATE catalog_meta SET ${updates.join(', ')} WHERE object_key = ?`;
  bindValues.push(key);

  try {
    // `.bind()` returns a new statement — chain it.
    await db.prepare(sql).bind(...bindValues).run();
  } catch {
    return jsonResponse(500, { error: 'metadata update failed' });
  }

  // One audit row per save, listing only the fields that actually changed.
  const changes = diffFields(before ?? {}, newValues);
  if (Object.keys(changes).length > 0) {
    await audit(env, {
      action: 'video.update',
      actorId: userId,
      objectKey: key,
      detail: { changes },
    });
  }
  // Browse cards read the edge-cached listing (`?all=1`) and the watch page
  // its cached `?id=` row: drop both so a newly picked thumbnail or an edited
  // title is visible on the next load instead of after CACHE_SECS.
  await purgeCatalogCache(new URL(req.url).origin, {
    key,
    id: before?.id != null ? String(before.id) : undefined,
  });
  return jsonResponse(200, { ok: true });
}
