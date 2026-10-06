// Regression tests for the 2026-10-06 review fixes (OPUS.md S1, S2, S4–S7,
// S10, S11, S13–S15). One focused check per finding.

import { describe, it, expect } from 'vitest';
import { generateJWT, authenticate } from '../auth';
import { register, login, logout } from '../login';
import { uploadComplete } from '../upload_complete';
import { getCatalog } from '../catalog';
import { updateVideoVisibility } from '../admin';
import { metadataError } from '../metadata';
import { rateLimit } from '../ratelimit';
import { ipKey, stagingKey } from '../utils';
import {
  FakeD1,
  FakeR2,
  makeEnv,
  jsonRequest,
  buildZmbc,
  pendingRow,
  SQL,
  USER_A,
  TEST_ORIGIN,
} from './helpers';

const P = 'lowres-stream/';
const KEY = `${P}u/${USER_A}/a1b2c3-clip.zmbc`;

function bearer(token: string, init: RequestInit & { url?: string } = {}): Request {
  const headers = new Headers(init.headers);
  headers.set('Authorization', `Bearer ${token}`);
  headers.set('Origin', TEST_ORIGIN);
  return new Request(init.url ?? 'https://api.lowres.stream/x', { ...init, headers });
}

const completeRoutes = () => [
  { match: SQL.tombstoneCheck, rows: [] },
  { match: SQL.pendingByKey, rows: [pendingRow()] },
  { match: SQL.catalogOwner, rows: [] },
  { match: SQL.catalogInsert, rows: [] },
  { match: SQL.catalogMetaInsert, rows: [] },
  { match: SQL.pendingConsume, rows: [] },
];

async function completeWith(bucket: FakeR2, d1 = new FakeD1({ routes: completeRoutes() })) {
  const env = makeEnv({ d1, bucket });
  const token = await generateJWT(env, USER_A, 'a@x.test', 'Alice');
  const res = await uploadComplete(jsonRequest('/api/upload-complete', { token, origin: TEST_ORIGIN, body: { key: KEY, title: 't' } }), env);
  return { res, json: (await res.json()) as Record<string, unknown>, d1 };
}

describe('S1/S2 upload staging', () => {
  it('publishes the validated staging object to the final key, then clears staging', async () => {
    const bucket = new FakeR2();
    bucket.put(stagingKey(KEY, P), buildZmbc({ gopCount: 2 }));
    const { res } = await completeWith(bucket);
    expect(res.status).toBe(200);
    expect(bucket.objects.has(KEY)).toBe(true);
    expect(bucket.objects.has(stagingKey(KEY, P))).toBe(false);
  });

  it('refuses (409) when the staged object changes between validation and copy', async () => {
    const bucket = new FakeR2();
    bucket.put(stagingKey(KEY, P), buildZmbc({ gopCount: 2 }));
    const realGet = bucket.get.bind(bucket);
    let calls = 0;
    bucket.get = async (k: string, o?: Parameters<FakeR2['get']>[1]) => {
      if (++calls === 2) bucket.objects.get(k)!.etag = 'etag-re-put'; // re-PUT lands mid-flight
      return realGet(k, o);
    };
    const { res } = await completeWith(bucket);
    expect(res.status).toBe(409);
    expect(bucket.objects.has(KEY)).toBe(false);
  });

  it('deletes a rejected upload instead of leaving it on the bucket', async () => {
    const bucket = new FakeR2();
    bucket.put(stagingKey(KEY, P), new Uint8Array(200)); // not a .zmbc
    const { res } = await completeWith(bucket);
    expect(res.status).toBe(422);
    expect(bucket.objects.size).toBe(0);
  });

  it('unpublishes the copy when the catalog write fails, keeping staging for a retry', async () => {
    const bucket = new FakeR2();
    bucket.put(stagingKey(KEY, P), buildZmbc({ gopCount: 2 }));
    const { res } = await completeWith(bucket, new FakeD1({ routes: completeRoutes(), failBatch: true }));
    expect(res.status).toBe(500);
    expect(bucket.objects.has(KEY)).toBe(false);
    expect(bucket.objects.has(stagingKey(KEY, P))).toBe(true);
  });
});

describe('S4 register throttle', () => {
  it('answers 429 once a network exceeds its hourly registrations', async () => {
    const d1 = new FakeD1({ routes: [{ match: /'register'/, rows: [{ count: 6 }] }] });
    const res = await register(
      jsonRequest('/api/auth/register', { token: null, body: { email: 'a@x.test', password: 'long enough pw', name: 'Al' } }),
      makeEnv({ d1 })
    );
    expect(res.status).toBe(429);
  });
});

describe('S5 login lockout', () => {
  it('keys the failure lock on (network, email) and counts unknown emails too', async () => {
    const d1 = new FakeD1({ routes: [{ match: /FROM users WHERE email/, rows: [] }] });
    const req = new Request('https://api.lowres.stream/api/auth/login', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', 'CF-Connecting-IP': '2001:db8:1:2:3:4:5:6' },
      body: JSON.stringify({ email: 'nobody@x.test', password: 'whatever-long' }),
    });
    expect((await login(req, makeEnv({ d1 }))).status).toBe(401);
    const recorded = d1.batches.flat().map((s) => s.params[1]);
    expect(recorded).toEqual(['login_fail:2001:db8:1:2::/64', 'login_fail:*']);
  });
});

describe('S6 per-policy limiters', () => {
  it('enforces through the named binding, not the shared catalog one', async () => {
    const used: string[] = [];
    const env = {
      RATE_LIMITER: { limit: async () => (used.push('catalog'), { success: true }) },
      LOGIN_LIMITER: { limit: async () => (used.push('login'), { success: false }) },
    } as unknown as Parameters<typeof rateLimit>[0];
    expect(await rateLimit(env, 'login:x', 10, 60, 'LOGIN_LIMITER')).toBe(false);
    expect(used).toEqual(['login']);
  });

  it('keys IPv6 clients by /64', () => {
    expect(ipKey('2001:db8:aa:bb:1:2:3:4')).toBe('2001:db8:aa:bb::/64');
    expect(ipKey('203.0.113.7')).toBe('203.0.113.7');
  });
});

describe('S7 metadata caps', () => {
  it('caps every field, not just the title', () => {
    expect(metadataError({ title: 'x'.repeat(201) })).toBe('invalid title');
    expect(metadataError({ description: 'x'.repeat(5001) })).toBe('invalid description');
    expect(metadataError({ tags: Array(33).fill('t') })).toBe('invalid tags');
    expect(metadataError({ title: 'two\r\nlines' })).toBe('invalid title');
    expect(metadataError({ pouet_id: 'NaN' })).toBe('invalid pouet_id');
    expect(metadataError({ description: 'multi\nline\tok', tags: ['a'], pouet_id: 42 })).toBeNull();
  });
});

describe('S10 catalog listing', () => {
  async function catalogSql(query: string): Promise<string> {
    const seen: string[] = [];
    const d1 = new FakeD1({ routes: [{ match: /./, rows: (p) => (seen.push(String(p)), []) }] });
    await getCatalog(new Request(`https://api.lowres.stream/api/catalog${query}`), makeEnv({ d1 }));
    return d1.batches.flat().map((s) => s.sql).join('\n');
  }

  it('lists public videos only, whatever the visibility parameter says', async () => {
    const sql = await catalogSql('?visibility=unlisted,private');
    expect(sql).toContain("visibility = 'public'");
    expect(sql).not.toContain('unlisted');
  });

  it('serves an unlisted video only for its exact key', async () => {
    expect(await catalogSql(`?key=${encodeURIComponent(KEY)}`)).toContain("'unlisted'");
  });
});

describe('S11 admin moderation sticks', () => {
  it('sets catalog.hidden, which owners cannot touch', async () => {
    const d1 = new FakeD1({
      routes: [
        { match: /SELECT admin, token_version FROM users/, rows: [{ admin: 1, token_version: 0 }] },
        { match: /UPDATE catalog SET hidden/, rows: [] },
        { match: /UPDATE catalog_meta SET visibility/, rows: [] },
      ],
    });
    const env = makeEnv({ d1 });
    d1.batch = async (stmts) => stmts.map(() => ({ success: true, meta: { changes: 1 } }));
    const token = await generateJWT(env, USER_A, 'a@x.test', 'Alice', true);
    const req = bearer(token, { method: 'PATCH', body: JSON.stringify({ visibility: 'private' }) });
    const res = await updateVideoVisibility(req, env, { key: KEY });
    expect(res.status).toBe(200);
  });
});

describe('S13 route params decoded once', () => {
  it('acts on the key exactly as Hono decoded it', async () => {
    const touched: unknown[] = [];
    const d1 = new FakeD1({ routes: [{ match: /SELECT admin, token_version/, rows: [{ admin: 1, token_version: 0 }] }] });
    d1.batch = async (stmts) => {
      touched.push(...stmts.map((s) => (s as unknown as { params: unknown[] }).params[1]));
      return stmts.map(() => ({ success: true, meta: { changes: 1 } }));
    };
    const env = makeEnv({ d1 });
    const token = await generateJWT(env, USER_A, 'a@x.test', 'Alice', true);
    const req = bearer(token, { method: 'PATCH', body: JSON.stringify({ visibility: 'public' }) });
    await updateVideoVisibility(req, env, { key: `${P}a%41.zmbc` });
    expect(touched[0]).toBe(`${P}a%41.zmbc`); // not `aA.zmbc`
  });
});

describe('S14 sessions', () => {
  it('rejects a token whose version was bumped (logout everywhere)', async () => {
    const d1 = new FakeD1({ routes: [{ match: /SELECT admin, token_version/, rows: [{ admin: 0, token_version: 1 }] }] });
    const env = makeEnv({ d1 });
    const token = await generateJWT(env, USER_A, 'a@x.test', 'Alice', false, 0);
    expect(await authenticate(env, bearer(token))).toBeNull();
  });

  it('rejects a token without the pinned issuer/audience', async () => {
    const env = makeEnv({ d1: new FakeD1({ routes: [] }) });
    const good = await generateJWT(env, USER_A, 'a@x.test', 'Alice');
    const [h, p, s] = good.split('.');
    const claims = JSON.parse(atob(p.replace(/-/g, '+').replace(/_/g, '/')));
    delete claims.iss;
    const forged = `${h}.${btoa(JSON.stringify(claims)).replace(/=+$/, '')}.${s}`;
    expect(await authenticate(env, bearer(forged))).toBeNull();
  });

  it('logout bumps token_version', async () => {
    const d1 = new FakeD1({ routes: [{ match: /UPDATE users SET token_version/, rows: [] }] });
    const env = makeEnv({ d1 });
    const token = await generateJWT(env, USER_A, 'a@x.test', 'Alice');
    expect((await logout(bearer(token, { method: 'POST' }), env)).status).toBe(200);
    expect(d1.executed.some((s) => /token_version = token_version \+ 1/.test(s.sql))).toBe(true);
  });

  it('issues 7-day tokens', async () => {
    const env = makeEnv({ d1: new FakeD1({ routes: [] }) });
    const claims = JSON.parse(atob((await generateJWT(env, USER_A, 'a', 'b')).split('.')[1].replace(/-/g, '+').replace(/_/g, '/')));
    expect(claims.exp - claims.iat).toBe(7 * 86400);
  });
});

describe('S15 usernames', () => {
  const tryName = async (name: string) =>
    (
      await register(
        jsonRequest('/api/auth/register', { token: null, body: { email: 'a@x.test', password: 'long enough pw', name } }),
        makeEnv({
          d1: new FakeD1({
            routes: [
              { match: /FROM users WHERE name/, rows: [] },
              { match: /FROM users WHERE email/, rows: [] },
              { match: /^INSERT INTO users/, rows: [] },
            ],
          }),
        })
      )
    ).status;

  it('rejects bidi/zero-width characters and Latin+Cyrillic look-alikes', async () => {
    expect(await tryName('Kas​soulet')).toBe(400);
    expect(await tryName('Kas‮soulet')).toBe(400);
    expect(await tryName('Kassoulеt')).toBe(400); // Cyrillic е
    expect(await tryName('Kas  soulet')).toBe(400);
  });

  it('accepts ordinary single-script handles in any script', async () => {
    expect(await tryName('Kassoulet')).toBe(201);
    expect(await tryName('$tyle Inc.')).toBe(201);
    expect(await tryName('ファミコン')).toBe(201);
  });
});
