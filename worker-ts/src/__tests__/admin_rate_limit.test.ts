// Admin exemption from the per-user limits.
//
// The quotas exist to bound ordinary accounts (10 uploads/hour, 50/day, plus
// a 6/min edge burst). An admin is exempt — and because that is a privilege,
// what these tests pin is *who* is exempt:
//
//   - the flag comes from `users.admin`, read by `authenticate()` on this
//     request, NOT from the JWT's `admin` claim (which a demoted admin still
//     carries until the token expires);
//   - the exemption short-circuits before the edge binding and before any
//     `rate_limits` write, so it cannot leave counters behind;
//   - a non-admin hitting the same spent counters is still refused, so the
//     exemption cannot silently apply to everyone.
//
// The anonymous limits (the public catalog GET, registration) have no caller
// to read a role from until a session is presented, so what they get is a
// session-based exemption: an admin's own browser is exempt, and an
// anonymous visitor — the traffic the brake exists for — is not.
//
// Login is deliberately NOT on that list: the account's role is only known
// after the password verifies, so exempting it would exempt every guess at
// the admin password (see `checkLoginRateLimit`).

import { describe, it, expect, beforeEach } from 'vitest';
import { presignUpload } from '../presign';
import { uploadOk } from '../upload_ok';
import { getCatalog } from '../catalog';
import { login, register } from '../login';
import {
  checkUploadRateLimit,
  checkUploadQuota,
  UPLOAD_HOURLY_LIMIT,
  UPLOAD_DAILY_LIMIT,
} from '../utils';
import { generateJWT } from '../auth';
import {
  D1Route,
  FakeD1,
  FakeR2,
  SQL,
  TEST_ORIGIN,
  USER_A,
  jsonRequest,
  makeEnv,
  type Row,
} from './helpers';

const OCTET = 'application/octet-stream';

/** `authenticate()`'s per-request role lookup — the only admin source. */
const ADMIN_ROW: D1Route = {
  match: /^SELECT admin, token_version FROM users WHERE user_id = \?1$/,
  rows: [{ admin: 1, token_version: 0 }],
};

/** Every upload window spent, as D1 reports them after the limits are hit. */
function spentCounters(): D1Route[] {
  const now = Math.floor(Date.now() / 1000);
  const rows: Row[] = [
    { action: 'upload', count: UPLOAD_HOURLY_LIMIT + 1, window_start: now - (now % 3600) },
    { action: 'upload_daily', count: UPLOAD_DAILY_LIMIT + 1, window_start: now - (now % 86400) },
  ];
  return [
    { match: SQL.uploadQuotaRead, rows },
    { match: SQL.hourlyQuota, rows: [{ count: UPLOAD_HOURLY_LIMIT + 1 }] },
    { match: SQL.dailyQuota, rows: [{ count: UPLOAD_DAILY_LIMIT + 1 }] },
  ];
}

interface Setup {
  /** D1's `users.admin` for the caller. */
  admin?: boolean;
  routes?: D1Route[];
  /** Let statements without a route return no rows (catalog/register tests). */
  lenient?: boolean;
  /** Make the edge burst binding refuse. */
  refuseBurst?: boolean;
  /** Make the catalog GET binding refuse. */
  refuseCatalog?: boolean;
  /** Make the registration binding refuse. */
  refuseRegister?: boolean;
  /** Make the login binding refuse. */
  refuseLogin?: boolean;
}

/** A limiter that always refuses, counting the calls it answers. */
function refusing(counter: { calls: number }) {
  return { limit: async () => ((counter.calls += 1), { success: false }) };
}

function setup(opts: Setup = {}) {
  const d1 = new FakeD1({
    lenient: opts.lenient,
    routes: [
      ...(opts.admin ? [ADMIN_ROW] : []),
      ...(opts.routes ?? []),
      { match: SQL.pendingInsert, rows: [] },
      { match: SQL.keyTaken, rows: [] },
    ],
  });
  const env = makeEnv({ d1, bucket: new FakeR2() });
  const bindings = env as unknown as Record<string, unknown>;

  const burst = { calls: 0 };
  const catalog = { calls: 0 };
  const register = { calls: 0 };
  const login = { calls: 0 };
  if (opts.refuseBurst) bindings.UPLOAD_LIMITER = refusing(burst);
  if (opts.refuseCatalog) bindings.RATE_LIMITER = refusing(catalog);
  if (opts.refuseRegister) bindings.REGISTER_LIMITER = refusing(register);
  if (opts.refuseLogin) bindings.LOGIN_LIMITER = refusing(login);
  return { d1, env, burst, catalog, register, login };
}

/** `rate_limits` statements the handler actually issued. */
function counterStatements(d1: FakeD1) {
  return d1.executed.filter((s) => /rate_limits/.test(s.sql));
}

let token: string;
let adminClaimToken: string;

beforeEach(async () => {
  const env = makeEnv({ d1: new FakeD1({ routes: [] }) });
  token = await generateJWT(env, USER_A, 'a@example.test', 'Alice');
  // A token that CLAIMS admin without the database agreeing.
  adminClaimToken = await generateJWT(env, USER_A, 'a@example.test', 'Alice', true);
});

async function presign(env: ReturnType<typeof makeEnv>, bearer = token) {
  const res = await presignUpload(
    jsonRequest('/api/presign-upload', {
      token: bearer,
      origin: TEST_ORIGIN,
      body: { filename: 'capture.avi', file_size: 4096, content_type: OCTET },
    }),
    env
  );
  return { res, json: (await res.json()) as Record<string, unknown> };
}

function uploadOkReq(bearer: string | null): Request {
  return jsonRequest('/api/auth/upload-ok', {
    token: bearer,
    origin: TEST_ORIGIN,
    body: { action: 'upload' },
  });
}

// ── The helpers themselves ─────────────────────────────────────────────────

describe('upload limits and the admin flag', () => {
  it('allows an admin without touching the edge binding or D1', async () => {
    const { d1, env, burst } = setup({ admin: true, routes: spentCounters(), refuseBurst: true });
    expect(await checkUploadRateLimit(USER_A, env, true)).toBe(true);
    expect(burst.calls).toBe(0);
    expect(counterStatements(d1)).toEqual([]);
  });

  it('still refuses a non-admin past the hourly quota', async () => {
    const { env } = setup({ routes: spentCounters() });
    expect(await checkUploadRateLimit(USER_A, env)).toBe(false);
  });

  it('still refuses a non-admin whose burst window is spent', async () => {
    const { env } = setup({ refuseBurst: true });
    expect(await checkUploadRateLimit(USER_A, env)).toBe(false);
  });

  it('reports an admin as allowed by the read-only pre-flight, counters spent', async () => {
    const { d1, env } = setup({ admin: true, routes: spentCounters() });
    expect(await checkUploadQuota(USER_A, env, true)).toEqual({ allowed: true, retry_after: 0 });
    expect(counterStatements(d1).filter((s) => !/^\s*SELECT/i.test(s.sql))).toEqual([]);
  });

  it('still reports a non-admin as refused by the pre-flight', async () => {
    const { env } = setup({ routes: spentCounters() });
    const quota = await checkUploadQuota(USER_A, env);
    expect(quota.allowed).toBe(false);
    expect(quota.window).toBe('day');
  });
});

// ── Through the routes the station actually calls ──────────────────────────

describe('an admin uploads past a spent quota', () => {
  it('issues a presigned PUT where a normal account gets 429', async () => {
    const adminSetup = setup({ admin: true, routes: spentCounters(), refuseBurst: true });
    const allowed = await presign(adminSetup.env);
    expect(allowed.res.status).toBe(200);
    expect(allowed.json.url).toMatch(/^https:/);
    // The exemption is not a fallback after a refusal: nothing was spent.
    expect(adminSetup.burst.calls).toBe(0);
    expect(counterStatements(adminSetup.d1)).toEqual([]);

    const normalSetup = setup({ routes: spentCounters(), refuseBurst: true });
    expect((await presign(normalSetup.env)).res.status).toBe(429);
  });

  it('passes the portal pre-flight that a normal account fails', async () => {
    const { env } = setup({ admin: true, routes: spentCounters() });
    expect((await uploadOk(uploadOkReq(token), env)).status).toBe(200);

    const normal = setup({ routes: spentCounters() });
    expect((await uploadOk(uploadOkReq(token), normal.env)).status).toBe(429);
  });

  it('trusts the database, not the token claim', async () => {
    // The token says admin; `users.admin` says no (a demoted moderator still
    // holding an unexpired session). The claim must not buy an exemption.
    const { env } = setup({ routes: spentCounters(), refuseBurst: true });
    expect((await presign(env, adminClaimToken)).res.status).toBe(429);
    expect((await uploadOk(uploadOkReq(adminClaimToken), env)).status).toBe(429);
  });

  it('does not exempt an anonymous caller', async () => {
    const { env } = setup({ admin: true, routes: spentCounters() });
    expect((await uploadOk(uploadOkReq(null), env)).status).toBe(401);
  });
});

// ── The anonymous routes ───────────────────────────────────────────────────

describe('the public catalog GET', () => {
  const catalogReq = (bearer: string | null) =>
    new Request('https://lowres.stream/api/catalog', {
      headers: bearer ? { Authorization: `Bearer ${bearer}` } : {},
    });

  it('answers an admin where a normal session and an anonymous GET are refused', async () => {
    const asAdmin = setup({ admin: true, lenient: true, refuseCatalog: true });
    expect((await getCatalog(catalogReq(token), asAdmin.env)).status).toBe(200);
    expect(asAdmin.catalog.calls).toBe(0);

    const asUser = setup({ lenient: true, refuseCatalog: true });
    expect((await getCatalog(catalogReq(token), asUser.env)).status).toBe(429);

    const anonymous = setup({ lenient: true, refuseCatalog: true });
    expect((await getCatalog(catalogReq(null), anonymous.env)).status).toBe(429);
  });

  it('costs no session lookup for an anonymous GET', async () => {
    // The catalog handler is the hot public path: a visitor with no cookie
    // must not pay a D1 read just because admins are exempt.
    let lookups = 0;
    const { env } = setup({
      lenient: true,
      routes: [
        {
          match: /^SELECT admin, token_version FROM users WHERE user_id = \?1$/,
          rows: () => {
            lookups += 1;
            return [{ admin: 1, token_version: 0 }];
          },
        },
      ],
    });
    expect((await getCatalog(catalogReq(null), env)).status).toBe(200);
    expect(lookups).toBe(0);
  });
});

describe('registration', () => {
  const body = { name: 'newcomer', email: 'new@example.test', password: 'long-enough-password' };
  const registerReq = (bearer: string | null) =>
    jsonRequest('/api/auth/register', { token: bearer, origin: TEST_ORIGIN, body });

  it('creates an account for an admin whose register window is spent', async () => {
    const asAdmin = setup({ admin: true, lenient: true, refuseRegister: true });
    expect((await register(registerReq(token), asAdmin.env)).status).toBe(201);
    expect(asAdmin.register.calls).toBe(0);

    const anonymous = setup({ lenient: true, refuseRegister: true });
    expect((await register(registerReq(null), anonymous.env)).status).toBe(429);
  });
});

describe('login', () => {
  it('is still throttled for the admin account', async () => {
    // Not an oversight: the role is unknown until the password verifies, so an
    // exemption here would be an exemption for every guess at that password.
    const { env } = setup({ admin: true, lenient: true, refuseLogin: true });
    const res = await login(
      jsonRequest('/api/auth/login', {
        token: null,
        origin: TEST_ORIGIN,
        body: { email: 'admin@example.test', password: 'long-enough-password' },
      }),
      env
    );
    expect(res.status).toBe(429);
  });
});
