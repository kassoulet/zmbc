// Regression tests for the 2026-10-06 review fixes (OPUS.md S1, S2, S4–S7,
// S10, S11, S13–S15, S17). One focused check per finding.

import { describe, it, expect } from 'vitest';
// Node builtins for the S11 real-SQLite test.
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
// via require: vite 5 does not know `node:sqlite` and strips the prefix.
const { DatabaseSync } = createRequire(import.meta.url)('node:sqlite');
import { generateJWT, authenticate, getJWTSecret } from '../auth';
import { register, login, logout } from '../login';
import { uploadComplete } from '../upload_complete';
import { getCatalog } from '../catalog';
import { updateVideoVisibility, deleteVideo, toggleAdmin } from '../admin';
import { updateMetadata } from '../update_metadata';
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
  TEST_JWT_SECRET,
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
    // gopCount=2, framesPerGop=100 (default) → frameCount=200 to match index sum
    bucket.put(stagingKey(KEY, P), buildZmbc({ gopCount: 2, frameCount: 200 }));
    const { res } = await completeWith(bucket);
    expect(res.status).toBe(200);
    expect(bucket.objects.has(KEY)).toBe(true);
    expect(bucket.objects.has(stagingKey(KEY, P))).toBe(false);
  });

  it('refuses (409) when the staged object changes between validation and copy', async () => {
    const bucket = new FakeR2();
    bucket.put(stagingKey(KEY, P), buildZmbc({ gopCount: 2, frameCount: 200 }));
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
    bucket.put(stagingKey(KEY, P), buildZmbc({ gopCount: 2, frameCount: 200 }));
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

const sql = (rel: string): string => readFileSync(new URL(rel, import.meta.url), 'utf8');

/** The D1 surface the handlers use, over a real SQLite database. Every call
 *  yields first, like a network round trip, so concurrent requests interleave. */
function sqliteD1(db: any) {
  const tick = () => new Promise((r) => setTimeout(r, 0));
  const stmt = (q: string, params: unknown[] = []): any => ({
    bind: (...p: unknown[]) => stmt(q, p),
    first: async () => (await tick(), db.prepare(q).get(...params) ?? null),
    all: async () => (await tick(), { results: db.prepare(q).all(...params) }),
    run: async () => {
      await tick();
      if (/^\s*SELECT/i.test(q)) return { success: true, results: db.prepare(q).all(...params) };
      return { success: true, results: [], meta: { changes: Number(db.prepare(q).run(...params).changes) } };
    },
  });
  return { prepare: (q: string) => stmt(q), batch: async (ss: any[]) => Promise.all(ss.map((x) => x.run())) };
}

describe('S11 admin moderation sticks', () => {
  // Real SQLite running docs/schema.sql (alone, then with migration 0004 on
  // top): the catalog_public view is the enforcement point, so a SQL router
  // cannot test it.
  
  const ADMIN = 'u-admin';
  const schema = '../../../docs/schema.sql';
  // [view source, migrations on top, admin-unlisted still served by exact key]
  const views: [string, string[], number][] = [
    ['docs/schema.sql', [], 1],
    ['migration 0004', ['../../migrations/0004_moderation_ceiling.sql'], 1],
    // Code deployed before 0004 is applied: over-hides, never leaks.
    ['migration 0003', ['../../migrations/0003_moderation_sessions.sql'], 0],
  ];

  describe.each(views)('catalog_public from %s', (_name, files, unlistedByKey) => {
    async function world() {
      const db = new DatabaseSync(':memory:');
      db.exec(sql(schema));
      // Migrations: only their view (their ALTERs are already in schema.sql).
      for (const f of files) db.exec(sql(f).slice(sql(f).indexOf('DROP VIEW IF EXISTS catalog_public')));
      db.exec(`INSERT INTO users (user_id, email, name, password_hash, admin, created_at, updated_at) VALUES
                 ('${ADMIN}', 'adm@x.test', 'Adm', 'x', 1, 0, 0), ('${USER_A}', 'a@x.test', 'Alice', 'x', 0, 0, 0);
               INSERT INTO catalog (object_key, status, owner_id) VALUES ('${KEY}', 'done', '${USER_A}');
               INSERT INTO catalog_meta (object_key, title, visibility) VALUES ('${KEY}', 't', 'public');`);
      const env = makeEnv({ d1: sqliteD1(db) as unknown as FakeD1 });
      const admin = await generateJWT(env, ADMIN, 'adm@x.test', 'Adm', true);
      const owner = await generateJWT(env, USER_A, 'a@x.test', 'Alice');
      const patch = (token: string, visibility: string) =>
        bearer(token, { method: 'PATCH', body: JSON.stringify({ visibility }) });
      return {
        adminSets: (v: string) => updateVideoVisibility(patch(admin, v), env, { key: KEY }),
        ownerSets: (v: string) => updateMetadata(patch(owner, v), env, { key: KEY }),
        /** [listed in browse, served by exact key] */
        served: async () => {
          const count = async (q: string) =>
            ((await (await getCatalog(new Request(`https://api.lowres.stream/api/catalog${q}`), env)).json()) as { total: number }).total;
          return [await count(''), await count(`?key=${encodeURIComponent(KEY)}`)];
        },
      };
    }

    it('an owner cannot re-publish after an admin unlists', async () => {
      const w = await world();
      expect((await w.adminSets('unlisted')).status).toBe(200);
      expect((await w.ownerSets('public')).status).toBe(200);
      expect(await w.served()).toEqual([0, unlistedByKey]);
    });

    it('an owner cannot re-publish after an admin sets private', async () => {
      const w = await world();
      await w.adminSets('private');
      await w.ownerSets('public');
      expect(await w.served()).toEqual([0, 0]);
    });

    it('only an admin making it public again lifts the moderation', async () => {
      const w = await world();
      await w.adminSets('private');
      await w.adminSets('public');
      expect(await w.served()).toEqual([1, 1]);
    });
  });
});

describe('S2 moderation delete', () => {
  it('removes the video and every sidecar, nothing else', async () => {
    const stem = KEY.slice(0, -'.zmbc'.length);
    const bucket = new FakeR2();
    const keys = [KEY, `${stem}-thumbgrid.avif`, `${stem}.meta.json`, `${stem}.thumb.avif`, `${P}u/${USER_A}/other.zmbc`];
    for (const k of keys) bucket.put(k, new Uint8Array(1));
    const d1 = new FakeD1({
      routes: [
        { match: /SELECT admin, token_version FROM users/, rows: [{ admin: 1, token_version: 0 }] },
        { match: /INSERT OR REPLACE INTO moderation_tombstones/, rows: [] },
        { match: /DELETE FROM catalog/, rows: [] },
      ],
    });
    const env = makeEnv({ d1, bucket });
    const token = await generateJWT(env, USER_A, 'a@x.test', 'Alice', true);
    expect((await deleteVideo(bearer(token, { method: 'DELETE' }), env, { key: KEY })).status).toBe(200);
    expect([...bucket.objects.keys()]).toEqual([keys[4]]);
  });
});

describe('F2 JWT secret', () => {
  it('refuses the placeholder secret published in the frontend source', () => {
    const env = { JWT_SECRET: 'zmbc-auth-secret-change-in-production' } as Parameters<typeof getJWTSecret>[0];
    expect(() => getJWTSecret(env)).toThrow(/placeholder/);
    expect(getJWTSecret(makeEnv({ d1: new FakeD1({ routes: [] }) }))).toBe(TEST_JWT_SECRET);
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
  /** Register `name`; the users table holds 'Kassoulet' (NOCASE, ASCII). */
  const tryName = async (name: string) =>
    (
      await register(
        jsonRequest('/api/auth/register', { token: null, body: { email: 'a@x.test', password: 'long enough pw', name } }),
        makeEnv({
          d1: new FakeD1({
            routes: [
              { match: /FROM users WHERE name/, rows: (p) => (String(p[0]).toLowerCase() === 'kassoulet' ? [{ 1: 1 }] : []) },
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
    expect(await tryName('Kas\u200Dsoulet')).toBe(400); // ZWJ
    expect(await tryName('Kas\u2028soulet')).toBe(400); // line separator
    expect(await tryName('Кассоулεт')).toBe(400); // Cyrillic + Greek ε
    expect(await tryName('Kassoulոt')).toBe(400); // Armenian
  });

  it('compares the NFKC form: full-width and NBSP variants of a taken name collide', async () => {
    expect(await tryName('Ｋａｓｓｏｕｌｅｔ')).toBe(409);
    expect(await tryName(' KASSOULET ')).toBe(409);
    expect(await tryName('Kas\u00A0soulet')).toBe(201); // NBSP → one plain space
  });

  it('accepts ordinary single-script handles in any script', async () => {
    expect(await tryName('Kassoulez')).toBe(201);
    expect(await tryName('Кассоулет')).toBe(201);
    expect(await tryName('DOSBoxファン')).toBe(201);
    expect(await tryName('$tyle Inc.')).toBe(201);
    expect(await tryName('ファミコン')).toBe(201);
  });
});

describe('S17 admin toggles', () => {
  async function world(admins: string[]) {
    const db = new DatabaseSync(':memory:');
    db.exec(sql('../../../docs/schema.sql'));
    for (const id of [...admins, USER_A]) {
      db.prepare("INSERT INTO users (user_id, email, name, password_hash, admin, created_at, updated_at) VALUES (?, ?, ?, 'x', ?, 0, 0)")
        .run(id, `${id}@x.test`, id, admins.includes(id) ? 1 : 0);
    }
    const env = makeEnv({ d1: sqliteD1(db) as unknown as FakeD1 });
    const set = async (by: string, target: string, body: unknown) =>
      (await toggleAdmin(bearer(await generateJWT(env, by, `${by}@x.test`, by, true), { method: 'PATCH', body: JSON.stringify(body) }), env, { id: target })).status;
    const adminCount = () => Number(db.prepare('SELECT COUNT(*) AS n FROM users WHERE admin = 1').get().n);
    return { set, adminCount };
  }

  it('never lets concurrent demotions remove the last admin', async () => {
    const w = await world(['u-a', 'u-b']);
    const statuses = await Promise.all([w.set('u-a', 'u-b', { admin: false }), w.set('u-b', 'u-a', { admin: false })]);
    expect(w.adminCount()).toBe(1);
    expect(statuses).toContain(200);
    expect(statuses.filter((s) => s === 200)).toHaveLength(1);
  });

  it('refuses to demote the last admin, even themselves', async () => {
    const w = await world(['u-a']);
    expect(await w.set('u-a', 'u-a', { admin: false })).toBe(409);
    expect(w.adminCount()).toBe(1);
    expect(await w.set('u-a', USER_A, { admin: false })).toBe(200); // already not an admin: a no-op
  });

  it('answers 404 for a missing user and 400 for a null body', async () => {
    const w = await world(['u-a']);
    expect(await w.set('u-a', 'u-nobody', { admin: true })).toBe(404);
    expect(await w.set('u-a', 'u-nobody', { admin: false })).toBe(404);
    expect(await w.set('u-a', USER_A, null)).toBe(400);
    expect(await w.set('u-a', USER_A, { admin: true })).toBe(200);
    expect(w.adminCount()).toBe(2);
  });
});
