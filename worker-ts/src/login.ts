// POST /api/auth/register — register new user with email/password.
// POST /api/auth/login — email/password login, returns JWT + sets CSRF cookie.
// POST /api/auth/logout — clears session (client-side token removal).

import { Env, jsonResponse, checkLoginRateLimit } from './utils';
import { hashPassword, verifyPassword, generateJWT, issueCSRFToken } from './auth';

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

function generateUserId(): string {
  // Simple UUID v4 generation
  return 'user_' + crypto.randomUUID().replace(/-/g, '');
}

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

  if (password.length < MIN_PASSWORD_LENGTH) {
    return jsonResponse(400, { error: 'Password too short' });
  }

  const db = env.ZMBC_D1;

  // Check if user already exists
  const existing = await db
    .prepare('SELECT user_id FROM users WHERE email = ?1')
    .bind(email)
    .first<{ user_id: string }>();

  if (existing) {
    return jsonResponse(409, { error: 'Email already registered' });
  }

  // Hash password
  const passwordHash = await hashPassword(password);
  const userId = generateUserId();
  const now = Math.floor(Date.now() / 1000);

  // Create user with password hash
  await db
    .prepare(
      'INSERT INTO users (user_id, email, name, password_hash, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?5)'
    )
    .bind(userId, email, name, passwordHash, now)
    .run();

  // Generate JWT
  const token = await generateJWT(env, userId, email, name, false);

  // Issue CSRF token
  const csrfCookie = issueCSRFToken();

  const response = jsonResponse(201, {
    token,
    user: { id: userId, email, name },
  });
  response.headers.set('Set-Cookie', csrfCookie);
  return response;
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

  // Rate limit by email
  if (!await checkLoginRateLimit(email, env)) {
    return jsonResponse(429, { error: 'Too many login attempts. Try again later.' });
  }

  const db = env.ZMBC_D1;

  // Get user with password hash
  const user = await db
    .prepare('SELECT user_id, email, name, password_hash, admin FROM users WHERE email = ?1')
    .bind(email)
    .first<{ user_id: string; email: string; name: string; password_hash: string; admin: number }>();

  if (!user) {
    return jsonResponse(401, { error: 'Invalid credentials' });
  }

  const passwordHash = user.password_hash || '';
  if (!passwordHash || !await verifyPassword(password, passwordHash)) {
    return jsonResponse(401, { error: 'Invalid credentials' });
  }

  const userId = user.user_id;
  const userEmail = user.email;
  const userName = user.name;
  const isAdmin = Boolean(user.admin);

  // Generate JWT
  const token = await generateJWT(env, userId, userEmail, userName, isAdmin);

  // Issue CSRF token
  const csrfCookie = issueCSRFToken();

  const response = jsonResponse(200, {
    token,
    user: { id: userId, email: userEmail, name: userName },
  });
  response.headers.set('Set-Cookie', csrfCookie);
  return response;
}

export async function logout(_req: Request, _env: Env): Promise<Response> {
  // Client handles token removal; we just return success
  // Optionally could set a cookie to expire the CSRF token
  return jsonResponse(200, { ok: true });
}