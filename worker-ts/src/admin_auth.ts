// Shared admin gate for routes outside admin.ts (e.g. /api/process).
// W7: the admin role is read from the users table, never from the JWT claim.

import { Env } from './utils';
import { authenticate } from './auth';

export async function requireAdmin(
  env: Env,
  req: Request
): Promise<{ payload: { sub: string } } | null> {
  const user = await authenticate(env, req);
  return user?.isAdmin ? { payload: { sub: user.sub } } : null;
}
