// POST /api/auth/register — register new user with email/password.
// POST /api/auth/login — email/password login; sets the session cookie.
// POST /api/auth/logout — revokes every session and clears the cookie.
// GET  /api/auth/me — the caller's identity, for the SPA.

import { Env, jsonResponse, checkLoginRateLimit, checkRegisterRateLimit, recordLoginFailure, getClientIP, randomHex } from './utils';
import { readJsonObject } from './metadata';
import { hashPassword, verifyPassword, needsRehash, generateJWT, authenticate, verifyCSRF, sessionCookie, isAdminSession, PBKDF2_ITERATIONS } from './auth';
import { audit } from './audit';

const MIN_PASSWORD_LENGTH = 8;
/** RFC 5321 path limit. */
const MAX_EMAIL_LENGTH = 254;

interface RegisterRequest {
  email: string;
  password: string;
  name: string;
  /** Cloudflare Turnstile response; required when TURNSTILE_SECRET is set. */
  turnstile_token?: string;
}

/** One answer for a taken username AND a taken email, so register does
 *  not say which (an email can't be fully hidden without verification). */
const CONFLICT = 'username or email already in use';

let warnedNoTurnstile = false;

/** Verify a Turnstile token server-side. Fails closed: a missing token,
 *  a network error or a non-success answer all reject. No secret = no
 *  captcha (local dev), logged once per isolate. */
async function turnstileOk(token: unknown, req: Request, env: Env): Promise<boolean> {
  if (!env.TURNSTILE_SECRET) {
    if (!warnedNoTurnstile) console.warn('TURNSTILE_SECRET unset: register has no captcha');
    warnedNoTurnstile = true;
    return true;
  }
  // Tokens are at most 2048 characters (Turnstile docs).
  if (typeof token !== 'string' || !token || token.length > 2048) return false;
  const form = new URLSearchParams({ secret: env.TURNSTILE_SECRET, response: token });
  const ip = req.headers.get('CF-Connecting-IP');
  if (ip) form.set('remoteip', ip);
  try {
    const res = await fetch('https://challenges.cloudflare.com/turnstile/v0/siteverify', { method: 'POST', body: form });
    return ((await res.json()) as { success?: unknown }).success === true;
  } catch {
    return false;
  }
}

interface LoginRequest {
  email: string;
  password: string;
}

/** A signed-in answer: the user in the body, the JWT only in the HttpOnly
 *  cookie — page JS never sees it. */
function sessionResponse(env: Env, status: number, token: string, user: { id: string; email: string; name: string }): Response {
  const resp = jsonResponse(status, { user });
  resp.headers.append('Set-Cookie', sessionCookie(env, token));
  return resp;
}

/** A login or register from a foreign page (login CSRF) is refused. */
function foreignOrigin(env: Env, req: Request): Response | null {
  try {
    verifyCSRF(env, req);
    return null;
  } catch {
    return jsonResponse(403, { error: 'origin verification failed' });
  }
}

/** Short opaque id for keys and URLs (`lowres-stream/u/<id>/…`): `u` + 8
 *  hex. Users are identified by their unique username; this is only the
 *  stable handle. 32 bits can collide, so register() retries on a clash. */
export function generateUserId(): string {
  return 'u' + randomHex(4);
}

/** Username rules, applied after NFKC normalisation: 2–32
 *  characters; letters, marks, numbers, punctuation and symbols, with single
 *  inner spaces — no control/format characters (bidi overrides, zero-width
 *  joiners) and no exotic spaces. Uniqueness is case-insensitive
 *  (idx_users_name, COLLATE NOCASE). */
const USERNAME_RE = /^(?=.{2,32}$)[\p{L}\p{M}\p{N}\p{P}\p{S}]+(?: [\p{L}\p{M}\p{N}\p{P}\p{S}]+)*$/u;

/** Alphabets whose letters pass for one another ("Kassoulеt" with a
 *  Cyrillic е, "Кассоулет" with a Greek ο, Armenian օ, Cherokee Ꭺ). A name
 *  may use at most one of them; other scripts (kana, Han, Hangul…) may still
 *  sit beside it, and single-script names in any script stay allowed. */
const LOOKALIKE_SCRIPTS = [/\p{Script=Latin}/u, /\p{Script=Cyrillic}/u, /\p{Script=Greek}/u, /\p{Script=Armenian}/u, /\p{Script=Cherokee}/u];
function mixesConfusableScripts(name: string): boolean {
  return LOOKALIKE_SCRIPTS.filter((re) => re.test(name)).length > 1;
}

export async function register(req: Request, env: Env): Promise<Response> {
  const foreign = foreignOrigin(env, req);
  if (foreign) return foreign;

  const body = await readJsonObject<RegisterRequest>(req);
  if (body instanceof Response) return body;
  if (typeof body?.email !== 'string' || typeof body.password !== 'string' || typeof body.name !== 'string') {
    return jsonResponse(400, { error: 'Email, password, and name required' });
  }

  const email = body.email.toLowerCase().trim();
  const password = body.password;
  const name = body.name.normalize('NFKC').trim();

  if (!email || !password || !name) {
    return jsonResponse(400, { error: 'Email, password, and name required' });
  }
  if (email.length > MAX_EMAIL_LENGTH) {
    return jsonResponse(400, { error: 'Registration failed' });
  }

  if (!USERNAME_RE.test(name)) {
    return jsonResponse(400, {
      error: 'username must be 2-32 characters, without control characters or double spaces',
    });
  }
  if (mixesConfusableScripts(name)) {
    return jsonResponse(400, { error: 'username mixes look-alike alphabets (e.g. Latin and Cyrillic)' });
  }

  if (password.length < MIN_PASSWORD_LENGTH) {
    return jsonResponse(400, { error: 'Registration failed' });
  }

  // Cap password length — PBKDF2 hashes the whole input, and an
  // unbounded password is a CPU-amplification vector.
  if (password.length > 256) {
    return jsonResponse(400, { error: 'Registration failed' });
  }

  // Captcha before any DB lookup or PBKDF2.
  if (!await turnstileOk(body.turnstile_token, req, env)) {
    return jsonResponse(403, { error: 'captcha check failed, please try again' });
  }

  // Throttle per network (each account multiplies the upload quotas, and
  // each attempt costs a PBKDF2) — after the captcha, so bots that fail it
  // never write to D1. A session belonging to an admin is exempt (auth.ts
  // `isAdminSession`), so the operator creating accounts is not throttled;
  // an anonymous visitor, the caller this brake exists for, still is.
  if (!await isAdminSession(env, req) && !await checkRegisterRateLimit(getClientIP(req), env)) {
    return jsonResponse(429, { error: 'Too many registrations. Try again later.' });
  }

  const db = env.ZMBC_D1;

  // A taken username or email gets one generic
  // 409, after a dummy verify that costs what a new account's hashPassword
  // does, so neither status, body nor timing says which one (or that the
  // email exists).
  const taken = await db
    .prepare('SELECT 1 FROM users WHERE name = ?1 COLLATE NOCASE OR email = ?2')
    .bind(name, email)
    .first();
  if (taken) {
    await verifyPassword(password, DUMMY_HASH);
    return jsonResponse(409, { error: CONFLICT });
  }

  // Hash password
  const passwordHash = await hashPassword(password);
  const now = Math.floor(Date.now() / 1000);

  // The unique indexes are the real guards (the checks above race): retry
  // a short-id clash, map a name/email clash to the same 409.
  let userId = '';
  for (let attempt = 0; !userId; attempt++) {
    const candidate = generateUserId();
    try {
      await db
        .prepare(
          'INSERT INTO users (user_id, email, name, password_hash, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?5)'
        )
        .bind(candidate, email, name, passwordHash, now)
        .run();
      userId = candidate;
    } catch (e) {
      const msg = String((e as Error)?.message ?? e);
      if (msg.includes('users.user_id') && attempt < 4) continue;
      if (msg.includes('users.name') || msg.includes('users.email')) return jsonResponse(409, { error: CONFLICT });
      throw e;
    }
  }

  // An account creation is a modification of the catalog's own state.
  await audit(env, { action: 'account.register', actorId: userId });

  // Generate JWT
  const token = await generateJWT(env, userId, email, name, false, 0);

  return sessionResponse(env, 201, token, { id: userId, email, name });
}

export async function login(req: Request, env: Env): Promise<Response> {
  const foreign = foreignOrigin(env, req);
  if (foreign) return foreign;

  const body = await readJsonObject<LoginRequest>(req);
  if (body instanceof Response) return body;

  if (typeof body?.email !== 'string' || typeof body.password !== 'string') {
    return jsonResponse(400, { error: 'Email and password required' });
  }
  const email = body.email.toLowerCase().trim();
  const password = body.password;

  if (!email || !password) {
    return jsonResponse(400, { error: 'Email and password required' });
  }
  // Every failure writes D1 rows keyed by the email, so bound it (and
  // the password, which no account can exceed: register caps it at 256).
  if (email.length > MAX_EMAIL_LENGTH || password.length > 256) {
    return jsonResponse(400, { error: 'Invalid credentials' });
  }

  if (password.length < MIN_PASSWORD_LENGTH) {
    return jsonResponse(400, { error: 'Invalid credentials' });
  }

  // Bursts per network and per email; failure locks per (network, email)
  // pair, plus a high per-email ceiling (see checkLoginRateLimit).
  const ip = getClientIP(req);
  if (!await checkLoginRateLimit(ip, email, env)) {
    return jsonResponse(429, { error: 'Too many login attempts. Try again later.' });
  }

  const db = env.ZMBC_D1;

  // Get user with password hash
  const user = await db
    .prepare('SELECT user_id, email, name, password_hash, admin, token_version FROM users WHERE email = ?1')
    .bind(email)
    .first<{ user_id: string; email: string; name: string; password_hash: string; admin: number; token_version: number }>();

  if (!user) {
    // Unknown email pays the same hash cost as a known one, and is
    // counted like one (a lock must not reveal that an account exists).
    await verifyPassword(password, DUMMY_HASH);
    await recordLoginFailure(ip, email, env);
    return jsonResponse(401, { error: 'Invalid credentials' });
  }

  const passwordHash = user.password_hash || '';
  if (!passwordHash || !await verifyPassword(password, passwordHash)) {
    await recordLoginFailure(ip, email, env);
    return jsonResponse(401, { error: 'Invalid credentials' });
  }

  // Move a hash made at another cost to the current one, so it costs
  // the same as the dummy. Best effort — the login still succeeds.
  if (needsRehash(passwordHash)) {
    try {
      await db
        .prepare('UPDATE users SET password_hash = ?1 WHERE user_id = ?2')
        .bind(await hashPassword(password), user.user_id)
        .run();
    } catch (e) {
      console.error('login rehash failed', user.user_id, e);
    }
  }

  const userId = user.user_id;
  const userEmail = user.email;
  const userName = user.name;
  const isAdmin = Boolean(user.admin);

  // Generate JWT
  const token = await generateJWT(env, userId, userEmail, userName, isAdmin, Number(user.token_version ?? 0));

  return sessionResponse(env, 200, token, { id: userId, email: userEmail, name: userName });
}

// Dummy PBKDF2 hash — verified against when an email is unknown (or
// already registered) so both paths cost the same. Uses the CURRENT default
// iteration count so the dummy verify matches a current real hash's cost;
// older 600k hashes cost more until their owner's next login re-hashes them
// (`needsRehash`).
// Salt (16 B) and hash (32 B) MUST be valid base64url of the sizes
// hashPassword() emits — an undecodable segment makes verifyPassword bail
// out before PBKDF2 runs, which is exactly the timing oracle this exists to
// close. The bytes are random; no password matches them.
export const DUMMY_HASH =
  `$pbkdf2-sha256$${PBKDF2_ITERATIONS}$9GogeEUNuMGBsvBWpax0KA$SrAgjnkzT4RQKVWsMkWhUOUUSOb_7v8ycxyXQQ_Vatg`;

/** Log out everywhere: bump token_version, which revokes every
 *  outstanding token of this user, and clear the cookie. Idempotent
 *  for an already-dead token. */
export async function logout(req: Request, env: Env): Promise<Response> {
  const foreign = foreignOrigin(env, req);
  if (foreign) return foreign;
  const user = await authenticate(env, req);
  if (user) {
    await env.ZMBC_D1
      .prepare('UPDATE users SET token_version = token_version + 1, updated_at = ?2 WHERE user_id = ?1')
      .bind(user.sub, Math.floor(Date.now() / 1000))
      .run();
  }
  const resp = jsonResponse(200, { ok: true });
  resp.headers.append('Set-Cookie', sessionCookie(env, null));
  return resp;
}

/** The caller's identity: the SPA asks the server instead of decoding
 *  a token. Admin comes from D1, name/email from the signed JWT. A 401
 *  never clears the cookie: a cross-site link here arrives without the
 *  SameSite=Strict cookie, and clearing it would log the victim out. */
export async function me(req: Request, env: Env): Promise<Response> {
  const user = await authenticate(env, req);
  if (!user) return jsonResponse(401, { error: 'not signed in' });
  return jsonResponse(200, { id: user.sub, name: user.name, email: user.email, admin: user.isAdmin });
}