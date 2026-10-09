// register(): short opaque user ids + unique (case-insensitive) usernames.

import { describe, it, expect, vi, afterEach } from 'vitest';
import { register, login, generateUserId, DUMMY_HASH } from '../login';
import { verifyPassword, hashPassword, needsRehash, PBKDF2_ITERATIONS } from '../auth';
import { FakeD1, makeEnv, jsonRequest } from './helpers';

const BODY = { email: 'a@example.com', password: 'correct horse battery', name: 'Kassoulet' };

/** Users table holding 'Kassoulet' <a@example.com> when `taken`. */
function d1(opts: { taken?: boolean; insert?: (params: unknown[]) => void } = {}) {
  return new FakeD1({
    routes: [
      {
        match: /FROM users WHERE name = \?1 COLLATE NOCASE OR email = \?2/,
        rows: ([name, email]) =>
          opts.taken && (String(name).toLowerCase() === 'kassoulet' || email === 'a@example.com') ? [{ 1: 1 }] : [],
      },
      { match: /^INSERT INTO users/, rows: (p) => (opts.insert?.(p), []) },
    ],
  });
}

const call = (db: FakeD1, body: object = BODY) =>
  register(jsonRequest('/api/auth/register', { token: null, body }), makeEnv({ d1: db }));

describe('register', () => {
  it('issues a short u+8hex id and keeps the username as given', async () => {
    const resp = await call(d1());
    expect(resp.status).toBe(201);
    const { user } = (await resp.json()) as { user: { id: string; name: string } };
    expect(user.id).toMatch(/^u[0-9a-f]{8}$/);
    expect(user.name).toBe('Kassoulet');
  });

  it('S4: a taken username and a taken email get the identical 409', async () => {
    const answer = async (body: object) => {
      const r = await call(d1({ taken: true }), body);
      return [r.status, await r.text()];
    };
    const byName = await answer({ ...BODY, name: 'KASSOULET', email: 'other@example.com' });
    const byEmail = await answer({ ...BODY, name: 'Someone' });
    expect(byName).toEqual([409, JSON.stringify({ error: 'username or email already in use' })]);
    expect(byEmail).toEqual(byName);
  });

  it('S4: racing duplicates (unique index) map to that same 409', async () => {
    const race = async (col: string) => {
      const r = await call(d1({ insert: () => { throw new Error(`UNIQUE constraint failed: users.${col}`); } }));
      return [r.status, await r.text()];
    };
    expect(await race('name')).toEqual([409, JSON.stringify({ error: 'username or email already in use' })]);
    expect(await race('email')).toEqual(await race('name'));
  });

  it('retries a short-id collision with a fresh id', async () => {
    const tried: unknown[] = [];
    const db = d1({
      insert: (p) => {
        tried.push(p[0]);
        if (tried.length === 1) throw new Error('UNIQUE constraint failed: users.user_id');
      },
    });
    expect((await call(db)).status).toBe(201);
    expect(tried).toHaveLength(2);
  });

  it('rejects one-character and control-character usernames', async () => {
    expect((await call(d1(), { ...BODY, name: 'k' })).status).toBe(400);
    expect((await call(d1(), { ...BODY, name: 'kas\u0007soulet' })).status).toBe(400);
  });

  it('generateUserId is u + 8 lowercase hex', () => {
    for (let i = 0; i < 50; i++) expect(generateUserId()).toMatch(/^u[0-9a-f]{8}$/);
  });
});

describe('S3 anti-enumeration dummy hash', () => {
  afterEach(() => vi.restoreAllMocks());

  it('runs a full-cost PBKDF2 (an undecodable dummy bailed out before it)', async () => {
    const derive = vi.spyOn(crypto.subtle, 'deriveBits');
    expect(await verifyPassword('correct horse battery', DUMMY_HASH)).toBe(false);
    expect(derive).toHaveBeenCalledTimes(1);
    const [params, , bits] = derive.mock.calls[0] as unknown as [{ iterations: number; salt: Uint8Array }, CryptoKey, number];
    expect(params.iterations).toBe(PBKDF2_ITERATIONS);
    expect(params.salt.byteLength).toBe(16);
    expect(bits).toBe(256);
  });

  it.each([
    ['an already-registered email', { name: 'Someone' }],
    ['a taken username', { email: 'other@example.com' }],
  ])('is paid by register for %s', async (_what, over) => {
    const derive = vi.spyOn(crypto.subtle, 'deriveBits');
    expect((await call(d1({ taken: true }), { ...BODY, ...over })).status).toBe(409);
    expect(derive).toHaveBeenCalledTimes(1);
  });
});

describe('S4 Turnstile on register', () => {
  afterEach(() => vi.unstubAllGlobals());

  /** register with TURNSTILE_SECRET set (unless null) and siteverify mocked. */
  async function withCaptcha(token: unknown, verify: () => Promise<Response>, secret: string | null = 'ts-secret') {
    const fetch = vi.fn(verify);
    vi.stubGlobal('fetch', fetch);
    const db = d1();
    const req = jsonRequest('/api/auth/register', { token: null, body: { ...BODY, turnstile_token: token } });
    req.headers.set('CF-Connecting-IP', '203.0.113.7');
    const env = { ...makeEnv({ d1: db }), ...(secret ? { TURNSTILE_SECRET: secret } : {}) };
    const resp = await register(req, env);
    const usersQueried = db.executed.some((s) => /users/.test(s.sql));
    return { status: resp.status, fetch, usersQueried, d1Statements: db.executed.length };
  }
  const ok = (success: boolean) => async () => Response.json({ success });

  it('rejects a missing token without calling siteverify or D1', async () => {
    const r = await withCaptcha(undefined, ok(true));
    expect(r.status).toBe(403);
    expect(r.fetch).not.toHaveBeenCalled();
    expect(r.usersQueried).toBe(false);
    expect(r.d1Statements).toBe(0); // R2: not even the rate-limit row
  });

  it('rejects a token siteverify refuses, before any users lookup', async () => {
    const r = await withCaptcha('bad', ok(false));
    expect(r.status).toBe(403);
    expect(r.usersQueried).toBe(false);
  });

  it('fails closed when siteverify is unreachable or garbled', async () => {
    expect((await withCaptcha('tok', async () => { throw new Error('network'); })).status).toBe(403);
    expect((await withCaptcha('tok', async () => new Response('<html>'))).status).toBe(403);
  });

  it('accepts a verified token, sending secret, token and client IP', async () => {
    const r = await withCaptcha('good-token', ok(true));
    expect(r.status).toBe(201);
    expect(r.usersQueried).toBe(true);
    const [url, init] = r.fetch.mock.calls[0] as unknown as [string, { body: URLSearchParams }];
    expect(url).toBe('https://challenges.cloudflare.com/turnstile/v0/siteverify');
    expect(Object.fromEntries(init.body)).toEqual({ secret: 'ts-secret', response: 'good-token', remoteip: '203.0.113.7' });
  });

  it('is skipped when TURNSTILE_SECRET is unset (local dev)', async () => {
    const r = await withCaptcha(undefined, ok(false), null);
    expect(r.status).toBe(201);
    expect(r.fetch).not.toHaveBeenCalled();
  });
});

/** A `$pbkdf2-sha256$` hash of `password` at `iterations` (an older cost). */
async function hashAt(password: string, iterations: number): Promise<string> {
  const salt = new Uint8Array(16);
  const key = await crypto.subtle.importKey('raw', new TextEncoder().encode(password), 'PBKDF2', false, ['deriveBits']);
  const bits = await crypto.subtle.deriveBits({ name: 'PBKDF2', salt, iterations, hash: 'SHA-256' }, key, 256);
  const b64 = (b: Uint8Array) => btoa(String.fromCharCode(...b)).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
  return `$pbkdf2-sha256$${iterations}$${b64(salt)}$${b64(new Uint8Array(bits))}`;
}

describe('P6 login re-hashes an older-cost hash', () => {
  async function loginWith(stored: string) {
    const updates: unknown[][] = [];
    const db = new FakeD1({
      lenient: true,
      routes: [
        {
          match: /FROM users WHERE email = \?1/,
          rows: [{ user_id: 'u1', email: BODY.email, name: 'K', password_hash: stored, admin: 0, token_version: 0 }],
        },
        { match: /^UPDATE users SET password_hash/, rows: (p) => (updates.push(p), []) },
      ],
    });
    const resp = await login(
      jsonRequest('/api/auth/login', { token: null, body: { email: BODY.email, password: BODY.password } }),
      makeEnv({ d1: db })
    );
    return { status: resp.status, updates };
  }

  it('stores a current-cost hash after logging in with a 600k one', async () => {
    const { status, updates } = await loginWith(await hashAt(BODY.password, 600_000));
    expect(status).toBe(200);
    expect(updates).toHaveLength(1);
    const [newHash, userId] = updates[0] as [string, string];
    expect(userId).toBe('u1');
    expect(needsRehash(newHash)).toBe(false);
    expect(await verifyPassword(BODY.password, newHash)).toBe(true);
  });

  it('leaves a current-cost hash alone', async () => {
    const { status, updates } = await loginWith(await hashPassword(BODY.password));
    expect(status).toBe(200);
    expect(updates).toHaveLength(0);
  });
});

describe('R2 anonymous login failures stay small', () => {
  it('refuses an oversized email before any D1 row is written', async () => {
    const db = new FakeD1({ lenient: true, routes: [] });
    const resp = await login(
      jsonRequest('/api/auth/login', { token: null, body: { email: 'a'.repeat(250) + '@x.test', password: 'password123' } }),
      makeEnv({ d1: db })
    );
    expect(resp.status).toBe(400);
    expect(db.executed).toEqual([]);
  });
});
