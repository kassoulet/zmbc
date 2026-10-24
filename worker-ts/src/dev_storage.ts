// Local-development object storage, served by the Worker itself.
//
// In production an upload is a presigned PUT straight to R2 and media is read
// from the bucket's public URL. `wrangler dev` has neither real R2 credentials
// nor a public bucket URL — its R2 binding is a local simulation — so without
// this module a local upload could only go through some other store, never be
// seen by `upload-complete`, and never get a catalog row: the video would not
// show up in browse.
//
// With `ENVIRONMENT=development` and no R2 credentials configured:
//   - `presign-upload` signs for `PUT /api/dev-upload` instead of R2;
//   - that route writes the staging object through the binding (so
//     `upload-complete` finds it exactly as in production and writes the
//     database row);
//   - `GET /<prefix>/…` serves published objects from the binding, with Range.
// Anything else (production, or credentials present) answers 404 here.

import { Env, MAX_UPLOAD_BYTES, jsonResponse } from './utils';
import { authenticate, verifyCSRF } from './auth';

export function devStorageEnabled(env: Env): boolean {
  return env.ENVIRONMENT === 'development' && !env.R2_SECRET_ACCESS_KEY;
}

/** Relative on purpose: the dev SPA reaches the Worker through its same-origin
 *  proxy, so the session cookie rides along. */
export function devUploadUrl(stagedKey: string): string {
  return `/api/dev-upload?key=${encodeURIComponent(stagedKey)}`;
}

/** The final key a staging key belongs to (inverse of `stagingKey`). */
function finalKeyOf(staged: string, prefix: string): string | null {
  const incoming = `${prefix}incoming/`;
  return staged.startsWith(incoming) ? `${prefix}u/${staged.slice(incoming.length)}` : null;
}

export async function devUpload(req: Request, env: Env): Promise<Response> {
  if (!devStorageEnabled(env)) return new Response('not found', { status: 404 });

  const payload = await authenticate(env, req);
  if (!payload) return jsonResponse(401, { error: 'invalid or expired token' });
  try {
    verifyCSRF(env, req);
  } catch {
    return jsonResponse(403, { error: 'origin verification failed' });
  }

  const prefix = env.R2_PREFIX || 'lowres-stream/';
  const staged = new URL(req.url).searchParams.get('key') || '';
  const finalKey = finalKeyOf(staged, prefix);
  if (!finalKey || staged.includes('..') || staged.includes('//')) {
    return jsonResponse(403, { error: 'key not granted to this user' });
  }
  // Same rule as production: the key must be this user's live pending grant.
  const granted = await env.ZMBC_D1
    .prepare('SELECT 1 FROM pending_uploads WHERE key = ?1 AND user_id = ?2 AND expires_at > ?3')
    .bind(finalKey, payload.sub, Math.floor(Date.now() / 1000))
    .first();
  if (!granted) return jsonResponse(403, { error: 'no pending upload for this key' });

  const length = Number(req.headers.get('Content-Length'));
  if (!Number.isInteger(length) || length <= 0) return jsonResponse(411, { error: 'Content-Length required' });
  if (length > MAX_UPLOAD_BYTES) return jsonResponse(413, { error: 'object too large', max: MAX_UPLOAD_BYTES });
  if (!req.body) return jsonResponse(400, { error: 'empty body' });

  const stored = await env.ZMBC_BUCKET.put(staged, req.body, {
    httpMetadata: { contentType: req.headers.get('Content-Type') || 'application/octet-stream' },
  });
  return new Response(null, { status: 200, headers: stored?.httpEtag ? { ETag: stored.httpEtag } : {} });
}

/** `GET /<prefix>/…` — a published object, with `Range` (start-end / start-). */
export async function devMedia(req: Request, env: Env): Promise<Response> {
  const notFound = new Response('not found', { status: 404 });
  if (!devStorageEnabled(env)) return notFound;

  const prefix = env.R2_PREFIX || 'lowres-stream/';
  let key: string;
  try {
    key = decodeURIComponent(new URL(req.url).pathname.slice(1));
  } catch {
    return notFound;
  }
  // Staging objects are not public, in dev either.
  if (!key.startsWith(prefix) || key.startsWith(`${prefix}incoming/`) || key.includes('..')) return notFound;

  const m = /^bytes=(\d+)-(\d*)$/.exec(req.headers.get('Range') || '');
  const offset = m ? Number(m[1]) : 0;
  const length = m && m[2] !== '' ? Number(m[2]) - offset + 1 : undefined;
  const object = (await env.ZMBC_BUCKET.get(key, m ? { range: { offset, length } } : undefined)) as
    | (R2ObjectBody & { range?: { offset: number; length: number } })
    | null;
  if (!object || !('body' in object)) return notFound;

  const total = object.size;
  const headers = new Headers();
  object.writeHttpMetadata?.(headers);
  headers.set('Accept-Ranges', 'bytes');
  headers.set('Cache-Control', 'no-store');
  if (!m) return new Response(object.body, { status: 200, headers });

  const end = Math.min(total - 1, length === undefined ? total - 1 : offset + length - 1);
  headers.set('Content-Range', `bytes ${offset}-${end}/${total}`);
  headers.set('Content-Length', String(end - offset + 1));
  return new Response(object.body, { status: 206, headers });
}
