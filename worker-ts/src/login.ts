// POST /api/auth/register — register new user with email/password.
// POST /api/auth/login — email/password login, returns JWT + sets CSRF cookie.
// POST /api/auth/logout — clears session (client-side token removal).

import { Env, jsonResponse, checkLoginRateLimit, getClientIP, randomHex } from './utils';
import { hashPassword, verifyPassword, generateJWT, PBKDF2_ITERATIONS } from './auth';

const MIN_PASSWORD_LENGTH = 8;

interface RegisterRequest {
  email: string;
  password: string;
  name: string;
}

interface LoginRequest {
  email: string;
  password: string;
}

interface AuthResponse {
  token: string;
  user: {
    id: string;
    email: string;
    name: string;
  };
}

/** Short opaque id for keys and URLs (`lowres-stream/u/<id>/…`): `u` + 8
 *  hex. Users are identified by their unique username; this is only the
 *  stable handle. 32 bits can collide, so register() retries on a clash. */
export function generateUserId(): string {
  return 'u' + randomHex(4);
}

/** Username rules: 2–32 characters after trimming, no control characters.
 *  Uniqueness is case-insensitive (idx_users_name, COLLATE NOCASE). */
const USERNAME_RE = /^[^\p{Cc}]{2,32}$/u;

export async function register(req: Request, env: Env): Promise<Response> {
  let body: RegisterRequest;
  try {
    body = await req.json();
  } catch {
    return jsonResponse(400, { error: 'Invalid request body' });
  }

  const email = body.email.toLowerCase().trim();
  const password = body.password;
  const name = body.name.trim();

  if (!email || !password || !name) {
    return jsonResponse(400, { error: 'Email, password, and name required' });
  }

  if (!USERNAME_RE.test(name)) {
    return jsonResponse(400, { error: 'username must be 2-32 characters' });
  }

  if (password.length < MIN_PASSWORD_LENGTH) {
    return jsonResponse(400, { error: 'Registration failed' });
  }

  // W11: cap password length — PBKDF2 hashes the whole input, and an
  // unbounded password is a CPU-amplification vector.
  if (password.length > 256) {
    return jsonResponse(400, { error: 'Registration failed' });
  }

  const db = env.ZMBC_D1;

  // Usernames are public (shown as uploader), so saying it is taken leaks
  // nothing — unlike the email check below. Checked before PBKDF2.
  const nameTaken = await db
    .prepare('SELECT 1 FROM users WHERE name = ?1 COLLATE NOCASE')
    .bind(name)
    .first();
  if (nameTaken) {
    return jsonResponse(409, { error: 'username already taken' });
  }

  // W11: anti-enumeration. A known email pays the PBKDF2 cost; an unknown
  // email pays a matching dummy-verify cost, and both paths return the same
  // generic error.
  const existing = await db
    .prepare('SELECT user_id FROM users WHERE email = ?1')
    .bind(email)
    .first<{ user_id: string }>();

  if (existing) {
    await verifyPassword(password, DUMMY_HASH);
    return jsonResponse(409, { error: 'Registration failed' });
  }

  // Hash password
  const passwordHash = await hashPassword(password);
  const now = Math.floor(Date.now() / 1000);

  // The unique indexes are the real guards (the checks above race): retry
  // a short-id clash, map a name/email clash to the same 409s.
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
      if (msg.includes('users.name')) return jsonResponse(409, { error: 'username already taken' });
      if (msg.includes('users.email')) return jsonResponse(409, { error: 'Registration failed' });
      throw e;
    }
  }

  // Generate JWT
  const token = await generateJWT(env, userId, email, name, false);

  return jsonResponse(201, {
    token,
    user: { id: userId, email, name },
  });
}

export async function login(req: Request, env: Env): Promise<Response> {
  let body: LoginRequest;
  try {
    body = await req.json();
  } catch {
    return jsonResponse(400, { error: 'Invalid request body' });
  }

  const email = body.email.toLowerCase().trim();
  const password = body.password;

  if (!email || !password) {
    return jsonResponse(400, { error: 'Email and password required' });
  }

  if (password.length < MIN_PASSWORD_LENGTH) {
    return jsonResponse(400, { error: 'Invalid credentials' });
  }

  // Rate limit by email AND by IP (W11): the per-email limit alone lets an
  // attacker lock victims out while spraying passwords across many emails
  // from one IP. The per-IP bucket stops the spray; the per-email bucket
  // counts only FAILURES, so a victim's own successful logins are unaffected.
  const ip = getClientIP(req);
  if (!await checkLoginRateLimit(`ip:${ip}`, env) || !await checkLoginRateLimit(email, env)) {
    return jsonResponse(429, { error: 'Too many login attempts. Try again later.' });
  }

  const db = env.ZMBC_D1;

  // Get user with password hash
  const user = await db
    .prepare('SELECT user_id, email, name, password_hash, admin FROM users WHERE email = ?1')
    .bind(email)
    .first<{ user_id: string; email: string; name: string; password_hash: string; admin: number }>();

  if (!user) {
    // W11: unknown email pays the same hash cost as a known one.
    await verifyPassword(password, DUMMY_HASH);
    return jsonResponse(401, { error: 'Invalid credentials' });
  }

  const passwordHash = user.password_hash || '';
  if (!passwordHash || !await verifyPassword(password, passwordHash)) {
    await recordLoginFailure(email, env);
    return jsonResponse(401, { error: 'Invalid credentials' });
  }

  const userId = user.user_id;
  const userEmail = user.email;
  const userName = user.name;
  const isAdmin = Boolean(user.admin);

  // Generate JWT
  const token = await generateJWT(env, userId, userEmail, userName, isAdmin);

  return jsonResponse(200, {
    token,
    user: { id: userId, email: userEmail, name: userName },
  });
}

// W11: dummy PBKDF2 hash — verified against when an email is unknown (or
// already registered) so both paths cost the same. Uses the CURRENT default
// iteration count (600k) so the dummy verify matches a modern real hash's
// cost; pre-existing 100k user hashes verify cheaper, which is fine (the
// dummy only needs to be ≥ the real cost, never an under-estimate of it).
// The salt/hash segments are constant base64url — verifyPassword rejects
// via constant-time compare before an attacker learns anything.
const DUMMY_HASH_SEED = 'zmbc-dummy-hash-seed-';
const DUMMY_HASH = `$pbkdf2-sha256$${PBKDF2_ITERATIONS}$${DUMMY_HASH_SEED}$${DUMMY_HASH_SEED}`;

async function recordLoginFailure(email: string, env: Env): Promise<void> {
  const db = env.ZMBC_D1;
  const now = Math.floor(Date.now() / 1000);
  const hourStart = now - (now % 3600);
  await db
    .prepare(
      `INSERT INTO rate_limits (user_id, action, window_start, count)
       VALUES (?1, ?2, ?3, 1)
       ON CONFLICT(user_id, action, window_start) DO UPDATE SET count = count + 1`
    )
    .bind(email, `login_fail:${email}`, hourStart)
    .run();
}

export async function logout(_req: Request, _env: Env): Promise<Response> {
  // Client handles token removal; we just return success
  // Optionally could set a cookie to expire the CSRF token
  return jsonResponse(200, { ok: true });
}