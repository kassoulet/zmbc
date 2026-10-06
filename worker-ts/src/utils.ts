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
  /** Workers Rate Limiting binding (W15) — optional; dev falls back to
   *  in-isolate windows. See ratelimit.ts. */
  RATE_LIMITER?: {
    limit(cfg: { key: string }): Promise<{ success: boolean }>;
  };
  DEV_ORIGIN: string;
  /** Set to "development" to allow localhost origins (W14). */
  ENVIRONMENT?: string;
  /** Daily operator digest mail (report.ts): send_email binding + its
   *  verified destination. Unset = report stored in D1 only. */
  DIGEST_EMAIL?: SendEmail;
  DIGEST_FROM?: string;
  DIGEST_TO?: string;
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

/**
 * Public catalog limiter (W15): moved OFF D1 onto the Workers Rate Limiting
 * binding — the D1 upsert was a WRITE on every public GET (Free plan:
 * 100k rows/day; one viral link exhausted it and a D1 error 429'd the whole
 * site). Edge counters add no D1 cost and no latency.
 *
 * Key = `cat:<ip>`. The docs advise against IP keys (shared NAT), but the
 * binding's counters are per-location and permissive; an abusive NAT shares
 * a 60/min window with neighbours only within one colo. Registration is
 * open (W11), so a stable per-user key does not exist for anonymous GETs.
 */
export async function checkCatalogRateLimit(identifier: string, env: Env): Promise<boolean> {
  const { rateLimit } = await import('./ratelimit');
  return rateLimit(env, `cat:${identifier}`, 60, 60);
}

/**
 * Upload limiter (W15): the burst dimension moved to the edge binding
 * (6/min — abuse brake), while the hourly (10/h) and daily (50/day) quotas
 * stay in D1: they are auth-gated (a JWT'd userId, never an anonymous IP),
 * low-volume, and need >60s windows the binding does not offer. D1 writes
 * here are bounded by the edge limiter itself.
 */
export async function checkUploadRateLimit(userId: string, env: Env): Promise<boolean> {
  const { rateLimit } = await import('./ratelimit');
  if (!await rateLimit(env, `up:${userId}`, 6, 60)) {
    return false;
  }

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

/**
 * Login limiter (W11/W15): the request-burst dimension (10/min per IP or
 * email) moved to the edge binding. The failure-counter lock (10 FAILED
 * attempts/hour, per email) stays in D1 — it must outlive a single edge
 * window and is only written by auth-gated, low-volume POSTs. Per-IP
 * callers prefix their identifier with "ip:"; per-email callers pass the
 * raw email.
 */
export async function checkLoginRateLimit(identifier: string, env: Env): Promise<boolean> {
  const { rateLimit } = await import('./ratelimit');
  if (!await rateLimit(env, `login:${identifier}`, 10, 60)) {
    return false;
  }

  const db = env.ZMBC_D1;
  const now = Math.floor(Date.now() / 1000);
  const hourStart = now - (now % 3600);

  // W11: a locked account is keyed on FAILED attempts only, so a victim's
  // own successful logins never trip it.
  const failAction = `login_fail:${identifier}`;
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
  return (
    name
      .split('')
      .filter(c => /[a-zA-Z0-9_\-.]/.test(c))
      .join('')
      // Collapse dot runs. `upload_complete` refuses any key containing `..`
      // or `//`, so a filename like `a..b.avi` used to mint a key that presign
      // happily signed and upload-complete then rejected — the upload could
      // never complete. Slashes are already stripped above, so `..` in the
      // stem could only ever come from interior dots in the name.
      .replace(/\.{2,}/g, '.')
      .replace(/\.+$/, '')
  );
}

/** `bytes` random bytes as lowercase hex — short ids that read cleanly in
 *  keys and URLs. Callers that need uniqueness check and retry. */
export function randomHex(bytes: number): string {
  return Array.from(crypto.getRandomValues(new Uint8Array(bytes)), (x) =>
    x.toString(16).padStart(2, '0')
  ).join('');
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

// upload-complete only range-reads the head (header + ZIDX), so this caps
// storage per upload, not Worker memory.
export const MAX_UPLOAD_BYTES = 1024 * 1024 * 1024;
export const MIN_FILE_SIZE = 1;
export const PRESIGN_TTL_SECS = 300;
/** How long after the PUT may START that upload-complete still accepts the
 *  grant. The presigned URL only bounds the start (PRESIGN_TTL_SECS); a
 *  1 GiB PUT on a slow link runs far past it. */
export const COMPLETE_WINDOW_SECS = 6 * 3600;

export const ALLOWED_CONTENT_TYPES = [
  'application/octet-stream', // .zmbc
  'image/avif',               // -thumbgrid.avif
];

export const DEFAULT_COLS = 8;
export const DEFAULT_CELL_W = 160;
export const DEFAULT_CELL_H = 120;