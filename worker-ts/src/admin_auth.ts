// Shared admin gate for routes outside admin.ts (e.g. /api/process).
// W7: the admin role is read from the users table, never from the JWT claim.

import { Env } from './utils';
import { verifyJWT } from './auth';

export async function requireAdmin(
  env: Env,
  req: Request
): Promise<{ payload: { sub: string } } | null> {
  const authHeader = req.headers.get('Authorization');
  if (!authHeader) return null;

  const token = authHeader.startsWith('Bearer ') ? authHeader.slice(7) : null;
  if (!token) return null;

  const payload = await verifyJWT(env, token);
  if (!payload) return null;

  const row = await env.ZMBC_D1
    .prepare('SELECT admin FROM users WHERE user_id = ?1')
    .bind(payload.sub)
    .first<{ admin: number }>();

  if (row && Number(row.admin) === 1) {
    return { payload: { sub: payload.sub } };
  }
  return null;
}
