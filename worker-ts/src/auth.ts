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
  exp: number;
  admin?: boolean;
}

/// Get the JWT signing secret from environment.
/// In production, this MUST be set via `wrangler secret put JWT_SECRET`.
/// Returns error if not configured.
export function getJWTSecret(env: Env): string {
  const secret = env.JWT_SECRET;
  if (!secret) {
    throw new Error('JWT_SECRET not configured');
  }
  return secret;
}

/// Generate a cryptographically random CSRF token
function generateCSRFToken(): string {
  const arr = new Uint8Array(32);
  crypto.getRandomValues(arr);
  return base64urlEncode(arr);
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

/// CSRF token cookie name
const CSRF_COOKIE_NAME = 'zmbc-csrf-token';

/// Expected origins for CSRF validation (production + dev) — exact match only
function getAllowedOrigins(env: Env): string[] {
  const origins = [
    'https://lowres.stream',
    'https://www.lowres.stream',
  ];

  // Add dev origins if configured
  if (env.DEV_ORIGIN) {
    origins.push(env.DEV_ORIGIN);
  }
  // Localhost origins for development
  origins.push('http://localhost:5173');
  origins.push('http://127.0.0.1:5173');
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

  // Check expiration
  if (payload.exp) {
    const now = Math.floor(Date.now() / 1000);
    if (payload.exp < now) {
      throw new Error('token expired');
    }
  }

  return payload;
}

/// Verify CSRF token from request.
/// Checks both the cookie and header match, and validates Origin/Referer.
export function verifyCSRF(env: Env, req: Request): void {
  // Get CSRF token from cookie
  const cookieHeader = req.headers.get('Cookie') || '';
  const cookieToken = cookieTokenFromHeader(cookieHeader);

  // Get CSRF token from header
  const headerToken = req.headers.get('X-CSRF-Token');

  // Both must be present and match
  if (!cookieToken || !headerToken || cookieToken !== headerToken) {
    throw new Error('CSRF token missing or mismatch');
  }

  // Validate Origin/Referer headers
  verifyOrigin(env, req);
}

function cookieTokenFromHeader(cookie: string): string | null {
  const parts = cookie.split(';');
  for (const part of parts) {
    const trimmed = part.trim();
    if (trimmed.startsWith(`${CSRF_COOKIE_NAME}=`)) {
      return trimmed.slice(CSRF_COOKIE_NAME.length + 1);
    }
  }
  return null;
}

/// Verify Origin/Referer headers against allowed origins (exact match)
function verifyOrigin(env: Env, req: Request): void {
  const allowed = getAllowedOrigins(env);

  // Check Origin header first
  const origin = req.headers.get('Origin');
  if (origin && !isOriginAllowed(origin, allowed)) {
    throw new Error('Invalid Origin');
  }

  // Fallback to Referer
  const referer = req.headers.get('Referer');
  if (referer) {
    try {
      const url = new URL(referer);
      const refererOrigin = url.origin;
      if (!isOriginAllowed(refererOrigin, allowed)) {
        throw new Error('Invalid Referer');
      }
    } catch {
      // Invalid referer URL, skip
    }
  }
}

/// Build a Set-Cookie header for the CSRF token with secure flags
export function csrfCookieHeader(token: string): string {
  // Secure; HttpOnly; SameSite=Strict; Path=/; Max-Age=86400 (24h)
  return `${CSRF_COOKIE_NAME}=${token}; Secure; HttpOnly; SameSite=Strict; Path=/; Max-Age=86400`;
}

/// Issue a new CSRF token and return the cookie header
export function issueCSRFToken(): string {
  const token = generateCSRFToken();
  return csrfCookieHeader(token);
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