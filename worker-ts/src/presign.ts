// POST /api/presign-upload — issue a presigned upload URL (JWT-gated).
//
// Security properties:
// - Issues a presigned **PUT** (R2 does not implement S3 POST Object),
//   with a correct SigV4 query-string signature. Accepts camelCase or
//   snake_case request fields.
// - The signature covers the **exact key** (no `starts-with $key`
//   prefix policy) and keys are namespaced per user.
// - `content-length` (the exact declared size, capped at
//   MAX_UPLOAD_BYTES) and `content-type` are SIGNED headers, so R2 refuses a
//   PUT of any other size or type — previously only `host` was signed and a
//   1-byte grant could store 5 GiB of text/html on the public media domain.
// - The URL targets the FINAL key: the browser PUTs the object straight into
//   the bucket, so no byte of an upload passes through the Worker and
//   upload-complete has nothing to copy — it validates what is already there.
//   The bucket is whatever `R2_ENDPOINT`/`R2_BUCKET_NAME` name: Cloudflare R2
//   in production, the dev stack's RustFS locally (see s3.ts).
// - Every grant is recorded in `pending_uploads`; upload-complete
//   requires an unexpired matching row, so an upload can only ever be
//   finalised for the key this endpoint actually granted.
//
// The policy allows exactly one content-type per video extension
// (`VIDEO_KINDS`: application/octet-stream for `.zmbc`, video/x-matroska for
// an AV1 `.mkv`); thumbgrids and card posters (`kind: 'poster'`) are
// requested with their own presign call (image/avif), the client-written
// encoding report (`kind: 'report'`) as application/json, and the retained
// source capture (`kind: 'source'`) as video/x-msvideo. Every sidecar is
// tied to a pending video grant: the caller names the video key and must own
// an unexpired grant for it, and the sidecar key is derived from that video
// key — never from anything else the client sent.

import { Env, jsonResponse, sanitizeStem, randomHex, MEDIA_CACHE_CONTROL, MAX_THUMBGRID_BYTES, MAX_POSTER_BYTES, MAX_REPORT_BYTES, MAX_SOURCE_AVI_BYTES, MAX_SOURCE_PARTS, MAX_UPLOAD_BYTES, MIN_FILE_SIZE, SOURCE_AVI_CONTENT_TYPE, VIDEO_KINDS, posterKey, reportKey, sourceAviKey, videoExtension, checkUploadRateLimit, PRESIGN_TTL_SECS, COMPLETE_WINDOW_SECS } from './utils';
import { authenticate, verifyCSRF } from './auth';
import { amzDates, authorizationHeader, hexEncode, hmacSHA256, sha256Hex, signingKey } from './sigv4';

interface PresignRequest {
  filename?: string;
  file_size?: number;
  fileSize?: number;
  content_type?: string;
  contentType?: string;
  /** Sidecar kind: 'thumbgrid' (default for image/avif), 'poster', 'report'
   *  (application/json), or 'source' (the retained `.avi` capture). */
  kind?: string;
  /** A retained source's 1-based part number and the upload's part count
   *  (a joined capture keeps one `.avi` per part). Only meaningful with
   *  `kind: 'source'`. */
  part?: number;
  parts?: number;
}

interface PresignResponse {
  url: string;
  method: 'PUT';
  key: string;
  headers: Record<string, string>;
  expires: number;
  /** Empty for an AV1 rendition — only `.zmbc` gets a thumbgrid. */
  thumbgrid_key: string;
}

/** Video kinds (`VIDEO_KINDS` in utils, so the extension cannot be granted
 *  a mismatched content type) plus the sidecar types: AVIF images, the JSON
 *  encoding report and the retained source capture. */
const ALLOWED_EXACT_CONTENT_TYPES = [
  ...new Set([...Object.values(VIDEO_KINDS), 'image/avif', 'application/json', SOURCE_AVI_CONTENT_TYPE]),
];


/**
 * Build a SigV4 presigned PUT URL (query-string auth, UNSIGNED-PAYLOAD).
 * Signed headers: `cache-control;content-length;content-type;host` — the
 * client must send exactly that Cache-Control and Content-Type, and its body
 * must be exactly that size (browsers derive Content-Length from the body
 * itself). `Cache-Control` is signed because the browser writes the object at
 * its final key: nobody downstream can set that metadata for it.
 */
const SIGNED_HEADERS = 'cache-control;content-length;content-type;host';

export async function presignPut(
  scheme: string,
  secretKey: string,
  accessKey: string,
  region: string,
  endpointHost: string,
  bucket: string,
  key: string,
  expiresSecs: number,
  contentLength: number,
  contentType: string,
  cacheControl: string
): Promise<string> {
  const { datetime, date } = amzDates(new Date());
  const scope = `${date}/${region}/s3/aws4_request`;

  const enc = encodeURIComponent;
  // Canonical query string: sorted by key name.
  const credential = enc(`${accessKey}/${scope}`);
  const query = [
    `X-Amz-Algorithm=AWS4-HMAC-SHA256`,
    `X-Amz-Credential=${credential}`,
    `X-Amz-Date=${datetime}`,
    `X-Amz-Expires=${expiresSecs}`,
    `X-Amz-SignedHeaders=${enc(SIGNED_HEADERS)}`,
  ].join('&');

  // Path-style canonical URI: /{bucket}/{key}, each segment encoded.
  const canonicalUri = `/${bucket}/${key.split('/').map(enc).join('/')}`;

  const canonicalRequest = [
    'PUT',
    canonicalUri,
    query,
    `cache-control:${cacheControl}`,
    `content-length:${contentLength}`,
    `content-type:${contentType}`,
    `host:${endpointHost}`,
    '',
    SIGNED_HEADERS,
    'UNSIGNED-PAYLOAD',
  ].join('\n');

  const stringToSign = [
    'AWS4-HMAC-SHA256',
    datetime,
    scope,
    await sha256Hex(canonicalRequest),
  ].join('\n');

  const signature = hexEncode(
    await hmacSHA256(await signingKey(secretKey, date, region), stringToSign)
  );

  return `${scheme}://${endpointHost}${canonicalUri}?${query}&X-Amz-Signature=${signature}`;
}

function badRequest(error: string, extra: Record<string, unknown> = {}): Response {
  return jsonResponse(400, { error, ...extra });
}

export async function presignUpload(req: Request, env: Env): Promise<Response> {
  // ── 1. Verify the session (cookie or Bearer) ───────────────────────
  const payload = await authenticate(env, req);
  if (!payload) {
    return jsonResponse(401, { error: 'invalid or expired token' });
  }

  // ── Origin check (see verifyCSRF). ─────────────────────────────────
  try {
    verifyCSRF(env, req);
  } catch {
    return jsonResponse(403, { error: 'origin verification failed' });
  }

  const userId = payload.sub;

  // ── 2. Object storage must be configured (fail closed, never sign with
  //        empty credentials) ────────────────────────────────────────────
  if (!env.R2_ACCESS_KEY_ID || !env.R2_SECRET_ACCESS_KEY) {
    return jsonResponse(503, {
      error: 'object storage is not configured',
      detail: 'set R2_ENDPOINT, R2_BUCKET_NAME, R2_ACCESS_KEY_ID and R2_SECRET_ACCESS_KEY',
    });
  }

  // ── 3. Rate limit (per user). This is the ENFORCING check, and the only
  //        one that spends quota. The portal also probes
  //        `/api/auth/upload-ok` before starting an upload/transcode, so a
  //        quota-exhausted user is told before the browser spends time on
  //        the encode or the PUT; that probe only reads these counters.
  //        Presign runs before the file body is sent, so even a burst
  //        refusal lands before the transfer, not at upload-complete.
  //        An admin (`payload.isAdmin`, read from D1 by `authenticate`) is
  //        exempt — the quotas exist to bound ordinary accounts.
  if (!await checkUploadRateLimit(userId, env, payload.isAdmin)) {
    return jsonResponse(429, { error: 'rate limit exceeded', retry_after: 3600 });
  }

  let body: PresignRequest;
  try {
    body = await req.json();
  } catch {
    return badRequest('bad request body');
  }

  const fileSize = Number(body.file_size ?? body.fileSize);
  const contentType = String(body.content_type ?? body.contentType ?? '');

  // The upper bound is per kind (a rendition is capped at 1 GiB, a retained
  // source at the 2 GiB the upload page will transcode), so only the floor is
  // checked here; each branch below enforces its own cap.
  if (!Number.isInteger(fileSize) || fileSize < MIN_FILE_SIZE) {
    return badRequest(`file size out of range (min ${MIN_FILE_SIZE} bytes)`, {
      min: MIN_FILE_SIZE,
    });
  }

  if (!ALLOWED_EXACT_CONTENT_TYPES.includes(contentType)) {
    return badRequest('content type not allowed', { allowed: ALLOWED_EXACT_CONTENT_TYPES });
  }

  // Sidecars ride beside a video that is already pending (the grid, the card
  // poster, the encoding report, the retained source capture).
  const isSidecar =
    contentType === 'image/avif' ||
    contentType === 'application/json' ||
    contentType === SOURCE_AVI_CONTENT_TYPE;

  // ── 5. Build the object key: per-user namespace ────────────────────
  const prefix = env.R2_PREFIX || 'lowres-stream/';
  // The binding does not expose the bucket name, so the deployment sets it
  // (wrangler.toml R2_BUCKET_NAME); the default matches the template.
  const bucket = env.R2_BUCKET_NAME || 'zmbc-media';

  if (isSidecar) {
    // A sidecar must name the video it belongs to (a `.zmbc` or a browser-
    // encoded AV1 `.mkv`), and the caller must own a pending grant for that
    // key. It rides beside the (still-pending) video key.
    const videoKey = String(body.filename || '');
    const expectedPrefix = `${prefix}u/${userId}/`;
    if (
      !videoKey.startsWith(expectedPrefix) ||
      !(videoKey.endsWith('.zmbc') || videoKey.endsWith('.mkv'))
    ) {
      return badRequest('invalid thumbgrid target');
    }
    const granted = await env.ZMBC_D1
      .prepare('SELECT 1 FROM pending_uploads WHERE key = ?1 AND user_id = ?2 AND expires_at > ?3')
      .bind(videoKey, userId, Math.floor(Date.now() / 1000))
      .first();
    if (!granted) {
      return jsonResponse(403, { error: 'no pending upload for this key' });
    }
    if (contentType === 'application/json') {
      if (body.kind !== undefined && body.kind !== 'report') {
        return badRequest('image sidecars cannot be sent as application/json');
      }
    if (fileSize > MAX_REPORT_BYTES) {
      return badRequest('report too large', { max: MAX_REPORT_BYTES });
    }
    return jsonResponse(200, await grant(env, bucket, reportKey(videoKey), userId, contentType, fileSize));
  }
  if (contentType === SOURCE_AVI_CONTENT_TYPE) {
    // The capture the video was encoded from, kept so it can be re-encoded
    // later. It is larger than the rendition by construction, so it is capped
    // separately — and it may never be signed without saying it is a source.
    if (body.kind !== 'source') {
      return badRequest('source captures must be sent with kind=source');
    }
    if (fileSize > MAX_SOURCE_AVI_BYTES) {
      return badRequest('source capture too large', { max: MAX_SOURCE_AVI_BYTES });
    }
    const part = body.part === undefined ? 1 : Number(body.part);
    const parts = body.parts === undefined ? 1 : Number(body.parts);
    if (
      !Number.isInteger(part) ||
      !Number.isInteger(parts) ||
      part < 1 ||
      parts < 1 ||
      part > parts ||
      parts > MAX_SOURCE_PARTS
    ) {
      return badRequest('invalid source part', { max_parts: MAX_SOURCE_PARTS });
    }
    return jsonResponse(
      200,
      await grant(env, bucket, sourceAviKey(videoKey, part, parts), userId, contentType, fileSize)
    );
  }
    if (body.kind === 'poster') {
      if (fileSize > MAX_POSTER_BYTES) {
        return badRequest('poster too large', { max: MAX_POSTER_BYTES });
      }
      return jsonResponse(200, await grant(env, bucket, posterKey(videoKey), userId, contentType, fileSize));
    }
    if (fileSize > MAX_THUMBGRID_BYTES) {
      return badRequest('thumbgrid too large', { max: MAX_THUMBGRID_BYTES });
    }
    const thumbgridKey = `${videoKey.replace(/\.(zmbc|mkv)$/, '')}-thumbgrid.avif`;
    return jsonResponse(200, await grant(env, bucket, thumbgridKey, userId, contentType, fileSize));
  }

  // `.zmbc` (lossless) or `.mkv` (an AV1 + Opus rendition of a capture too
  // large for it). The extension decides the exact content type the PUT is
  // signed for — the client cannot upload one under the other's name.
  if (fileSize > MAX_UPLOAD_BYTES) {
    return badRequest(`file size out of range (max ${MAX_UPLOAD_BYTES / 1024 / 1024} MiB)`, {
      min: MIN_FILE_SIZE,
      max: MAX_UPLOAD_BYTES,
    });
  }

  const requested = String(body.filename || '');
  const extension = videoExtension(requested);
  if (contentType !== VIDEO_KINDS[extension]) {
    return badRequest(`${extension} uploads must be sent as ${VIDEO_KINDS[extension]}`, {
      got: contentType,
    });
  }

  const stem = sanitizeStem(requested);
  if (!stem) {
    return badRequest('invalid filename');
  }

  // `<6 hex>-<stem>`: the per-user folder + the name already separate
  // almost everything, so 6 hex (16.7M) only has to split re-uploads of one
  // name. A drawn key that was EVER granted or catalogued is redrawn, never
  // reused: grant()'s upsert would reopen its consumed grant and the upload
  // would overwrite that video.
  let key = '';
  for (let attempt = 0; attempt < 5 && !key; attempt++) {
    const candidate = `${prefix}u/${userId}/${randomHex(3)}-${stem}${extension}`;
    const taken = await env.ZMBC_D1
      .prepare(
        'SELECT 1 FROM pending_uploads WHERE key = ?1 UNION ALL SELECT 1 FROM catalog WHERE object_key = ?1'
      )
      .bind(candidate)
      .first();
    if (!taken) key = candidate;
  }
  if (!key) {
    return jsonResponse(503, { error: 'could not allocate an upload key, retry' });
  }

  return jsonResponse(200, await grant(env, bucket, key, userId, contentType, fileSize, stem, extension));
}

/** Sign a presigned PUT for `key`, record the pending_uploads grant, and
 *  return the client response. */
async function grant(
  env: Env,
  bucket: string,
  key: string,
  userId: string,
  contentType: string,
  contentLength: number,
  stem?: string,
  extension: keyof typeof VIDEO_KINDS = '.zmbc'
): Promise<PresignResponse> {
  // The grant, the client's handle and the URL are all the SAME key: the PUT
  // lands where the object will be served from, so nothing is copied later.
  const secretKey = env.R2_SECRET_ACCESS_KEY || '';
  const accessKey = env.R2_ACCESS_KEY_ID || '';
  if (!secretKey || !accessKey) {
    // Fail closed — never sign with empty credentials.
    throw new Error('R2 credentials not configured');
  }
  const region = env.R2_REGION || 'auto';
  const endpoint = env.R2_ENDPOINT || '';
  const endpointHost = endpoint ? new URL(endpoint).host : `${bucket}.r2.cloudflarestorage.com`;
  const scheme = endpoint.startsWith('http://') ? 'http' : 'https';
  const url = await presignPut(
    scheme, secretKey, accessKey, region, endpointHost, bucket,
    key, PRESIGN_TTL_SECS, contentLength, contentType, MEDIA_CACHE_CONTROL
  );

  // Record the grant upload-complete will require.
  const expiresAt = Math.floor(Date.now() / 1000) + PRESIGN_TTL_SECS + COMPLETE_WINDOW_SECS;
  await env.ZMBC_D1
    .prepare(
      `INSERT INTO pending_uploads (key, user_id, created_at, expires_at, consumed)
       VALUES (?1, ?2, ?3, ?4, 0)
       ON CONFLICT(key) DO UPDATE SET
         user_id = excluded.user_id, expires_at = excluded.expires_at, consumed = 0`
    )
    .bind(key, userId, Math.floor(Date.now() / 1000), expiresAt)
    .run();

  return {
    url,
    method: 'PUT',
    key,
    headers: {
      'Content-Type': contentType,
      // Signed, and the browser sends it as-is: it is the only chance this
      // object gets a cache policy now that nothing is copied server-side.
      'Cache-Control': MEDIA_CACHE_CONTROL,
    },
    expires: PRESIGN_TTL_SECS,
    // The grid key beside the video (`.` + extension stripped). A thumbgrid/
    // poster presign call (no `stem`) reports its owner video key back.
    thumbgrid_key: !stem
      ? key.replace(/\.(avif|json)$/, '')
      : `${key.slice(0, -extension.length)}-thumbgrid.avif`,
  };
}
