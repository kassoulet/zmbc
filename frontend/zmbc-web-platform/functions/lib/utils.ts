// Shared utilities for the worker

export interface Env {
  ZMBC_BUCKET: R2Bucket;
  ZMBC_D1: D1Database;
  JWT_SECRET: string;
  R2_ACCESS_KEY_ID: string;
  R2_SECRET_ACCESS_KEY: string;
  R2_REGION: string;
  /** The object store as the **browser** reaches it — the host presigned PUT
   *  URLs name, so it has to resolve on the client, not necessarily here. */
  R2_ENDPOINT: string;
  /** The same store as **this Worker** reaches it (local development only).
   *  The dev stack runs RustFS on the Worker's own machine, while the browser
   *  may know the server under a name only it can resolve (a `.local` alias, a
   *  client-side hosts entry). Such a name can fail this host's
   *  `getaddrinfo()` — which used to turn every `upload-complete` into a 500
   *  and the browser's PUT into a network error. Unset = use `R2_ENDPOINT`
   *  for both, as a single-endpoint deployment (R2) does. */
  R2_ENDPOINT_INTERNAL?: string;
  R2_PREFIX: string;
  /** R2 bucket name, used for the presigned-PUT host/path. */
  R2_BUCKET_NAME?: string;
  /** `"1"` = publish an upload with a server-side COPY over the bucket's S3
   *  endpoint instead of streaming it through the Worker (s3.ts
   *  `publishCopy`). Set in wrangler.toml; unset keeps the streaming path. */
  R2_SERVER_SIDE_COPY?: string;
  /** Public CDN URL for media (e.g. https://media.lowres.stream).
   *  Must match the frontend's ZMBC_MEDIA_BASE_URL for consistent slug hashing. */
  R2_PUBLIC_URL?: string;
  /** Workers Rate Limiting binding — optional; dev falls back to
   *  in-isolate windows. See ratelimit.ts. */
  RATE_LIMITER?: EdgeLimiter;
  /** Per-policy limiters: a binding's limit is fixed in wrangler.toml,
   *  so login (10/min), upload (6/min) and register (3/min) each need one. */
  LOGIN_LIMITER?: EdgeLimiter;
  UPLOAD_LIMITER?: EdgeLimiter;
  REGISTER_LIMITER?: EdgeLimiter;
  DEV_ORIGIN: string;
  /** Set to "development" to allow localhost origins. */
  ENVIRONMENT?: string;
  /** Daily operator digest mail (report.ts): send_email binding + its
   *  verified destination. Unset = report stored in D1 only. */
  DIGEST_EMAIL?: SendEmail;
  DIGEST_FROM?: string;
  DIGEST_TO?: string;
  /** Cloudflare Turnstile secret (`wrangler secret put
   *  TURNSTILE_SECRET`). Set = register requires a valid token; unset =
   *  no captcha (local dev). */
  TURNSTILE_SECRET?: string;
}

interface EdgeLimiter {
  limit(cfg: { key: string }): Promise<{ success: boolean }>;
}

/** Rate-limit identity of a client: the address for IPv4, the /64 for IPv6
 *  (one subscriber owns a whole /64, so per-/128 keys are free to rotate). */
export function ipKey(ip: string): string {
  return ip.includes(':') ? ip.split(':').slice(0, 4).join(':') + '::/64' : ip;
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

/**
 * Admin exemption from the per-user limits.
 *
 * The flag is the one `authenticate()` reads from `users.admin` on this very
 * request — never the JWT's `admin` claim, which a demoted admin would still
 * carry — so a moderator can upload without meeting a quota and loses the
 * exemption the moment the role does. Only the identity-keyed limits can be
 * exempted this way; the anonymous ones (catalog, login, register) have no
 * authenticated caller to check, and deliberately keep applying to everyone
 * (see their comments).
 */

/**
 * Public catalog limiter: moved OFF D1 onto the Workers Rate Limiting
 * binding — the D1 upsert was a WRITE on every public GET (Free plan:
 * 100k rows/day; one viral link exhausted it and a D1 error 429'd the whole
 * site). Edge counters add no D1 cost and no latency.
 *
 * Key = `cat:<ip>`. The docs advise against IP keys (shared NAT), but the
 * binding's counters are per-location and permissive; an abusive NAT shares
 * a 60/min window with neighbours only within one colo. Registration is
 * open, so a stable per-user key does not exist for anonymous GETs.
 */
export async function checkCatalogRateLimit(identifier: string, env: Env): Promise<boolean> {
  const { rateLimit } = await import('./ratelimit');
  return rateLimit(env, `cat:${ipKey(identifier)}`, 60, 60);
}

/** Hourly upload quota, per user (D1 `rate_limits`). */
export const UPLOAD_HOURLY_LIMIT = 10;
/** Daily upload quota, per user (D1 `rate_limits`). */
export const UPLOAD_DAILY_LIMIT = 50;

/**
 * Upload limiter: the burst dimension moved to the edge binding
 * (6/min — abuse brake), while the hourly (10/h) and daily (50/day) quotas
 * stay in D1: they are auth-gated (a JWT'd userId, never an anonymous IP),
 * low-volume, and need >60s windows the binding does not offer. D1 writes
 * here are bounded by the edge limiter itself.
 *
 * This is the ENFORCING check: it spends one unit of each window. The portal's
 * pre-flight (`checkUploadQuota` below) must not call it.
 *
 * An admin (`isAdmin`, from `authenticate()`) is exempt: no edge counter is
 * spent and no `rate_limits` row is written, so an operator re-uploading a
 * batch never waits out a window.
 */
export async function checkUploadRateLimit(
  userId: string,
  env: Env,
  isAdmin: boolean = false
): Promise<boolean> {
  if (isAdmin) return true;
  const { rateLimit } = await import('./ratelimit');
  if (!await rateLimit(env, `up:${userId}`, 6, 60, 'UPLOAD_LIMITER')) {
    return false;
  }

  const db = env.ZMBC_D1;
  const now = Math.floor(Date.now() / 1000);
  const hourStart = now - (now % 3600);
  const dayStart = now - (now % 86400);

  // Check hourly limit
  try {
    const hourly = await db
      .prepare(
        `INSERT INTO rate_limits (user_id, action, window_start, count)
         VALUES (?1, 'upload', ?2, 1)
         ON CONFLICT(user_id, action, window_start) DO UPDATE SET count = count + 1
         RETURNING count`
      )
      .bind(userId, hourStart)
      .first<{ count: number }>();

    if (hourly?.count !== undefined && hourly.count > UPLOAD_HOURLY_LIMIT) {
      return false;
    }
  } catch (e) {
    console.error('[checkUploadRateLimit] D1 hourly query failed:', e);
    return false;
  }
  // Auth-gated: on D1 error this fails closed (fall through to return true
  // only on the success path).

  // Check daily limit
  try {
    const daily = await db
      .prepare(
        `INSERT INTO rate_limits (user_id, action, window_start, count)
         VALUES (?1, 'upload_daily', ?2, 1)
         ON CONFLICT(user_id, action, window_start) DO UPDATE SET count = count + 1
         RETURNING count`
      )
      .bind(userId, dayStart)
      .first<{ count: number }>();

    if (daily?.count !== undefined && daily.count > UPLOAD_DAILY_LIMIT) {
      return false;
    }
  } catch (e) {
    console.error('[checkUploadRateLimit] D1 daily query failed:', e);
    return false;
  }

  return true;
}

/** What the portal's pre-flight reports: whether the NEXT upload would be
 *  refused, and when the exhausted window rolls over. */
export interface UploadQuotaState {
  allowed: boolean;
  /** The exhausted window, when one is. */
  window?: 'hour' | 'day';
  /** Seconds until that window rolls over. 0 when allowed. */
  retry_after: number;
}

/**
 * READ-ONLY upload quota check for the portal's pre-flight
 * (`POST /api/auth/upload-ok`).
 *
 * The portal calls this before it spends time on an encode or starts the PUT
 * of a large file, so a user who is out of quota is told then rather than
 * after the work is finished. It therefore must not spend a unit of the quota
 * it reports on — which is exactly what `checkUploadRateLimit` does (its
 * upserts increment). Counting a pre-flight against the limits would halve
 * every quota and make "am I allowed to start?" change the answer.
 *
 * The burst dimension (`UPLOAD_LIMITER`, 6/min) cannot be peeked: calling the
 * edge binding is what increments it. It is left to the presign call, which
 * happens before the file body is sent, so a burst refusal still lands before
 * the upload rather than at upload-complete.
 *
 * Advisory by design: a D1 error allows the upload to proceed, because presign
 * is the enforcing check and fails closed there.
 *
 * An admin is exempt exactly as in `checkUploadRateLimit`, so the pre-flight
 * cannot refuse a start the presign would have allowed.
 */
export async function checkUploadQuota(
  userId: string,
  env: Env,
  isAdmin: boolean = false
): Promise<UploadQuotaState> {
  if (isAdmin) return { allowed: true, retry_after: 0 };

  const now = Math.floor(Date.now() / 1000);
  const hourStart = now - (now % 3600);
  const dayStart = now - (now % 86400);

  let rows: { action: string; count: number; window_start: number }[];
  try {
    const res = await env.ZMBC_D1
      .prepare(
        `SELECT action, count, window_start FROM rate_limits
          WHERE user_id = ?1 AND window_start IN (?2, ?3)
            AND action IN ('upload', 'upload_daily')`
      )
      .bind(userId, hourStart, dayStart)
      .all<{ action: string; count: number; window_start: number }>();
    rows = res.results ?? [];
  } catch (e) {
    console.error('[checkUploadQuota] D1 read failed:', e);
    return { allowed: true, retry_after: 0 };
  }

  // The stored count is the number of uploads already allowed in the window;
  // the next one is refused once that reaches the limit (checkUploadRateLimit
  // refuses when the incremented count exceeds it).
  const countOf = (action: string, windowStart: number): number =>
    rows.find((r) => r.action === action && Number(r.window_start) === windowStart)?.count ?? 0;

  const overHour = countOf('upload', hourStart) >= UPLOAD_HOURLY_LIMIT;
  const overDay = countOf('upload_daily', dayStart) >= UPLOAD_DAILY_LIMIT;
  if (!overHour && !overDay) return { allowed: true, retry_after: 0 };

  // Whichever exhausted window is slower to reset is when uploads resume.
  const hourReset = hourStart + 3600 - now;
  const dayReset = dayStart + 86400 - now;
  return overDay
    ? { allowed: false, window: 'day', retry_after: dayReset }
    : { allowed: false, window: 'hour', retry_after: hourReset };
}

/**
 * Login limiter. Burst: 10/min per network and per email
 * at the edge (LOGIN_LIMITER). Failure locks in D1, hourly:
 * - 10 failures for one (network, email) pair locks that pair only — an
 *   attacker elsewhere can no longer lock a victim out;
 * - 200 failures for one email from anywhere locks it (distributed spray).
 * Failures are recorded for unknown emails too, so a lock reveals nothing.
 *
 * Deliberately NOT exempt for admins: the caller's identity is only known
 * after the password verifies, so exempting the admin account would mean
 * exempting every guess at its password — the one account worth brute-forcing.
 */
export async function checkLoginRateLimit(ip: string, email: string, env: Env): Promise<boolean> {
  const { rateLimit } = await import('./ratelimit');
  const net = ipKey(ip);
  if (
    !await rateLimit(env, `login:ip:${net}`, 10, 60, 'LOGIN_LIMITER') ||
    !await rateLimit(env, `login:${email}`, 10, 60, 'LOGIN_LIMITER')
  ) {
    return false;
  }
  const now = Math.floor(Date.now() / 1000);
  const { results } = await env.ZMBC_D1
    .prepare(
      `SELECT action, count FROM rate_limits
        WHERE user_id = ?1 AND window_start = ?2 AND action IN (?3, 'login_fail:*')`
    )
    .bind(email, now - (now % 3600), `login_fail:${net}`)
    .all<{ action: string; count: number }>();
  for (const r of results ?? []) {
    if (r.action === 'login_fail:*' ? r.count >= 200 : r.count >= 10) return false;
  }
  return true;
}

/** Count one failed login against its (network, email) pair and the email. */
export async function recordLoginFailure(ip: string, email: string, env: Env): Promise<void> {
  const now = Math.floor(Date.now() / 1000);
  const db = env.ZMBC_D1;
  const upsert = `INSERT INTO rate_limits (user_id, action, window_start, count)
                  VALUES (?1, ?2, ?3, 1)
                  ON CONFLICT(user_id, action, window_start) DO UPDATE SET count = count + 1`;
  const hour = now - (now % 3600);
  await db.batch([
    db.prepare(upsert).bind(email, `login_fail:${ipKey(ip)}`, hour),
    db.prepare(upsert).bind(email, 'login_fail:*', hour),
  ]);
}

/**
 * Registration limiter: 3/min per network at the edge, 5/hour per
 * network in D1. Bounds account farming (each account multiplies the
 * upload quotas) and the 409-vs-201 email probe rate.
 *
 * Not exempt for admins: registering is how an anonymous visitor becomes an
 * account, so there is no admin identity to check yet.
 */
export async function checkRegisterRateLimit(ip: string, env: Env): Promise<boolean> {
  const { rateLimit } = await import('./ratelimit');
  const net = ipKey(ip);
  if (!await rateLimit(env, `reg:${net}`, 3, 60, 'REGISTER_LIMITER')) return false;
  const now = Math.floor(Date.now() / 1000);
  const row = await env.ZMBC_D1
    .prepare(
      `INSERT INTO rate_limits (user_id, action, window_start, count)
       VALUES (?1, 'register', ?2, 1)
       ON CONFLICT(user_id, action, window_start) DO UPDATE SET count = count + 1
       RETURNING count`
    )
    .bind(`ip:${net}`, now - (now % 3600))
    .first<{ count: number }>();
  return !(row && row.count > 5);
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

/**
 * Where a presigned PUT really lands: the client's handle is the final
 * key `<prefix>u/<user>/<file>`, but its URL writes `<prefix>incoming/
 * <user>/<file>`. upload-complete validates the staged object and copies
 * exactly that version to the final key, for which no URL ever existed — so
 * a re-PUT through a still-valid URL can only touch staging.
 */
export function stagingKey(finalKey: string, prefix: string): string {
  const userSpace = `${prefix}u/`;
  return finalKey.startsWith(userSpace) ? `${prefix}incoming/${finalKey.slice(userSpace.length)}` : finalKey;
}

/** Thumbgrid AVIFs are a few hundred KB; this bounds the companion PUT. */
export const MAX_THUMBGRID_BYTES = 16 * 1024 * 1024;

/** Card posters (`<stem>.thumb.avif`, 320×240) measure 15–55 KB;
 *  a poster near this cap is not a poster. */
export const MAX_POSTER_BYTES = 256 * 1024;

/** Bucket key of a video's browse-card poster (`.zmbc` or AV1 `.mkv`). */
export function posterKey(videoKey: string): string {
  return `${videoKey.replace(/\.(zmbc|mkv)$/, '')}.thumb.avif`;
}

/** The client-written encoding report (`<stem>.report.json`) is a few KB per
 *  hundred GOPs; a megabyte-scale one is not a report. */
export const MAX_REPORT_BYTES = 4 * 1024 * 1024;

/** `Cache-Control` every media object is stored with. A day bounds how long a
 *  browser may still hold Range responses of the old bytes (per-GOP CRC-32C
 *  catches a mix), while replays stay free. It is a SIGNED header on the
 *  presigned PUT (presign.ts): the browser writes the object at its final key,
 *  so this metadata can only be set there. */
export const MEDIA_CACHE_CONTROL = 'public, max-age=86400';

/** Bucket key of a video's encoding report — `<stem>.report.json` beside the
 *  video, so a `.zmbc` and its AV1 rendition do not share one. */
export function reportKey(videoKey: string): string {
  return `${videoKey.replace(/\.(zmbc|mkv)$/, '')}.report.json`;
}

export function sanitizeStem(name: string): string {
  const sanitized = sanitizeFilename(name);
  // The video extension is added back by the caller (`<stem>.zmbc` or
  // `<stem>.mkv`), so drop whichever one the upload carried.
  // 200 keeps `<prefix>u/<user>/<6hex>-<stem>.thumbgrid.avif` far under R2's
  // 1024-byte key limit.
  return sanitized.replace(/\.(zmbc|mkv)$/, '').slice(0, 200).replace(/\.+$/, '');
}

/** The video formats the upload path accepts, and the exact content type
 *  each one is signed with (the presigned PUT covers it, so a client cannot
 *  send one format's bytes under the other's name). */
export const VIDEO_KINDS = {
  '.zmbc': 'application/octet-stream',
  '.mkv': 'video/x-matroska',
} as const;

/** Content type a retained source capture (`<stem>-source.avi`) is signed and
 *  stored with. A sidecar, not a video kind: nothing serves it to a reader. */
export const SOURCE_AVI_CONTENT_TYPE = 'video/x-msvideo';

/** A retained source may be as large as the upload page will transcode — its
 *  2 GiB cap — rather than the 1 GiB cap on the rendition it produced: the
 *  capture is the bigger object by construction. */
export const MAX_SOURCE_AVI_BYTES = 2 * 1024 * 1024 * 1024;

/** Parts one joined upload may retain (the upload page's multi-file join). */
export const MAX_SOURCE_PARTS = 32;

/**
 * Bucket key of a retained source capture beside `videoKey`:
 * `<stem>-source.avi` for a single capture, `<stem>-source-<part>.avi` when
 * several were joined into one video (`part` is 1-based). Derived from the
 * video key only, so a client cannot name an object.
 */
export function sourceAviKey(videoKey: string, part = 1, parts = 1): string {
  const stem = videoKey.replace(/\.(zmbc|mkv)$/, '');
  return parts > 1 ? `${stem}-source-${part}.avi` : `${stem}-source.avi`;
}

/** The `-source…avi` suffix `key` carries beside `stem`, or null when it is not
 *  a retained source of that video. */
export function sourceSuffix(key: string, stem: string): string | null {
  if (!key.startsWith(stem)) return null;
  const suffix = key.slice(stem.length);
  return /^-source(?:-\d+)?\.avi$/.test(suffix) ? suffix : null;
}

/** The video extension of an uploaded filename, defaulting to `.zmbc`. */
export function videoExtension(filename: string): keyof typeof VIDEO_KINDS {
  return filename.toLowerCase().endsWith('.mkv') ? '.mkv' : '.zmbc';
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

const BASE62 = '0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz';

/** Generate a collision-resistant short ID (base62, 8 chars ~ 218 trillion combos).
 *  Uses crypto.randomBytes for entropy, loops on theoretical collision. */
export async function generateShortId(env: Env): Promise<string> {
  const db = env.ZMBC_D1;
  for (let attempt = 0; attempt < 5; attempt++) {
    const bytes = new Uint8Array(6); // 6 bytes = 48 bits
    crypto.getRandomValues(bytes);
    let n = 0n;
    for (const b of bytes) n = (n << 8n) | BigInt(b);
    let id = '';
    for (let i = 0; i < 8; i++) {
      id = BASE62[Number(n % 62n)] + id;
      n /= 62n;
    }
    // Check uniqueness
    const exists = await db.prepare('SELECT 1 FROM catalog WHERE short_id = ?1').bind(id).first();
    if (!exists) return id;
  }
  // Fallback: longer ID
  const bytes = new Uint8Array(8);
  crypto.getRandomValues(bytes);
  let n = 0n;
  for (const b of bytes) n = (n << 8n) | BigInt(b);
  let id = '';
  while (n > 0n) {
    id = BASE62[Number(n % 62n)] + id;
    n /= 62n;
  }
  return id;
}
