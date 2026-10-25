// Quota pre-check for the upload portal.
//
// The frontend calls this right before it spends time on an encode or starts
// the PUT, so a quota-exhausted user is told _before_ the work, not 429'd by
// `upload-complete` after it finished. This route is intentionally separate
// from `presign-upload` — it is read-only and must never mint a
// `pending_uploads` grant, and it must never spend a unit of the quota it is
// reporting on (see `checkUploadQuota`), so asking "may I start?" cannot
// change the answer.

import type { Env } from './utils';
import { jsonResponse, checkUploadQuota } from './utils';
import { authenticate } from './auth';
import { verifyCSRF } from './auth';

interface UploadOkBody {
  action?: string;
}

export async function uploadOk(req: Request, env: Env): Promise<Response> {
  // Auth first (never parse the body before auth).
  const payload = await authenticate(env, req);
  if (!payload) {
    return jsonResponse(401, { error: 'invalid or expired token' });
  }

  try {
    verifyCSRF(env, req);
  } catch {
    return jsonResponse(403, { error: 'origin verification failed' });
  }

  const userId = payload.sub;

  // Accept any action name for now — the only gated one is `upload` (AVI
  // transcoding and .zmbc/.mkv uploads all create a catalog row + an upload).
  const body = await req.json().catch(() => ({})) as UploadOkBody;
  if (body.action !== 'upload') {
    return jsonResponse(400, { error: 'unsupported action' });
  }

  const quota = await checkUploadQuota(userId, env, payload.isAdmin);
  if (!quota.allowed) {
    return jsonResponse(429, {
      error: 'rate limit exceeded',
      limit: quota.window,
      retry_after: quota.retry_after,
    });
  }

  return jsonResponse(200, { ok: true });
}
