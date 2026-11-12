// Admin endpoints — user management and video moderation.
//
// Security properties:
// - The admin role is read from the `users` table on EVERY request,
//   not trusted from the 30-day JWT claim. A demoted admin loses access at
//   once; a stolen token cannot be upgraded by editing its payload.
// - Moderation delete removes the `catalog` row (meta cascades), the
//   R2 object + its sidecars, and writes a tombstone so a re-upload of the
//   same key cannot resurrect the entry.
// - Route params are percent-decoded; the users route is
//   `/api/admin/users/:id/admin` to match the frontend.

import { Env, jsonResponse } from './utils';
import { authenticate, verifyCSRF } from './auth';
import { requireAdmin } from './admin_auth';
import { SIDECARS } from './report';
import { listRetainedSources } from './s3';
import { readJsonObject } from './metadata';
import { copyObject, objectStore, trashKey, moveToTrash } from './s3';
import { audit } from './audit';
import { watchTotals } from './watch';

/** FNV-1a 32-bit hash, returns low 16 bits as 4 hex chars. */
function fnv1a16(input: string): string {
  let h = 0x811c9dc5;
  for (const b of new TextEncoder().encode(input)) {
    h = Math.imul(h ^ b, 0x01000193) >>> 0;
  }
  return (h & 0xffff).toString(16).padStart(4, '0');
}

interface AdminPayload {
  sub: string;
}

/** Route params arrive already decoded by Hono — decoding again turned
 *  `a%2541.zmbc` into `aA.zmbc` and acted on the wrong object. */
function routeParam(raw: string | undefined): string {
  return raw ?? '';
}

function deny(): Response {
  return jsonResponse(403, { error: 'admin required' });
}

/// Admin check endpoint — returns 200 if admin, 403 if not
export async function adminCheck(req: Request, env: Env): Promise<Response> {
  const admin = await requireAdmin(env, req);
  if (!admin) return deny();
  return jsonResponse(200, { admin: true });
}

/// List all users (admin only)
export async function listUsers(req: Request, env: Env): Promise<Response> {
  const admin = await requireAdmin(env, req);
  if (!admin) return deny();

  try {
    verifyCSRF(env, req);
  } catch {
    return jsonResponse(403, { error: 'origin verification failed' });
  }

  const rows = await env.ZMBC_D1
    .prepare('SELECT user_id, email, name, admin, created_at FROM users ORDER BY created_at DESC LIMIT 500')
    .all<{ user_id: string; email: string; name: string; admin: number; created_at: number }>();

  const users = (rows.results || []).map(row => ({
    user_id: row.user_id,
    email: row.email,
    name: row.name,
    admin: Number(row.admin) === 1,
    created_at: row.created_at,
  }));

  return jsonResponse(200, users);
}

/// Toggle admin status for a user (route: /api/admin/users/:id/admin)
export async function toggleAdmin(req: Request, env: Env, params: Record<string, string>): Promise<Response> {
  const admin = await requireAdmin(env, req);
  if (!admin) return deny();

  try {
    verifyCSRF(env, req);
  } catch {
    return jsonResponse(403, { error: 'origin verification failed' });
  }

  const userId = routeParam(params.id);
  if (!userId) {
    return jsonResponse(400, { error: 'missing user id' });
  }

  const body = await readJsonObject<{ admin?: unknown }>(req);
  if (body instanceof Response) return body;
  if (typeof body.admin !== 'boolean') {
    return jsonResponse(400, { error: 'admin must be a boolean' });
  }

  // Safety rail: an admin may demote anyone, themselves included, but never
  // the last admin. The guard is in the UPDATE itself — a separate
  // count-then-update let two concurrent demotions both pass.
  const db = env.ZMBC_D1;
  const result = await db
    .prepare(
      `UPDATE users SET admin = ?1, updated_at = ?2
        WHERE user_id = ?3 AND (?1 = 1 OR admin = 0 OR (SELECT COUNT(*) FROM users WHERE admin = 1) > 1)`
    )
    .bind(body.admin ? 1 : 0, Math.floor(Date.now() / 1000), userId)
    .run();
  if (result.meta?.changes) {
    await audit(env, {
      action: 'account.role',
      actorId: admin.payload.sub,
      subjectId: userId,
      detail: { admin: body.admin },
    });
    return jsonResponse(200, { ok: true });
  }

  // Nothing changed: no such user, or the last admin.
  const exists = await db.prepare('SELECT 1 FROM users WHERE user_id = ?1').bind(userId).first();
  return exists
    ? jsonResponse(409, { error: 'cannot demote the last admin' })
    : jsonResponse(404, { error: 'user not found' });
}

/// List all videos (admin only)
export async function listVideos(req: Request, env: Env): Promise<Response> {
  const admin = await requireAdmin(env, req);
  if (!admin) return deny();

  try {
    verifyCSRF(env, req);
  } catch {
    return jsonResponse(403, { error: 'origin verification failed' });
  }

  const rows = await env.ZMBC_D1
    .prepare(
      `SELECT c.object_key, c.status, c.size, c.frame_count, c.gop_count, c.owner_id,
              c.width, c.height, c.duration_ms,
              c.source_name, c.source_video_codec, c.source_audio_codec,
              c.source_size, c.source_bitrate_kbps,
              c.moderated, c.created_at, m.title, m.visibility
       FROM catalog c
       LEFT JOIN catalog_meta m ON m.object_key = c.object_key
       ORDER BY c.created_at DESC LIMIT 500`
    )
    .all<Record<string, unknown>>();

  const videos = (rows.results || []).map(row => ({
    object_key: String(row.object_key || ''),
    title: String(row.title || ''),
    status: String(row.status || 'unknown'),
    size: Number(row.size || 0),
    frame_count: row.frame_count != null ? Number(row.frame_count) : undefined,
    gop_count: row.gop_count != null ? Number(row.gop_count) : undefined,
    width: row.width != null ? Number(row.width) : undefined,
    height: row.height != null ? Number(row.height) : undefined,
    duration_ms: row.duration_ms != null ? Number(row.duration_ms) : undefined,
    source_name: row.source_name != null ? String(row.source_name) : null,
    source_video_codec: row.source_video_codec != null ? String(row.source_video_codec) : null,
    source_audio_codec: row.source_audio_codec != null ? String(row.source_audio_codec) : null,
    source_size: row.source_size != null ? Number(row.source_size) : null,
    source_bitrate_kbps: row.source_bitrate_kbps != null ? Number(row.source_bitrate_kbps) : null,
    owner_id: String(row.owner_id || ''),
    moderated: Number(row.moderated) === 1,
    created_at: Number(row.created_at || 0),
    visibility: String(row.visibility || 'public'),
  }));

  return jsonResponse(200, videos);
}

/** Admin visibility → `catalog.hidden` ceiling (see catalog_public). */
const ADMIN_HIDDEN: Record<string, number> = { public: 0, unlisted: 1, private: 2 };

/// Update video visibility
export async function updateVideoVisibility(req: Request, env: Env, params: Record<string, string>): Promise<Response> {
  const admin = await requireAdmin(env, req);
  if (!admin) return deny();

  try {
    verifyCSRF(env, req);
  } catch {
    return jsonResponse(403, { error: 'origin verification failed' });
  }

  const key = routeParam(params.key);
  if (!key) {
    return jsonResponse(400, { error: 'missing video key' });
  }

  const body = await readJsonObject<{ visibility?: unknown }>(req);
  if (body instanceof Response) return body;
  if (typeof body.visibility !== 'string' || !['public', 'unlisted', 'private'].includes(body.visibility)) {
    return jsonResponse(400, { error: 'invalid visibility' });
  }

  // An admin's choice is a moderation decision. `catalog.hidden` (which
  // the public view honours and owners cannot touch) carries it as a
  // ceiling — 1 = at most unlisted, 2 = private — so an owner re-publishing
  // via PATCH cannot undo it; only another admin call clears it (public → 0).
  // `visibility` mirrors it.
  const db = env.ZMBC_D1;
  const [hide] = await db.batch([
    db.prepare('UPDATE catalog SET hidden = ?1 WHERE object_key = ?2')
      .bind(ADMIN_HIDDEN[body.visibility], key),
    db.prepare('UPDATE catalog_meta SET visibility = ?1, catalog_version = catalog_version + 1 WHERE object_key = ?2')
      .bind(body.visibility, key),
  ]);
  if (!(hide as D1Result).meta?.changes) {
    return jsonResponse(404, { error: 'video not found' });
  }
  await audit(env, {
    action: 'video.visibility',
    actorId: admin.payload.sub,
    objectKey: key,
    detail: { visibility: body.visibility },
  });
  return jsonResponse(200, { ok: true });
}

/// Delete a video (admin moderation): move its objects to the trash prefix,
/// then remove the catalog row (meta cascades) and write a tombstone.
export async function deleteVideo(req: Request, env: Env, params: Record<string, string>): Promise<Response> {
  const admin = await requireAdmin(env, req);
  if (!admin) return deny();

  try {
    verifyCSRF(env, req);
  } catch {
    return jsonResponse(403, { error: 'origin verification failed' });
  }

  const key = routeParam(params.key);
  if (!key) {
    return jsonResponse(400, { error: 'missing video key' });
  }

  const db = env.ZMBC_D1;
  const bucket = objectStore(env);
  const prefix = env.R2_PREFIX || 'lowres-stream/';

  // A video and its sidecars share a stem, for both `.zmbc` and `.mkv`.
  const stem = key.replace(/\.(zmbc|mkv)$/, '');
  // A retained source capture leaves with the video it was kept for — one
  // object for a single AVI, one per part for a joined upload.
  const retained = await listRetainedSources(bucket, stem).catch((e) => {
    console.error('could not list retained sources', key, e);
    return [] as string[];
  });
  const objects = [key, ...SIDECARS.map((s) => stem + s), ...retained];

  // Move first: if the bucket write fails the video is still catalogued and
  // the delete can be retried. A missing object is already gone — not a
  // failure.
  const trashed: string[] = [];
  try {
    for (const k of objects) {
      const dest = trashKey(k, prefix);
      if (await moveToTrash(env, bucket, k, dest)) trashed.push(dest);
    }
  } catch (e) {
    console.error('trash move failed', key, e);
    return jsonResponse(502, { error: 'could not move video to trash' });
  }

  // Delete the CATALOG row — meta cascades via FK. Deleting meta only
  // (the old behaviour) left the catalog row alive and publicly listed.
  try {
    await db.batch([
      db.prepare('INSERT OR REPLACE INTO moderation_tombstones (object_key, created_at) VALUES (?1, ?2)')
        .bind(key, Math.floor(Date.now() / 1000)),
      db.prepare('DELETE FROM catalog WHERE object_key = ?1').bind(key),
    ]);
  } catch {
    return jsonResponse(500, { error: 'delete failed' });
  }

  // The trashed keys are the evidence of what went with it.
  await audit(env, {
    action: 'video.delete',
    actorId: admin.payload.sub,
    objectKey: key,
    detail: { trashed },
  });

  return jsonResponse(200, { ok: true, trashed });
}

/// Platform statistics
export async function adminStats(req: Request, env: Env): Promise<Response> {
  const admin = await requireAdmin(env, req);
  if (!admin) return deny();

  try {
    verifyCSRF(env, req);
  } catch {
    return jsonResponse(403, { error: 'origin verification failed' });
  }

  // The aggregates run concurrently, not one round trip each. `watchTotals`
  // adds its own four in the same batch (watch.ts).
  const db = env.ZMBC_D1;
  const [users, videos, storage, moderated, watches] = await Promise.all([
    db.prepare('SELECT COUNT(*) as count FROM users').first<{ count: number }>(),
    db.prepare("SELECT COUNT(*) as count FROM catalog WHERE status = 'done'").first<{ count: number }>(),
    db.prepare("SELECT SUM(size) as total FROM catalog WHERE status = 'done'").first<{ total: number }>(),
    db.prepare('SELECT COUNT(*) as count FROM catalog WHERE moderated = 1').first<{ count: number }>(),
    watchTotals(env, Math.floor(Date.now() / 1000)),
  ]);

  return jsonResponse(200, {
    totalUsers: users?.count || 0,
    totalVideos: videos?.count || 0,
    totalStorageBytes: storage?.total || 0,
    moderatedVideos: moderated?.count || 0,
    totalWatches: watches.totalWatches,
    uniqueViewers: watches.uniqueViewers,
    watchesToday: watches.watchesToday,
    totalWatchSeconds: watches.totalWatchSeconds,
    topWatches: watches.topWatches,
  });
}

/// Regenerate thumbgrid for a video (its owner, or an admin)
/// The catalog-sync service generates thumbgrids during its periodic poll.
/// This endpoint marks the video for regeneration by clearing its thumbgrid
/// path in the catalog; the next catalog-sync run will regenerate it.
///
/// The button lives in the owner-facing studio, so the owner is the caller this
/// exists for — an admin-only gate answered "admin required" to the uploader
/// whose own grid had gone missing. Ownership is the rule the metadata PATCH
/// already uses, and the trail records who queued it.
export async function regenerateThumbgrid(req: Request, env: Env): Promise<Response> {
  const user = await authenticate(env, req);
  if (!user) return jsonResponse(401, { error: 'invalid or expired token' });

  try {
    verifyCSRF(env, req);
  } catch {
    return jsonResponse(403, { error: 'origin verification failed' });
  }

  const body = await readJsonObject<{ key?: unknown }>(req);
  if (body instanceof Response) return body;
  if (typeof body.key !== 'string' || !body.key) {
    return jsonResponse(400, { error: 'missing video key' });
  }

  const key = body.key;
  const db = env.ZMBC_D1;

  // Existence + ownership in one query, like update_metadata.ts.
  const row = await db
    .prepare('SELECT owner_id FROM catalog WHERE object_key = ?1')
    .bind(key)
    .first<{ owner_id: string | null }>();

  if (!row) {
    return jsonResponse(404, { error: 'video not found' });
  }
  if (!user.isAdmin && row.owner_id !== user.sub) {
    return jsonResponse(403, { error: 'not authorized to regenerate this video' });
  }

  // Queue the re-render with an explicit marker, not NULL: '' says "someone
  // asked for this" where NULL only says the video never had a grid, and the
  // consumer watches for exactly this value. Clearing the column to NULL was
  // the whole bug — a catalog poll only reprocesses a video whose status,
  // etag or size changed, so the request was never picked up at all.
  await db
    .prepare("UPDATE catalog SET thumbgrid = '' WHERE object_key = ?1")
    .bind(key)
    .run();

  await audit(env, {
    action: 'video.thumbgrid_regenerate',
    actorId: user.sub,
    objectKey: key,
  });

  return jsonResponse(200, {
    ok: true,
    message: 'Thumbgrid regeneration queued — it renders within a few seconds',
  });
}

function formatVideoUrl(env: Env, objectKey: string): string {
  const prefix = env.R2_PREFIX || 'lowres-stream/';
  // objectKey already contains the full path (e.g. "lowres-stream/u/...")
  // Don't prepend prefix again - objectKey already has the full path
  if (env.R2_PUBLIC_URL) {
    const base = env.R2_PUBLIC_URL.replace(/\/+$/, '');
    return `${base}/${objectKey.replace(/^\/+/, '')}`;
  }
  // For same-origin, use the object key as-is (it already has the prefix)
  return `/${objectKey.replace(/^\/+/, '')}`;
}

/// Resolve a short ID or video slug to the full video URL (public endpoint)
/**
 * The answer for a resolved video.
 *
 * `media_type` travels with the URL because a video's rendition may be
 * replaced by a different container under the same video id (a `.zmbc`
 * recompressed to an AV1 `.mkv`): the watch page mounts a player from this
 * field, never from the URL's extension. Null when the row predates migration
 * 0009, in which case the client keeps its old suffix check.
 */
function resolvedVideo(
  env: Env,
  row: { object_key: string; media_type?: string | null }
): Response {
  const mediaType =
    row.media_type === 'av1_mkv' || row.media_type === 'zmbc' ? row.media_type : null;
  return jsonResponse(200, {
    key: row.object_key,
    url: formatVideoUrl(env, row.object_key),
    media_type: mediaType,
  });
}

/// Resolve a short ID or video slug to the full video URL (public endpoint).
/// Security: every lookup reads `catalog_public`, whose view hides moderated
/// and non-public rows (`hidden < 2`, `visibility IN ('public','unlisted')`).
/// Querying `catalog`/`catalog_meta` directly let a hidden video be resolved
/// by short id, slug, object key or title.
export async function resolveShortId(req: Request, env: Env): Promise<Response> {
  const url = new URL(req.url);
  const v = url.searchParams.get('v');
  if (!v || v.length < 4 || v.length > 200) {
    return jsonResponse(400, { error: 'invalid video id' });
  }

  const db = env.ZMBC_D1;
  type Row = { object_key: string; media_type: string | null };

  // First try: exact short_id match (8-char base62)
  if (v.length <= 8) {
    const row = await db
      .prepare('SELECT object_key, media_type FROM catalog_public WHERE short_id = ?1')
      .bind(v)
      .first<Row>();
    if (row) return resolvedVideo(env, row);
  }

  // Fallback 1: exact catalog id match (video slug like "deus-ex-machina-7ae6")
  let row = await db
    .prepare('SELECT object_key, media_type FROM catalog_public WHERE id = ?1')
    .bind(v)
    .first<Row>();
  if (row) return resolvedVideo(env, row);

  // Fallback 2: if v looks like an object_key, try direct lookup
  if (v.includes('/') || v.endsWith('.zmbc') || v.endsWith('.mkv')) {
    row = await db
      .prepare('SELECT object_key, media_type FROM catalog_public WHERE object_key = ?1')
      .bind(v)
      .first<Row>();
    if (row) return resolvedVideo(env, row);
  }

  // Fallback 3: compute expected slug from title + media URL (for legacy entries)
  // Frontend uses media URL for FNV-1a hash; we replicate that here
  const mediaBase = (env.R2_PUBLIC_URL || env.R2_ENDPOINT || `https://${env.R2_BUCKET_NAME || 'zmbc-media'}.r2.cloudflarestorage.com`).replace(/\/$/, '');
  const prefix = env.R2_PREFIX || 'lowres-stream/';
  const rows = await db
    .prepare('SELECT object_key, media_type, title FROM catalog_public')
    .all<Row & { title: string | null }>();

  for (const r of rows.results || []) {
    // A null title is a real row: it cannot match a slug, and dereferencing it
    // used to 500 the whole endpoint instead of falling through to 404.
    const title = r.title || '';
    const expectedSlug = title.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-+|-+$/g, '').slice(0, 48).replace(/-+$/g, '') || 'video';
    // Frontend uses media URL for FNV-1a hash (mediaBase + object_key WITHOUT prefix)
    // object_key includes R2_PREFIX (e.g. "lowres-stream/..."), strip it for media URL
    const objectKeyForMedia = r.object_key.startsWith(prefix) ? r.object_key.slice(prefix.length) : r.object_key;
    const mediaUrl = `${mediaBase}/${objectKeyForMedia}`;
    let h = 0x811c9dc5;
    for (const b of new TextEncoder().encode(mediaUrl)) h = Math.imul(h ^ b, 0x01000193) >>> 0;
    const expectedId = `${expectedSlug}-${(h & 0xffff).toString(16).padStart(4, '0')}`;
    if (expectedId === v) return resolvedVideo(env, r);
  }

  // Fallback 4: also try with object_key (legacy Worker makeMediaId)
  for (const r of rows.results || []) {
    const title = r.title || '';
    const expectedSlug = title.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-+|-+$/g, '').slice(0, 48).replace(/-+$/g, '') || 'video';
    // Legacy Worker makeMediaId uses object_key
    let h = 0x811c9dc5;
    for (const b of new TextEncoder().encode(r.object_key)) h = Math.imul(h ^ b, 0x01000193) >>> 0;
    const expectedId = `${expectedSlug}-${(h & 0xffff).toString(16).padStart(4, '0')}`;
    if (expectedId === v) return resolvedVideo(env, r);
  }

  // Fallback 5: fuzzy title match
  row = await db
    .prepare('SELECT object_key, media_type FROM catalog_public WHERE title = ?1')
    .bind(v)
    .first<Row>();
  if (row) return resolvedVideo(env, row);

  return jsonResponse(404, { error: 'video not found' });
}

/// Backfill short_id and catalog_meta.id for existing entries (admin only)
export async function backfillShortIds(req: Request, env: Env): Promise<Response> {
  const admin = await requireAdmin(env, req);
  if (!admin) return deny();

  try {
    verifyCSRF(env, req);
  } catch {
    return jsonResponse(403, { error: 'origin verification failed' });
  }

  const db = env.ZMBC_D1;
  const batchSize = 50;
  const seen = new Set<string>();
  let updated = 0;

  while (true) {
    const rows = await db.prepare(
      "SELECT c.object_key, m.title FROM catalog c JOIN catalog_meta m ON m.object_key = c.object_key WHERE c.status IN ('done', 'validated', 'thumbnailed', 'processing') AND (c.short_id IS NULL OR m.id IS NULL) LIMIT ?"
    ).bind(batchSize).all();

    if (!rows.results?.length) break;

    const newRows = (rows.results as Array<{ object_key: unknown; title: unknown }>).filter(
      (r) => !seen.has(String(r.object_key))
    );
    if (!newRows.length) break;

    const updates = [];

    for (const row of newRows) {
      const title = String(row.title);
      const objectKey = String(row.object_key);
      seen.add(objectKey);
      const slug = title.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-+|-+$/g, '').slice(0, 48).replace(/-+$/, '') || 'video';
      const metaId = `${slug}-${fnv1a16(objectKey)}`;
      const shortId = crypto.randomUUID().replace(/-/g, '').slice(0, 8);

      updates.push(
        db.prepare("UPDATE catalog_meta SET id = ? WHERE object_key = ?").bind(metaId, objectKey),
        db.prepare("UPDATE catalog SET short_id = ? WHERE object_key = ?").bind(shortId, objectKey)
      );
    }

    await db.batch(updates);
    updated += newRows.length;

    if (rows.results.length < batchSize) break;
  }

  await audit(env, {
    action: 'catalog.backfill',
    actorId: admin.payload.sub,
    detail: { updated },
  });
  return jsonResponse(200, { updated });
}

/// The modification trail, newest first (admin only).
/// `?key=` narrows it to one video, `?limit=` caps it (default 50, max 200).
const AUDIT_PAGE_DEFAULT = 50;
const AUDIT_PAGE_MAX = 200;

export async function listAudit(req: Request, env: Env): Promise<Response> {
  const admin = await requireAdmin(env, req);
  if (!admin) return deny();

  try {
    verifyCSRF(env, req);
  } catch {
    return jsonResponse(403, { error: 'origin verification failed' });
  }

  const url = new URL(req.url);
  const key = url.searchParams.get('key');
  const rawLimit = Number(url.searchParams.get('limit') ?? AUDIT_PAGE_DEFAULT);
  const limit = Number.isFinite(rawLimit)
    ? Math.max(1, Math.min(AUDIT_PAGE_MAX, Math.floor(rawLimit)))
    : AUDIT_PAGE_DEFAULT;

  const db = env.ZMBC_D1;
  const rows = key
    ? await db
        .prepare(
          `SELECT id, created_at, action, actor_id, actor_name, object_key, subject_id, detail
             FROM audit_log WHERE object_key = ?1 ORDER BY created_at DESC, id DESC LIMIT ?2`
        )
        .bind(key, limit)
        .all<Record<string, unknown>>()
    : await db
        .prepare(
          `SELECT id, created_at, action, actor_id, actor_name, object_key, subject_id, detail
             FROM audit_log ORDER BY created_at DESC, id DESC LIMIT ?1`
        )
        .bind(limit)
        .all<Record<string, unknown>>();

  const entries = (rows.results || []).map((row) => ({
    id: Number(row.id),
    created_at: Number(row.created_at),
    action: String(row.action),
    actor_id: row.actor_id === null ? null : String(row.actor_id),
    actor_name: row.actor_name === null ? null : String(row.actor_name),
    object_key: row.object_key === null ? null : String(row.object_key),
    subject_id: row.subject_id === null ? null : String(row.subject_id),
    // `detail` is JSON we wrote ourselves; a row that failed to parse (or an
    // older one without detail) reads as null rather than breaking the view.
    detail: parseDetail(row.detail),
  }));

  return jsonResponse(200, { entries, limit });
}

function parseDetail(value: unknown): unknown {
  if (typeof value !== 'string' || !value) return null;
  try {
    return JSON.parse(value);
  } catch {
    return null;
  }
}
