// Admin endpoints — user management and video moderation.
//
// Requires JWT auth + admin role. All endpoints return 403 if not admin.

import { Env, jsonResponse } from './utils';
import { verifyJWT, verifyCSRF } from './auth';

/// Check if the JWT payload indicates an admin user
async function requireAdmin(env: Env, req: Request): Promise<{ payload: { sub: string; admin?: boolean } } | null> {
  // Verify JWT
  const authHeader = req.headers.get('Authorization');
  if (!authHeader) return null;

  const token = authHeader.startsWith('Bearer ') ? authHeader.slice(7) : null;
  if (!token) return null;

  const payload = await verifyJWT(env, token);
  if (!payload) return null;

  // Check admin flag
  if (payload.admin) {
    return { payload };
  }
  return null;
}

/// Admin check endpoint — returns 200 if admin, 403 if not
export async function adminCheck(req: Request, env: Env): Promise<Response> {
  const admin = await requireAdmin(env, req);
  if (!admin) {
    return jsonResponse(403, { error: 'admin required' });
  }
  return jsonResponse(200, { admin: true });
}

/// List all users (admin only)
export async function listUsers(req: Request, env: Env): Promise<Response> {
  const admin = await requireAdmin(env, req);
  if (!admin) {
    return jsonResponse(403, { error: 'admin required' });
  }

  // Verify CSRF
  try {
    verifyCSRF(env, req);
  } catch {
    return jsonResponse(403, { error: 'CSRF verification failed' });
  }

  const db = env.ZMBC_D1;

  const rows = await db
    .prepare('SELECT user_id, email, name, admin, created_at FROM users ORDER BY created_at DESC')
    .all<{ user_id: string; email: string; name: string; admin: number; created_at: number }>();

  const users = (rows.results || []).map(row => ({
    user_id: row.user_id,
    email: row.email,
    name: row.name,
    admin: Boolean(row.admin),
    created_at: row.created_at,
  }));

  return jsonResponse(200, users);
}

/// Toggle admin status for a user
export async function toggleAdmin(req: Request, env: Env, params: Record<string, string>): Promise<Response> {
  const admin = await requireAdmin(env, req);
  if (!admin) {
    return jsonResponse(403, { error: 'admin required' });
  }

  // Verify CSRF
  try {
    verifyCSRF(env, req);
  } catch {
    return jsonResponse(403, { error: 'CSRF verification failed' });
  }

  const userId = params.id;
  if (!userId) {
    return jsonResponse(400, { error: 'missing user id' });
  }

  interface ToggleRequest {
    admin: boolean;
  }

  let body: ToggleRequest;
  try {
    body = await req.json();
  } catch {
    return jsonResponse(400, { error: 'invalid request body' });
  }

  const db = env.ZMBC_D1;

  const result = await db
    .prepare('UPDATE users SET admin = ?1 WHERE user_id = ?2')
    .bind(body.admin ? 1 : 0, userId)
    .run();

  if (result.success) {
    return jsonResponse(200, { ok: true });
  }
  return jsonResponse(500, { error: 'failed to update user' });
}

/// List all videos (admin only)
export async function listVideos(req: Request, env: Env): Promise<Response> {
  const admin = await requireAdmin(env, req);
  if (!admin) {
    return jsonResponse(403, { error: 'admin required' });
  }

  // Verify CSRF
  try {
    verifyCSRF(env, req);
  } catch {
    return jsonResponse(403, { error: 'CSRF verification failed' });
  }

  const db = env.ZMBC_D1;

  const rows = await db
    .prepare(
      `SELECT c.object_key, c.status, c.size, c.frame_count, c.gop_count, c.owner_id, c.moderated, c.created_at, m.title, m.visibility
       FROM catalog c
       LEFT JOIN catalog_meta m ON m.object_key = c.object_key
       ORDER BY c.created_at DESC`
    )
    .all<Record<string, unknown>>();

  const videos = (rows.results || []).map(row => ({
    object_key: String(row.object_key || ''),
    title: String(row.title || ''),
    status: String(row.status || 'unknown'),
    size: Number(row.size || 0),
    frame_count: row.frame_count ? Number(row.frame_count) : undefined,
    gop_count: row.gop_count ? Number(row.gop_count) : undefined,
    owner_id: String(row.owner_id || ''),
    moderated: Boolean(row.moderated),
    created_at: Number(row.created_at || 0),
    visibility: String(row.visibility || 'public'),
  }));

  return jsonResponse(200, videos);
}

/// Update video visibility
export async function updateVideoVisibility(req: Request, env: Env, params: Record<string, string>): Promise<Response> {
  const admin = await requireAdmin(env, req);
  if (!admin) {
    return jsonResponse(403, { error: 'admin required' });
  }

  // Verify CSRF
  try {
    verifyCSRF(env, req);
  } catch {
    return jsonResponse(403, { error: 'CSRF verification failed' });
  }

  const key = params.key;
  if (!key) {
    return jsonResponse(400, { error: 'missing video key' });
  }

  interface VisibilityRequest {
    visibility: string;
  }

  let body: VisibilityRequest;
  try {
    body = await req.json();
  } catch {
    return jsonResponse(400, { error: 'invalid request body' });
  }

  const db = env.ZMBC_D1;

  const result = await db
    .prepare('UPDATE catalog_meta SET visibility = ?1 WHERE object_key = ?2')
    .bind(body.visibility, key)
    .run();

  if (result.success) {
    return jsonResponse(200, { ok: true });
  }
  return jsonResponse(500, { error: 'failed to update visibility' });
}

/// Delete a video (catalog + meta)
export async function deleteVideo(req: Request, env: Env, params: Record<string, string>): Promise<Response> {
  const admin = await requireAdmin(env, req);
  if (!admin) {
    return jsonResponse(403, { error: 'admin required' });
  }

  // Verify CSRF
  try {
    verifyCSRF(env, req);
  } catch {
    return jsonResponse(403, { error: 'CSRF verification failed' });
  }

  const key = params.key;
  if (!key) {
    return jsonResponse(400, { error: 'missing video key' });
  }

  const db = env.ZMBC_D1;

  // Delete from catalog_meta (cascades to catalog via FK if configured, otherwise delete both)
  await db.prepare('DELETE FROM catalog_meta WHERE object_key = ?1').bind(key).run();
  await db.prepare('DELETE FROM catalog WHERE object_key = ?1').bind(key).run();

  return jsonResponse(200, { ok: true });
}

/// Platform statistics
export async function adminStats(req: Request, env: Env): Promise<Response> {
  const admin = await requireAdmin(env, req);
  if (!admin) {
    return jsonResponse(403, { error: 'admin required' });
  }

  // Verify CSRF
  try {
    verifyCSRF(env, req);
  } catch {
    return jsonResponse(403, { error: 'CSRF verification failed' });
  }

  const db = env.ZMBC_D1;

  const totalUsers = (await db.prepare('SELECT COUNT(*) as count FROM users').first<{ count: number }>())?.count || 0;
  const totalVideos = (await db.prepare('SELECT COUNT(*) as count FROM catalog WHERE status = \'done\'').first<{ count: number }>())?.count || 0;
  const totalStorage = (await db.prepare('SELECT SUM(size) as total FROM catalog WHERE status = \'done\'').first<{ total: number }>())?.total || 0;
  const moderatedVideos = (await db.prepare('SELECT COUNT(*) as count FROM catalog WHERE moderated = 1').first<{ count: number }>())?.count || 0;

  return jsonResponse(200, {
    totalUsers,
    totalVideos,
    totalStorageBytes: totalStorage,
    moderatedVideos,
  });
}