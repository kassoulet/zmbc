// The session lives in an HttpOnly cookie, a cookie only
// authenticates a mutation from an allowlisted Origin, the SPA reads its
// identity from /api/auth/me, and the Worker's small per-request costs.

import { describe, it, expect, vi, afterEach } from 'vitest';
import worker from '../index';
import { generateJWT, authenticate, hashPassword, sessionCookie, SESSION_COOKIE } from '../auth';
import { login, logout, me } from '../login';
import { adminStats } from '../admin';
import { FakeD1, makeEnv, jsonRequest, USER_A, TEST_ORIGIN } from './helpers';

const COOKIE_ATTRS = 'Path=/; Secure; HttpOnly; SameSite=Strict';

/** A request authenticated by the session cookie only (no Bearer). */
function cookieReq(token: string, opts: { method?: string; origin?: string | null; path?: string } = {}): Request {
  const headers = new Headers({ Cookie: `other=1; ${SESSION_COOKIE}=${token}`, 'Content-Type': 'application/json' });
  if (opts.origin !== null) headers.set('Origin', opts.origin ?? TEST_ORIGIN);
  const method = opts.method ?? 'POST';
  return new Request(`https://api.lowres.stream${opts.path ?? '/x'}`, {
    method,
    headers,
    body: method === 'GET' ? undefined : '{}',
  });
}

const PASSWORD = 'correct horse battery';

async function loginDb(admin = 0) {
  return new FakeD1({
    lenient: true,
    routes: [
      {
        match: /FROM users WHERE email = \?1/,
        rows: [{ user_id: USER_A, email: 'a@x.test', name: 'Alice', password_hash: await hashPassword(PASSWORD), admin, token_version: 0 }],
      },
    ],
  });
}

describe('session cookie', () => {
  it('login sets a host-only HttpOnly Strict cookie and keeps the token out of the body', async () => {
    const env = makeEnv({ d1: await loginDb() });
    const resp = await login(jsonRequest('/api/auth/login', { token: null, origin: TEST_ORIGIN, body: { email: 'a@x.test', password: PASSWORD } }), env);
    expect(resp.status).toBe(200);
    const body = (await resp.json()) as Record<string, unknown>;
    expect(body).toEqual({ user: { id: USER_A, email: 'a@x.test', name: 'Alice' } });
    const cookie = resp.headers.get('Set-Cookie')!;
    expect(cookie).toMatch(new RegExp(`^${SESSION_COOKIE}=[\\w-]+\\.[\\w-]+\\.[\\w-]+; Max-Age=604800; ${COOKIE_ATTRS}$`));
    expect(cookie).not.toMatch(/Domain/i);
    // The cookie it set is a working session.
    const token = cookie.split(';')[0].split('=')[1];
    expect((await authenticate(env, cookieReq(token, { method: 'GET', origin: null })))?.sub).toBe(USER_A);
  });

  it('dev drops the __Host- prefix and Secure so login survives plain-HTTP LAN origins', () => {
    const dev = makeEnv({ d1: new FakeD1({ routes: [] }), environment: 'development' });
    expect(sessionCookie(dev, 'tok')).toBe('zmbc_session=tok; Max-Age=604800; Path=/; HttpOnly; SameSite=Strict');
    expect(sessionCookie(dev, null)).toBe('zmbc_session=; Max-Age=0; Path=/; HttpOnly; SameSite=Strict');
    // Production is unchanged: host-only, Secure, HttpOnly, Strict.
    const prod = makeEnv({ d1: new FakeD1({ routes: [] }) });
    expect(sessionCookie(prod, 'tok')).toBe(`${SESSION_COOKIE}=tok; Max-Age=604800; ${COOKIE_ATTRS}`);
  });

  it('refuses a login posted from a foreign page (login CSRF)', async () => {
    const env = makeEnv({ d1: await loginDb() });
    const resp = await login(jsonRequest('/api/auth/login', { token: null, origin: 'https://evil.example', body: { email: 'a@x.test', password: PASSWORD } }), env);
    expect(resp.status).toBe(403);
    expect(resp.headers.get('Set-Cookie')).toBeNull();
  });

  it('a cookie authenticates a mutation only with an allowlisted Origin', async () => {
    const env = makeEnv({ d1: new FakeD1({ routes: [] }) });
    const token = await generateJWT(env, USER_A, 'a@x.test', 'Alice');
    expect((await authenticate(env, cookieReq(token)))?.sub).toBe(USER_A);
    expect(await authenticate(env, cookieReq(token, { origin: null }))).toBeNull();
    expect(await authenticate(env, cookieReq(token, { origin: 'https://evil.example' }))).toBeNull();
    expect(await authenticate(env, cookieReq(token, { method: 'DELETE', origin: null }))).toBeNull();
    // A safe method needs no Origin (same-origin GETs omit it).
    expect((await authenticate(env, cookieReq(token, { method: 'GET', origin: null })))?.sub).toBe(USER_A);
  });

  it('every mutating route answers 401 to a cookie without Origin', async () => {
    const env = makeEnv({ d1: new FakeD1({ routes: [] }) });
    const token = await generateJWT(env, USER_A, 'a@x.test', 'Alice');
    const app = (path: string, method: string) =>
      worker.fetch(cookieReq(token, { method, origin: null, path }), env);
    for (const [path, method] of [
      ['/api/presign-upload', 'POST'],
      ['/api/upload-complete', 'POST'],
      ['/api/catalog/lowres-stream%2Fu%2Fx%2Fa.zmbc', 'PATCH'],
    ] as const) {
      expect((await app(path, method)).status, path).toBe(401);
    }
    for (const [path, method] of [
      ['/api/admin/users/u1/admin', 'PATCH'],
      ['/api/admin/videos/k.zmbc', 'DELETE'],
      ['/api/admin/videos/k.zmbc/visibility', 'PATCH'],
      ['/api/admin/report', 'POST'],
      ['/api/process', 'POST'],
    ] as const) {
      expect((await app(path, method)).status, path).toBe(403);
    }
  });

  it('Bearer still works for non-browser tooling (no Origin, no cookie)', async () => {
    const env = makeEnv({ d1: new FakeD1({ routes: [] }) });
    const token = await generateJWT(env, USER_A, 'a@x.test', 'Alice');
    expect((await authenticate(env, jsonRequest('/x', { token })))?.sub).toBe(USER_A);
  });

  it('logout revokes every session and clears the cookie', async () => {
    const d1 = new FakeD1({ routes: [{ match: /UPDATE users SET token_version/, rows: [] }] });
    const env = makeEnv({ d1 });
    const resp = await logout(cookieReq(await generateJWT(env, USER_A, 'a@x.test', 'Alice')), env);
    expect(resp.status).toBe(200);
    expect(resp.headers.get('Set-Cookie')).toBe(`${SESSION_COOKIE}=; Max-Age=0; ${COOKIE_ATTRS}`);
    expect(d1.executed.some((s) => /token_version = token_version \+ 1/.test(s.sql))).toBe(true);
  });
});

describe('/api/auth/me', () => {
  it('returns the identity with the admin flag from D1, not the JWT claim', async () => {
    const d1 = new FakeD1({ routes: [{ match: /SELECT admin, token_version/, rows: [{ admin: 1, token_version: 0 }] }] });
    const env = makeEnv({ d1 });
    const token = await generateJWT(env, USER_A, 'a@x.test', 'Alice', false);
    const resp = await me(cookieReq(token, { method: 'GET', origin: null }), env);
    expect(resp.status).toBe(200);
    expect(await resp.json()).toEqual({ id: USER_A, name: 'Alice', email: 'a@x.test', admin: true });
  });

  it('answers 401 for a revoked session without clearing the cookie (cross-site logout)', async () => {
    const d1 = new FakeD1({ routes: [{ match: /SELECT admin, token_version/, rows: [{ admin: 0, token_version: 3 }] }] });
    const env = makeEnv({ d1 });
    const resp = await me(cookieReq(await generateJWT(env, USER_A, 'a', 'b'), { method: 'GET' }), env);
    expect(resp.status).toBe(401);
    expect(resp.headers.get('Set-Cookie')).toBeNull();
  });
});

describe('CORS', () => {
  const env = makeEnv({ d1: new FakeD1({ routes: [] }) });
  const preflight = (origin: string) =>
    worker.fetch(new Request('https://api.lowres.stream/api/auth/me', { method: 'OPTIONS', headers: { Origin: origin } }), env);

  it('allows credentials for the exact allowlisted origin, never *', async () => {
    const resp = await preflight(TEST_ORIGIN);
    expect(resp.headers.get('Access-Control-Allow-Origin')).toBe(TEST_ORIGIN);
    expect(resp.headers.get('Access-Control-Allow-Credentials')).toBe('true');
  });

  it('answers a foreign origin with no CORS headers', async () => {
    const resp = await preflight('https://evil.example');
    expect(resp.headers.get('Access-Control-Allow-Origin')).toBeNull();
    expect(resp.headers.get('Access-Control-Allow-Credentials')).toBeNull();
  });

  it('allows localhost:5173 only in development', async () => {
    const dev = makeEnv({ d1: new FakeD1({ routes: [] }), environment: 'development' });
    const req = () => new Request('https://x/api/catalog', { method: 'OPTIONS', headers: { Origin: 'http://localhost:5173' } });
    expect((await worker.fetch(req(), dev)).headers.get('Access-Control-Allow-Credentials')).toBe('true');
    expect((await worker.fetch(req(), env)).headers.get('Access-Control-Allow-Origin')).toBeNull();
  });
});

describe('Worker costs', () => {
  afterEach(() => vi.restoreAllMocks());

  it('imports the HMAC key once per secret, not per sign/verify', async () => {
    const spy = vi.spyOn(crypto.subtle, 'importKey');
    const env = { ...makeEnv({ d1: new FakeD1({ routes: [] }) }), JWT_SECRET: 'p10-a-fresh-secret-of-at-least-32-chars!' };
    for (let i = 0; i < 3; i++) {
      const token = await generateJWT(env, USER_A, 'a', 'b');
      expect(await authenticate(env, jsonRequest('/x', { token }))).not.toBeNull();
    }
    expect(spy).toHaveBeenCalledTimes(1);
  });

  it('adminStats issues its aggregates concurrently', async () => {
    let inFlight = 0;
    let peak = 0;
    const count = (row: Record<string, unknown>) => () => {
      peak = Math.max(peak, ++inFlight);
      queueMicrotask(() => inFlight--);
      return [row];
    };
    const d1 = new FakeD1({
      routes: [
        { match: /SELECT admin, token_version/, rows: [{ admin: 1, token_version: 0 }] },
        { match: /COUNT\(\*\) as count FROM users/, rows: count({ count: 4 }) },
        { match: /COUNT\(\*\) as count FROM catalog WHERE status/, rows: count({ count: 7 }) },
        { match: /SUM\(size\)/, rows: count({ total: 1234 }) },
        { match: /moderated = 1/, rows: count({ count: 2 }) },
        // Watch telemetry (watch.ts watchTotals): viewers, today, and the
        // all-time total, then the top-videos rollup through `.all()`.
        // Anchored: the top-videos rollup also contains the distinct-viewer
        // expression, and an unanchored pattern answered it with the total.
        { match: /^SELECT COUNT\(DISTINCT COALESCE\(user_id, ip\)\) AS count FROM watch_events$/, rows: count({ count: 5 }) },
        { match: /^SELECT COUNT\(\*\) AS count FROM watch_events WHERE created_at >= \?1$/, rows: count({ count: 3 }) },
        { match: /^SELECT w\.object_key, m\.title, COUNT\(\*\) AS watches/, rows: count({ object_key: 'a.zmbc', title: null, watches: 6, viewers: 5, seconds: 4200 }) },
        { match: /^SELECT COUNT\(\*\) AS count, COALESCE\(SUM\(duration_secs\), 0\) AS seconds FROM watch_events$/, rows: count({ count: 9, seconds: 5400 }) },
      ],
    });
    const env = makeEnv({ d1 });
    const token = await generateJWT(env, USER_A, 'a', 'b', true);
    const resp = await adminStats(cookieReq(token, { method: 'GET' }), env);
    expect(await resp.json()).toEqual({
      totalUsers: 4,
      totalVideos: 7,
      totalStorageBytes: 1234,
      moderatedVideos: 2,
      totalWatches: 9,
      uniqueViewers: 5,
      watchesToday: 3,
      totalWatchSeconds: 5400,
      topWatches: [{ object_key: 'a.zmbc', title: null, watches: 6, viewers: 5, seconds: 4200 }],
    });
    // Four platform aggregates plus the four watch queries, all in one batch.
    expect(peak).toBe(8);
  });
});
