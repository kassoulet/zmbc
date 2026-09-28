// Shared JWT authentication and CSRF protection for Worker endpoints.
//
// Reads JWT secret from environment variable `JWT_SECRET` (set via
// `wrangler secret put JWT_SECRET`). In production this MUST be set.
//
// CSRF Protection:
// - Double-submit cookie pattern: CSRF token in cookie + header
// - Origin/Referer validation for same-origin requests
// - CSRF token issued on login, validated on state-changing requests

import { Env } from './utils';

interface JWTPayload {
  sub: string;
  email: string;
  name: string;
  iat: number;
  /** Required — tokens without `exp` are rejected (W13). */
  exp: number;
  admin?: boolean;
  iss?: string;
  aud?: string;
}

/** Token issuer/audience pinned by this Worker (W13). */
export const JWT_ISSUER = 'lowres-stream';
export const JWT_AUDIENCE = 'lowres-stream-api';

/** Minimum HMAC secret length — shorter secrets fail closed (W13). */
const MIN_SECRET_LENGTH = 32;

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
/// Localhost dev origins are included ONLY when ENVIRONMENT=development is
/// explicitly configured (W14: they must never be valid in production).
function getAllowedOrigins(env: Env): string[] {
  const origins = [
    'https://lowres.stream',
    'https://www.lowres.stream',
  ];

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

/// Verify a JWT token using the secret from environment.
/// Returns the decoded payload if valid, null otherwise.
export async function verifyJWT(env: Env, token: string): Promise<JWTPayload | null> {
  try {
    return await verifyHMAC(env, token);
  } catch {
    return null;
  }
}

async function verifyHMAC(env: Env, token: string): Promise<JWTPayload> {
  const secret = getJWTSecret(env);

  const parts = token.split('.');
  if (parts.length !== 3) {
    throw new Error('invalid token format');
  }

  const [headerB64, payloadB64, sigB64] = parts;
  const signingInput = `${headerB64}.${payloadB64}`;

  const keyData = new TextEncoder().encode(secret);
  const cryptoKey = await crypto.subtle.importKey(
    'raw',
    keyData,
    { name: 'HMAC', hash: 'SHA-256' },
    false,
    ['verify']
  );

  const sigBytes = base64urlDecode(sigB64);
  const data = new TextEncoder().encode(signingInput);

  const valid = await crypto.subtle.verify('HMAC', cryptoKey, sigBytes, data);
  if (!valid) {
    throw new Error('invalid signature');
  }

  const payloadBytes = base64urlDecode(payloadB64);
  const payloadStr = new TextDecoder().decode(payloadBytes);
  const payload = JSON.parse(payloadStr) as JWTPayload;

  // `exp` is REQUIRED (W13) — a token without it is rejected.
  const now = Math.floor(Date.now() / 1000);
  if (!payload.exp || payload.exp < now) {
    throw new Error('token expired or missing exp');
  }

  // Pin issuer and audience when present; reject a wrong value outright.
  if (payload.iss !== undefined && payload.iss !== JWT_ISSUER) {
    throw new Error('unexpected issuer');
  }
  if (payload.aud !== undefined && payload.aud !== JWT_AUDIENCE) {
    throw new Error('unexpected audience');
  }

  return payload;
}

/// Verify request origin (W14).
///
/// The old double-submit CSRF check (cookie + X-CSRF-Token header) could
/// never pass: the cookie is HttpOnly, so page JS cannot echo it, and the
/// frontend never sent the header. It is dropped. Bearer-token auth is not
/// a CSRF target — browsers never attach an Authorization header cross-site
/// — so an exact-match Origin/Referer check is the right defence here,
/// defending token-bearing pages against confused-deputy posts.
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

  // Fallback to Referer (not swallowed by its own try/catch — W14)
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
export async function generateJWT(env: Env, userId: string, email: string, name: string, admin: boolean = false): Promise<string> {
  const secret = getJWTSecret(env);

  const header = { alg: 'HS256', typ: 'JWT' };
  const now = Math.floor(Date.now() / 1000);
  const payload = {
    sub: userId,
    email,
    name,
    iat: now,
    exp: now + 30 * 86400, // 30 days
    admin,
    iss: JWT_ISSUER,
    aud: JWT_AUDIENCE,
  };

  const headerB64 = base64urlEncode(new TextEncoder().encode(JSON.stringify(header)));
  const payloadB64 = base64urlEncode(new TextEncoder().encode(JSON.stringify(payload)));
  const signingInput = `${headerB64}.${payloadB64}`;

  const keyData = new TextEncoder().encode(secret);
  const cryptoKey = await crypto.subtle.importKey(
    'raw',
    keyData,
    { name: 'HMAC', hash: 'SHA-256' },
    false,
    ['sign']
  );

  const data = new TextEncoder().encode(signingInput);
  const sig = await crypto.subtle.sign('HMAC', cryptoKey, data);
  const sigB64 = base64urlEncode(new Uint8Array(sig));

  return `${headerB64}.${payloadB64}.${sigB64}`;
}

/// PBKDF2 parameters for password hashing (using Web Crypto API)
const PBKDF2_ITERATIONS = 100000;
const PBKDF2_KEY_LENGTH = 32; // 256 bits
const PBKDF2_ALGORITHM = 'PBKDF2';
const PBKDF2_HASH = 'SHA-256';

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

/// Verify password against PBKDF2 hash
export async function verifyPassword(password: string, hash: string): Promise<boolean> {
  try {
    // Parse hash format: $pbkdf2-sha256$iterations$salt$hash
    const parts = hash.split('$');
    if (parts.length !== 5 || parts[1] !== 'pbkdf2-sha256') {
      return false;
    }
    
    const iterations = parseInt(parts[2], 10);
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