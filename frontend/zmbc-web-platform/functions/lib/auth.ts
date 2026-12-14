// Shared JWT authentication and CSRF protection for Worker endpoints.
//
// Reads JWT secret from environment variable `JWT_SECRET` (set via
// `wrangler secret put JWT_SECRET`). In production this MUST be set.
//
// Session transport: an HttpOnly `__Host-zmbc_session` cookie set by
// login/register, so page JS never holds the JWT. `Authorization: Bearer`
// still works for non-browser tooling.
//
// CSRF: the cookie is ambient, so it authenticates a state-changing request
// only when that request carries an allowlisted Origin — a missing Origin
// does not count (browsers always send it on a cross-origin fetch, and the
// SPA is cross-origin to the API). Every mutating route authenticates
// through `authenticate()`, so the rule cannot be forgotten per route;
// `verifyCSRF` additionally rejects a mismatching Origin/Referer.

import { Env } from './utils';

export interface JWTPayload {
  sub: string;
  email: string;
  name: string;
  iat: number;
  /** Required — tokens without `exp` are rejected. */
  exp: number;
  admin?: boolean;
  /** Required and pinned. */
  iss: string;
  aud: string;
  /** users.token_version at issue time; a bump revokes the token.
   *  Absent on tokens issued before revocation existed; they count as version 0. */
  tv?: number;
}

/** Session lifetime (was 30 days, with no way to revoke). */
const JWT_TTL_SECS = 7 * 86400;

/** Session cookie. `__Host-` forces Secure + Path=/ + no Domain, so it
 *  is host-only on api.lowres.stream. lowres.stream and api.lowres.stream
 *  are same-site, so SameSite=Strict still rides the SPA's credentialed
 *  fetches but never a cross-site request. */
export const SESSION_COOKIE = '__Host-zmbc_session';

/** The cookie name this environment uses. Dev is reached over plain HTTP on a
 *  LAN IP (not localhost), where a browser strips `Secure` and then rejects a
 *  `__Host-` cookie as "invalid prefix" — login would never persist. Dev
 *  therefore uses an unprefixed, non-Secure cookie; production always keeps
 *  the `__Host-` name. */
function sessionCookieName(env: Env): string {
  return env.ENVIRONMENT === 'development' ? 'zmbc_session' : SESSION_COOKIE;
}

/** `Set-Cookie` value carrying a session token; `null` clears it. */
export function sessionCookie(env: Env, token: string | null): string {
  const dev = env.ENVIRONMENT === 'development';
  const secure = dev ? '' : ' Secure;';
  return `${sessionCookieName(env)}=${token ?? ''}; Max-Age=${token ? JWT_TTL_SECS : 0}; Path=/;${secure} HttpOnly; SameSite=Strict`;
}

/** Token issuer/audience pinned by this Worker. */
export const JWT_ISSUER = 'lowres-stream';
export const JWT_AUDIENCE = 'lowres-stream-api';

/** Minimum HMAC secret length — shorter secrets fail closed. */
const MIN_SECRET_LENGTH = 32;

/** The placeholder hardcoded in the frontend's mock auth: long enough
 *  to pass the length check, but public — anyone could mint tokens. */
const KNOWN_PUBLIC_SECRET = 'zmbc-auth-secret-change-in-production';

/// Get the JWT signing secret from environment.
/// In production, this MUST be set via `wrangler secret put JWT_SECRET`.
/// Returns error if not configured or too short.
export function getJWTSecret(env: Env): string {
  const secret = env.JWT_SECRET;
  if (!secret) {
    throw new Error('JWT_SECRET not configured');
  }
  if (secret.length < MIN_SECRET_LENGTH) {
    throw new Error('JWT_SECRET too short (min 32 chars)');
  }
  if (secret === KNOWN_PUBLIC_SECRET) {
    throw new Error('JWT_SECRET is the public placeholder from the frontend source');
  }
  return secret;
}

/// Base64URL encode (no padding)
function base64urlEncode(bytes: Uint8Array): string {
  return btoa(String.fromCharCode(...bytes))
    .replace(/\+/g, '-')
    .replace(/\//g, '_')
    .replace(/=/g, '');
}

/// Base64URL decode
function base64urlDecode(str: string): Uint8Array {
  let s = str.replace(/-/g, '+').replace(/_/g, '/');
  while (s.length % 4) s += '=';
  const binary = atob(s);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i++) {
    bytes[i] = binary.charCodeAt(i);
  }
  return bytes;
}

/// Expected origins for origin validation — exact match only.
/// The deployment lists its site origins in `ALLOWED_ORIGINS` (comma-
/// separated, wrangler.toml [vars]); unset = no cross-origin browser request
/// is accepted. Localhost dev origins are included ONLY when
/// ENVIRONMENT=development is explicitly configured (they must never be valid
/// in production).
function getAllowedOrigins(env: Env): string[] {
  const origins = (env.ALLOWED_ORIGINS || '')
    .split(',')
    .map(o => o.trim().replace(/\/+$/, ''))
    .filter(o => o.length > 0);

  if (env.ENVIRONMENT === 'development') {
    if (env.DEV_ORIGIN) origins.push(env.DEV_ORIGIN);
    origins.push('http://localhost:5173');
    origins.push('http://127.0.0.1:5173');
  }
  return origins;
}

/// Check if an origin is exactly allowed (no prefix matching)
function isOriginAllowed(origin: string, allowed: string[]): boolean {
  return allowed.some(a => a === origin);
}

/** True when `origin` is on the origin allowlist — shared with CORS (index.ts). */
export function isAllowedOrigin(env: Env, origin: string | null): boolean {
  return !!origin && isOriginAllowed(origin, getAllowedOrigins(env));
}

/** The session token a request presents: the cookie — on an unsafe
 *  method only with an allowlisted Origin, see the header — else a Bearer
 *  header. */
function requestToken(env: Env, req: Request): string | null {
  const cookie = req.headers.get('Cookie') ?? '';
  const m = cookie.match(new RegExp(`(?:^|;\\s*)${sessionCookieName(env)}=([^;]+)`));
  const safe = req.method === 'GET' || req.method === 'HEAD';
  if (m && (safe || isAllowedOrigin(env, req.headers.get('Origin')))) return m[1];
  const header = req.headers.get('Authorization');
  return header?.startsWith('Bearer ') ? header.slice(7) : null;
}

/**
 * The caller of an authenticated route: a valid session JWT (cookie or
 * Bearer, see `requestToken`) whose user still
 * exists with the same token_version (logout and a deleted account
 * revoke every outstanding token). Returns the payload plus the user's
 * admin flag from D1 (never the JWT claim), or null.
 */
export async function authenticate(
  env: Env,
  req: Request
): Promise<(JWTPayload & { isAdmin: boolean }) | null> {
  const token = requestToken(env, req);
  if (!token) return null;
  const payload = await verifyJWT(env, token);
  if (!payload) return null;
  try {
    const row = await env.ZMBC_D1
      .prepare('SELECT admin, token_version FROM users WHERE user_id = ?1')
      .bind(payload.sub)
      .first<{ admin: number; token_version: number }>();
    if (!row || Number(row.token_version ?? 0) !== (payload.tv ?? 0)) return null;
    return { ...payload, isAdmin: Number(row.admin) === 1 };
  } catch (e) {
    // Log D1 errors for debugging \u2014 don't expose internals to the client
    console.error('[authenticate] D1 query failed:', e);
    return null;
  }
}

/**
 * True when the request carries a session whose account is an admin *right
 * now* — `users.admin`, read by `authenticate()`, never the JWT claim — so a
 * demoted admin loses the rate-limit exemption with the role.
 *
 * Anonymous requests (no cookie, no Bearer) answer false without touching
 * D1 or the crypto path, which is what lets the public catalog GET call this
 * for no cost: only the traffic that actually has a session pays a lookup.
 * Used to exempt admins from the limits in `utils.ts` where the caller of a
 * route is otherwise anonymous (catalog, registration).
 */
export async function isAdminSession(env: Env, req: Request): Promise<boolean> {
  if (!requestToken(env, req)) return false;
  const user = await authenticate(env, req);
  return user?.isAdmin === true;
}

export async function verifyJWT(env: Env, token: string): Promise<JWTPayload | null> {
  try {
    return await verifyHMAC(env, token);
  } catch {
    return null;
  }
}

/** The imported HMAC key, cached per isolate (was re-imported on every
 *  sign and verify). Keyed by the secret so a rotated secret re-imports. */
let hmacKey: { secret: string; key: Promise<CryptoKey> } | null = null;
function jwtKey(secret: string): Promise<CryptoKey> {
  if (hmacKey?.secret !== secret) {
    const key = crypto.subtle.importKey(
      'raw',
      new TextEncoder().encode(secret),
      { name: 'HMAC', hash: 'SHA-256' },
      false,
      ['sign', 'verify']
    );
    hmacKey = { secret, key };
  }
  return hmacKey.key;
}

async function verifyHMAC(env: Env, token: string): Promise<JWTPayload> {
  const secret = getJWTSecret(env);

  const parts = token.split('.');
  if (parts.length !== 3) {
    throw new Error('invalid token format');
  }

  const [headerB64, payloadB64, sigB64] = parts;
  const signingInput = `${headerB64}.${payloadB64}`;

  const cryptoKey = await jwtKey(secret);

  const sigBytes = base64urlDecode(sigB64);
  const data = new TextEncoder().encode(signingInput);

  const valid = await crypto.subtle.verify('HMAC', cryptoKey, sigBytes, data);
  if (!valid) {
    throw new Error('invalid signature');
  }

  const payloadBytes = base64urlDecode(payloadB64);
  const payloadStr = new TextDecoder().decode(payloadBytes);
  const payload = JSON.parse(payloadStr) as JWTPayload;

  // `exp` is REQUIRED — a token without it is rejected.
  const now = Math.floor(Date.now() / 1000);
  if (!payload.exp || payload.exp < now) {
    throw new Error('token expired or missing exp');
  }

  // Issuer and audience are required and pinned.
  if (payload.iss !== JWT_ISSUER || payload.aud !== JWT_AUDIENCE) {
    throw new Error('unexpected issuer or audience');
  }

  return payload;
}

/// Verify request origin.
///
/// An exact-match Origin/Referer check. With the session in a cookie
/// the request-level half of the CSRF rule lives in `authenticate()` (a
/// cookie authenticates a mutation only with an allowlisted Origin); this
/// rejects a mismatching header on any request, Bearer ones included.
export function verifyCSRF(env: Env, req: Request): void {
  verifyOrigin(env, req);
}

/// Verify Origin/Referer headers against allowed origins (exact match).
/// A request with neither header passes (non-browser clients); a mismatching
/// header is rejected.
function verifyOrigin(env: Env, req: Request): void {
  const allowed = getAllowedOrigins(env);

  // Check Origin header first
  const origin = req.headers.get('Origin');
  if (origin && !isOriginAllowed(origin, allowed)) {
    throw new Error('Invalid Origin');
  }

  // Fallback to Referer (not swallowed by its own try/catch)
  const referer = req.headers.get('Referer');
  if (referer) {
    let refererOrigin = '';
    try {
      refererOrigin = new URL(referer).origin;
    } catch {
      throw new Error('Invalid Referer');
    }
    if (!isOriginAllowed(refererOrigin, allowed)) {
      throw new Error('Invalid Referer');
    }
  }
}

/// Generate a JWT token for a user
export async function generateJWT(
  env: Env,
  userId: string,
  email: string,
  name: string,
  admin: boolean = false,
  tokenVersion: number = 0
): Promise<string> {
  const secret = getJWTSecret(env);

  const header = { alg: 'HS256', typ: 'JWT' };
  const now = Math.floor(Date.now() / 1000);
  const payload = {
    sub: userId,
    email,
    name,
    iat: now,
    exp: now + JWT_TTL_SECS,
    admin,
    tv: tokenVersion,
    iss: JWT_ISSUER,
    aud: JWT_AUDIENCE,
  };

  const headerB64 = base64urlEncode(new TextEncoder().encode(JSON.stringify(header)));
  const payloadB64 = base64urlEncode(new TextEncoder().encode(JSON.stringify(payload)));
  const signingInput = `${headerB64}.${payloadB64}`;

  const cryptoKey = await jwtKey(secret);

  const data = new TextEncoder().encode(signingInput);
  const sig = await crypto.subtle.sign('HMAC', cryptoKey, data);
  const sigB64 = base64urlEncode(new Uint8Array(sig));

  return `${headerB64}.${payloadB64}.${sigB64}`;
}

/// PBKDF2 parameters for password hashing (using Web Crypto API)
///
/// 100k iterations — Cloudflare's own guidance for
/// Workers, and a fraction of the Free plan's 10 ms CPU budget (600k measured
/// ~66 ms locally). The site is not a high-value target; the per-network and
/// per-email login limits bound online guessing far more than the
/// iteration count does. The count is stored IN the hash string and
/// `verifyPassword` honours it, so older 600k hashes keep verifying; login
/// re-hashes them at this cost (`needsRehash`) so every account converges
/// on the dummy hash's cost (timing parity for the anti-enumeration dummy verify).
export const PBKDF2_ITERATIONS = 100_000;
const PBKDF2_KEY_LENGTH = 32; // 256 bits
const PBKDF2_ALGORITHM = 'PBKDF2';
const PBKDF2_HASH = 'SHA-256';

/// Floor for a stored hash's iteration count. login.ts DUMMY_HASH follows
/// PBKDF2_ITERATIONS, so the anti-enumeration dummy verify always
/// costs the current default.
export const PBKDF2_MIN_ITERATIONS = 10_000;

/// Hash password using PBKDF2 (Web Crypto API - works in Cloudflare Workers)
export async function hashPassword(password: string): Promise<string> {
  const salt = crypto.getRandomValues(new Uint8Array(16));
  const encoder = new TextEncoder();
  const keyMaterial = await crypto.subtle.importKey(
    'raw',
    encoder.encode(password),
    PBKDF2_ALGORITHM,
    false,
    ['deriveBits']
  );
  const derivedBits = await crypto.subtle.deriveBits(
    {
      name: PBKDF2_ALGORITHM,
      salt,
      iterations: PBKDF2_ITERATIONS,
      hash: PBKDF2_HASH,
    },
    keyMaterial,
    PBKDF2_KEY_LENGTH * 8
  );
  
  // Format: $pbkdf2-sha256$iterations$salt$hash (all base64url)
  const saltB64 = base64urlEncode(salt);
  const hashB64 = base64urlEncode(new Uint8Array(derivedBits));
  return `$pbkdf2-sha256$${PBKDF2_ITERATIONS}$${saltB64}$${hashB64}`;
}

/// True when a stored hash uses another iteration count than the current
/// default — login re-hashes it after a successful verify.
export function needsRehash(hash: string): boolean {
  return hash.split('$')[2] !== String(PBKDF2_ITERATIONS);
}

/// Verify password against PBKDF2 hash.
/// The hash's own iteration count is honoured, but bounded —
/// a malicious record claiming 2**31 iterations would otherwise turn any
/// login attempt into a CPU-amplification DoS against our own Worker.
export async function verifyPassword(password: string, hash: string): Promise<boolean> {
  try {
    // Parse hash format: $pbkdf2-sha256$iterations$salt$hash
    const parts = hash.split('$');
    if (parts.length !== 5 || parts[1] !== 'pbkdf2-sha256') {
      return false;
    }
    
    const iterations = parseInt(parts[2], 10);
    if (!Number.isFinite(iterations) || iterations < PBKDF2_MIN_ITERATIONS || iterations > 2_000_000) {
      return false;
    }
    const salt = base64urlDecode(parts[3]);
    const expectedHash = base64urlDecode(parts[4]);
    
    const encoder = new TextEncoder();
    const keyMaterial = await crypto.subtle.importKey(
      'raw',
      encoder.encode(password),
      PBKDF2_ALGORITHM,
      false,
      ['deriveBits']
    );
    const derivedBits = await crypto.subtle.deriveBits(
      {
        name: PBKDF2_ALGORITHM,
        salt,
        iterations,
        hash: PBKDF2_HASH,
      },
      keyMaterial,
      expectedHash.length * 8
    );
    
    const derivedHash = new Uint8Array(derivedBits);
    // Constant-time comparison
    if (derivedHash.length !== expectedHash.length) return false;
    let diff = 0;
    for (let i = 0; i < derivedHash.length; i++) {
      diff |= derivedHash[i] ^ expectedHash[i];
    }
    return diff === 0;
  } catch {
    return false;
  }
}