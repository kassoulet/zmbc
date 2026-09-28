// POST /api/presign-upload — issue presigned upload URLs (JWT-gated, ).
//
// This endpoint verifies the caller's JWT, checks rate limits, and returns
// a presigned POST policy for direct browser-to-R2 upload. The policy enforces:
// - Size constraints: 1–500 MB
// - Strict MIME restriction: exact-match Content-Type conditions
// - Short TTL: 300 s expiry
// - Object key pattern: `{prefix}{sanitized_name}.zmbc` (no path traversal)

import { Env, jsonResponse, sanitizeStem, checkUploadRateLimit, ALLOWED_CONTENT_TYPES, PRESIGN_TTL_SECS, MAX_FILE_SIZE, MIN_FILE_SIZE } from './utils';
import { verifyJWT, verifyCSRF } from './auth';

interface PresignRequest {
  filename: string;
  file_size: number;
  content_type: string;
}

interface PresignResponse {
  url: string;
  fields: Record<string, string>;
  key: string;
  expires: number;
  thumbgrid_key: string;
}

async function hmacSHA256Worker(key: Uint8Array, data: Uint8Array): Promise<Uint8Array> {
  const algorithm = { name: 'HMAC', hash: 'SHA-256' };
  const cryptoKey = await crypto.subtle.importKey(
    'raw',
    key,
    algorithm,
    false,
    ['sign']
  );
  const sig = await crypto.subtle.sign('HMAC', cryptoKey, data);
  return new Uint8Array(sig);
}

async function sha256Hash(data: Uint8Array): Promise<Uint8Array> {
  const digest = await crypto.subtle.digest('SHA-256', data);
  return new Uint8Array(digest);
}

function hexEncode(bytes: Uint8Array): string {
  return Array.from(bytes).map(b => b.toString(16).padStart(2, '0')).join('');
}

export async function presignUpload(req: Request, env: Env): Promise<Response> {
  // ── 1. Verify JWT ──────────────────────────────────────────────────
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

  // ── Verify CSRF ───────────────────────────────────────────────────
  try {
    verifyCSRF(env, req);
  } catch (e) {
    return jsonResponse(403, { error: 'CSRF verification failed', detail: String(e) });
  }

  const userId = payload.sub;

  // ── 2. Check rate limits ──────────────────────────────────────────
  if (!await checkUploadRateLimit(userId, env)) {
    return jsonResponse(429, { error: 'rate limit exceeded', retry_after: 3600 });
  }
  
  // ── 3. Parse and validate request ──────────────────────────────────
  let body: PresignRequest;
  try {
    body = await req.json();
  } catch {
    return jsonResponse(400, { error: 'bad request body' });
  }
  
  if (body.file_size < MIN_FILE_SIZE || body.file_size > MAX_FILE_SIZE) {
    return jsonResponse(400, {
      error: 'file size out of range',
      min: MIN_FILE_SIZE,
      max: MAX_FILE_SIZE
    });
  }
  
  if (!ALLOWED_CONTENT_TYPES.includes(body.content_type)) {
    return jsonResponse(400, {
      error: 'content type not allowed',
      allowed: ALLOWED_CONTENT_TYPES
    });
  }
  
  // ── 4. Generate object key ─────────────────────────────────────────
  const stem = sanitizeStem(body.filename);
  if (!stem) {
    return jsonResponse(400, { error: 'invalid filename' });
  }
  
  const prefix = env.R2_PREFIX || 'lowres-stream/';
  const key = `${prefix}${stem}.zmbc`;
  const thumbgridKey = `${prefix}${stem}-thumbgrid.avif`;
  
  // ── 5. Generate presigned POST policy ─────────────────────────────
  const expiration = new Date(Date.now() + PRESIGN_TTL_SECS * 1000);
  const expirationStr = expiration.toISOString().replace(/\.\d{3}Z$/, 'Z');
  
  const policyDoc = {
    expiration: expirationStr,
    conditions: [
      ['eq', '$bucket', 'zmbc-media'],
      ['starts-with', '$key', prefix],
      ['content-length-range', MIN_FILE_SIZE, MAX_FILE_SIZE],
      ['eq', '$Content-Type', body.content_type],
    ]
  };
  
  const policyStr = JSON.stringify(policyDoc);
  const policyB64 = btoa(policyStr);
  
  // Get R2 credentials from env
  const accessKey = env.R2_ACCESS_KEY_ID || '';
  const secretKey = env.R2_SECRET_ACCESS_KEY || '';
  const region = env.R2_REGION || 'auto';
  const endpoint = env.R2_ENDPOINT || 'https://zmbc-media.r2.cloudflarestorage.com';
  
  const now = new Date();
  const date = now.toISOString().slice(0, 10).replace(/-/g, '');
  const datetime = now.toISOString().replace(/[-:]/g, '').slice(0, 15) + 'Z';
  
  // Compute signature
  const policyHash = await sha256Hash(new TextEncoder().encode(policyB64));
  const credentialScope = `${date}/${region}/s3/aws4_request`;
  const stringToSign = `AWS4-HMAC-SHA256\n${datetime}\n${credentialScope}\n${hexEncode(policyHash)}`;
  
  // Signing key derivation
  const kSecret = `AWS4${secretKey}`;
  const kDate = await hmacSHA256Worker(new TextEncoder().encode(kSecret), new TextEncoder().encode(date));
  const kRegion = await hmacSHA256Worker(kDate, new TextEncoder().encode(region));
  const kService = await hmacSHA256Worker(kRegion, new TextEncoder().encode('s3'));
  const kSigning = await hmacSHA256Worker(kService, new TextEncoder().encode('aws4_request'));
  
  const signatureBytes = await hmacSHA256Worker(kSigning as Uint8Array, new TextEncoder().encode(stringToSign));
  const signature = hexEncode(signatureBytes);
  
  const credential = `${accessKey}/${credentialScope}`;
  
  const response: PresignResponse = {
    url: endpoint,
    fields: {
      key,
      policy: policyB64,
      signature,
      'x-amz-credential': credential,
      'x-amz-algorithm': 'AWS4-HMAC-SHA256',
      'x-amz-date': datetime,
    },
    key,
    expires: PRESIGN_TTL_SECS,
    thumbgrid_key: thumbgridKey,
  };
  
  return jsonResponse(200, response);
}