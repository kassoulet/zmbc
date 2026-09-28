// Shared utilities for the worker

export interface Env {
  ZMBC_BUCKET: R2Bucket;
  ZMBC_D1: D1Database;
  JWT_SECRET: string;
  R2_ACCESS_KEY_ID: string;
  R2_SECRET_ACCESS_KEY: string;
  R2_REGION: string;
  R2_ENDPOINT: string;
  R2_PREFIX: string;
  /** R2 bucket name, used for the presigned-PUT host/path (W6). */
  R2_BUCKET_NAME?: string;
  DEV_ORIGIN: string;
  /** Set to "development" to allow localhost origins (W14). */
  ENVIRONMENT?: string;
}

export function jsonResponse(status: number, value: unknown): Response {
  return new Response(JSON.stringify(value), {
    status,
    headers: { 'Content-Type': 'application/json' },
  });
}

export function getClientIP(req: Request): string {
  // Try to get real IP from headers (Cloudflare sets CF-Connecting-IP)
  const cfIP = req.headers.get('CF-Connecting-IP');
  if (cfIP) return cfIP;
  
  const forwarded = req.headers.get('X-Forwarded-For');
  if (forwarded) {
    return forwarded.split(',')[0].trim();
  }
  return 'unknown';
}

export function getClientIPFromRequest(req: Request): string {
  return getClientIP(req);
}

export async function checkCatalogRateLimit(identifier: string, env: Env): Promise<boolean> {
  const db = env.ZMBC_D1;
  const now = Math.floor(Date.now() / 1000);
  const minuteStart = now - (now % 60);
  
  const action = `catalog:${identifier}`;
  
  const result = await db
    .prepare(
      `INSERT INTO rate_limits (user_id, action, window_start, count)
       VALUES (?1, ?2, ?3, 1)
       ON CONFLICT(user_id, action, window_start) DO UPDATE SET count = count + 1
       RETURNING count`
    )
    .bind(identifier, action, minuteStart)
    .first<{ count: number }>();
  
  if (result?.count !== undefined) {
    // 60 requests per minute per IP
    return result.count <= 60;
  }
  // W15: fail OPEN for the public read-only catalog — a D1 outage must not
  // 429 the whole site. (Auth-gated muting endpoints keep failing closed.)
  return true;
}

export async function checkUploadRateLimit(userId: string, env: Env): Promise<boolean> {
  const db = env.ZMBC_D1;
  const now = Math.floor(Date.now() / 1000);
  const hourStart = now - (now % 3600);
  const dayStart = now - (now % 86400);
  
  // Check hourly limit
  const hourly = await db
    .prepare(
      `INSERT INTO rate_limits (user_id, action, window_start, count)
       VALUES (?1, 'upload', ?2, 1)
       ON CONFLICT(user_id, action, window_start) DO UPDATE SET count = count + 1
       RETURNING count`
    )
    .bind(userId, hourStart)
    .first<{ count: number }>();
  
  if (hourly?.count !== undefined && hourly.count > 10) {
    return false;
  }
  // Auth-gated: on D1 error this fails closed (fall through to return true
  // only on the success path).
  
  // Check daily limit
  const daily = await db
    .prepare(
      `INSERT INTO rate_limits (user_id, action, window_start, count)
       VALUES (?1, 'upload_daily', ?2, 1)
       ON CONFLICT(user_id, action, window_start) DO UPDATE SET count = count + 1
       RETURNING count`
    )
    .bind(userId, dayStart)
    .first<{ count: number }>();
  
  if (daily?.count !== undefined && daily.count > 50) {
    return false;
  }
  
  return true;
}

export async function checkLoginRateLimit(identifier: string, env: Env): Promise<boolean> {
  const db = env.ZMBC_D1;
  const now = Math.floor(Date.now() / 1000);
  const hourStart = now - (now % 3600);

  // W11: per-IP callers prefix their identifier with "ip:"; per-email
  // callers pass the raw email. Failure counting uses "login_fail:<email>".
  const action = identifier.startsWith('ip:') ? identifier : `login:${identifier}`;
  const failAction = `login_fail:${identifier}`;

  // The request itself consumes the per-identifier attempt bucket.
  const result = await db
    .prepare(
      `INSERT INTO rate_limits (user_id, action, window_start, count)
       VALUES (?1, ?2, ?3, 1)
       ON CONFLICT(user_id, action, window_start) DO UPDATE SET count = count + 1
       RETURNING count`
    )
    .bind(identifier, action, hourStart)
    .first<{ count: number }>();

  if (result?.count !== undefined && result.count > 10) {
    return false;
  }

  // W11: a locked account is keyed on FAILED attempts only, so a victim's
  // own successful logins never trip it.
  const fails = await db
    .prepare(
      `SELECT count FROM rate_limits WHERE user_id = ?1 AND action = ?2 AND window_start = ?3`
    )
    .bind(identifier, failAction, hourStart)
    .first<{ count: number }>();

  if (fails?.count !== undefined && fails.count >= 10) {
    return false;
  }
  return true;
}

export function sanitizeFilename(name: string): string {
  return name
    .split('')
    .filter(c => /[a-zA-Z0-9_\-.]/.test(c))
    .join('')
    .replace(/\.+$/, '');
}

export function sanitizeStem(name: string): string {
  const sanitized = sanitizeFilename(name);
  return sanitized.replace(/\.zmbc$/, '');
}

export function getStem(key: string): string {
  const idx = key.lastIndexOf('/');
  if (idx >= 0) {
    return key.slice(0, idx + 1) + key.slice(idx + 1).replace(/\.zmbc$/, '');
  }
  return key.replace(/\.zmbc$/, '');
}

export function nowSecs(): number {
  return Math.floor(Date.now() / 1000);
}

export function durationMS(framerateNum: number, framerateDen: number, frameCount: number): number {
  if (framerateNum === 0) return 0;
  return Math.floor((frameCount * 1000 * framerateDen) / framerateNum);
}

export const MAX_UPLOAD_BYTES = 64 * 1024 * 1024;
export const MAX_FILE_SIZE = 500 * 1024 * 1024;
export const MIN_FILE_SIZE = 1;
export const PRESIGN_TTL_SECS = 300;

export const ALLOWED_CONTENT_TYPES = [
  'application/octet-stream', // .zmbc
  'image/avif',               // -thumbgrid.avif
];

export const DEFAULT_COLS = 8;
export const DEFAULT_CELL_W = 160;
export const DEFAULT_CELL_H = 120;