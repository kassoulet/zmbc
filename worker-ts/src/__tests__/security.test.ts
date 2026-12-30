// Regression tests for security review fixes. One focused check per finding.

import { describe, it, expect } from 'vitest';
import { URL } from 'node:url';
// Node builtins for the admin-moderation real-SQLite test.
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
// via require: vite 5 does not know `node:sqlite` and strips the prefix.
const { DatabaseSync } = createRequire(import.meta.url)('node:sqlite');
import { generateJWT, authenticate, getJWTSecret } from '../auth';
import { register, login, logout } from '../login';
import { uploadComplete } from '../upload_complete';
import { getCatalog } from '../catalog';
import { updateVideoVisibility, deleteVideo, toggleAdmin, backfillShortIds, resolveShortId } from '../admin';
import { updateMetadata } from '../update_metadata';
import { metadataError } from '../metadata';
import { rateLimit } from '../ratelimit';
import { ipKey } from '../utils';
import {
  FakeD1,
  FakeR2,
  makeEnv,
  sqliteD1,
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
  { match: SQL.shortIdCheck, rows: [] },
];

async function completeWith(bucket: FakeR2, d1 = new FakeD1({ routes: completeRoutes() })) {
  const env = makeEnv({ d1, bucket });
  const token = await generateJWT(env, USER_A, 'a@x.test', 'Alice');
  const res = await uploadComplete(jsonRequest('/api/upload-complete', { token, origin: TEST_ORIGIN, body: { key: KEY, title: 't' } }), env);
  return { res, json: (await res.json()) as Record<string, unknown>, d1 };
}

describe('upload staging', () => {
  it('catalogues the object the browser PUT at its final key, without copying it', async () => {
    const bucket = new FakeR2();
    // gopCount=2, framesPerGop=100 (default) → frameCount=200 to match index sum
    bucket.put(KEY, buildZmbc({ gopCount: 2, frameCount: 200 }));
    const { res } = await completeWith(bucket);
    expect(res.status).toBe(200);
    // The presigned URL names this key, so what was validated is what is
    // served: nothing was copied and nothing was cleared.
    expect(bucket.objects.has(KEY)).toBe(true);
  });

  it('refuses (409) when a re-PUT lands between the read and the write', async () => {
    const bucket = new FakeR2();
    bucket.put(KEY, buildZmbc({ gopCount: 2, frameCount: 200 }));
    const realHead = bucket.head.bind(bucket);
    bucket.head = async (k: string) => {
      // The bytes are already at the final key, so the check is a re-read of
      // the metadata: a second PUT changes the etag under it.
      const object = (await realHead(k)) as { etag: string } | null;
      if (k === KEY && object) return { ...object, etag: 'etag-re-put' };
      return object;
    };
    const { res } = await completeWith(bucket);
    expect(res.status).toBe(409);
    expect(bucket.objects.has(KEY)).toBe(false);
  });

  it('deletes a rejected upload instead of leaving it on the bucket', async () => {
    const bucket = new FakeR2();
    bucket.put(KEY, new Uint8Array(200)); // not a .zmbc
    const { res } = await completeWith(bucket);
    expect(res.status).toBe(422);
    expect(bucket.objects.size).toBe(0);
  });

  it('deletes the upload when the catalog write fails, so nothing uncatalogued is left serving', async () => {
    const bucket = new FakeR2();
    bucket.put(KEY, buildZmbc({ gopCount: 2, frameCount: 200 }));
    const { res } = await completeWith(bucket, new FakeD1({ routes: completeRoutes(), failBatch: true }));
    expect(res.status).toBe(500);
    // The bytes are already at their final key, so keeping them would serve an
    // object no catalog row accounts for. They are dropped instead; the grant
    // is unconsumed, so the uploader presigns and sends the file again.
    expect(bucket.objects.has(KEY)).toBe(false);
  });
});

describe('register throttle', () => {
  it('answers 429 once a network exceeds its hourly registrations', async () => {
    const d1 = new FakeD1({ routes: [{ match: /'register'/, rows: [{ count: 6 }] }] });
    const res = await register(
      jsonRequest('/api/auth/register', { token: null, body: { email: 'a@x.test', password: 'long enough pw', name: 'Al' } }),
      makeEnv({ d1 })
    );
    expect(res.status).toBe(429);
  });
});

describe('login lockout', () => {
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

describe('per-policy limiters', () => {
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

describe('metadata caps', () => {
  it('caps every field, not just the title', () => {
    expect(metadataError({ title: 'x'.repeat(201) })).toBe('invalid title');
    expect(metadataError({ description: 'x'.repeat(5001) })).toBe('invalid description');
    expect(metadataError({ tags: Array(33).fill('t') })).toBe('invalid tags');
    expect(metadataError({ title: 'two\r\nlines' })).toBe('invalid title');
    expect(metadataError({ pouet_id: 'NaN' })).toBe('invalid pouet_id');
    expect(metadataError({ description: 'multi\nline\tok', tags: ['a'], pouet_id: 42 })).toBeNull();
  });
});

describe('catalog listing', () => {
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
describe('admin moderation sticks', () => {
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
        /** The modification trail, oldest first (audit_log). */
        auditRows: () =>
          db
            .prepare('SELECT action, actor_id, actor_name, object_key, detail FROM audit_log ORDER BY id')
            .all(),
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

    it('records an admin visibility change in the trail', async () => {
      const w = await world();
      await w.adminSets('private');
      expect(w.auditRows()).toEqual([
        {
          action: 'video.visibility',
          actor_id: ADMIN,
          actor_name: 'Adm',
          object_key: KEY,
          detail: '{"visibility":"private"}',
        },
      ]);
    });
  });
});

describe('moderation delete', () => {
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
    const trash = (k: string) => k.replace(`${P}u/`, `${P}trash/u/`);
    expect([...bucket.objects.keys()].sort()).toEqual(
      [keys[4], ...keys.slice(0, 4).map(trash)].sort()
    );
  });

  it('moves an AV1 rendition and its sidecars to the trash', async () => {
    const mkv = `${P}u/${USER_A}/a1b2c3-clip.mkv`;
    const stem = mkv.slice(0, -'.mkv'.length);
    const bucket = new FakeR2();
    for (const k of [mkv, `${stem}-thumbgrid.avif`, `${stem}.thumb.avif`]) {
      bucket.put(k, new Uint8Array(1));
    }
    const d1 = new FakeD1({
      routes: [
        { match: /SELECT admin, token_version FROM users/, rows: [{ admin: 1, token_version: 0 }] },
        { match: /INSERT OR REPLACE INTO moderation_tombstones/, rows: [] },
        { match: /DELETE FROM catalog/, rows: [] },
      ],
    });
    const env = makeEnv({ d1, bucket });
    const token = await generateJWT(env, USER_A, 'a@x.test', 'Alice', true);
    expect((await deleteVideo(bearer(token, { method: 'DELETE' }), env, { key: mkv })).status).toBe(200);
    expect([...bucket.objects.keys()].sort()).toEqual([
      `${P}trash/u/${USER_A}/a1b2c3-clip-thumbgrid.avif`,
      `${P}trash/u/${USER_A}/a1b2c3-clip.mkv`,
      `${P}trash/u/${USER_A}/a1b2c3-clip.thumb.avif`,
    ]);
  });
});

describe('JWT secret', () => {
  it('refuses the placeholder secret published in the frontend source', () => {
    const env = { JWT_SECRET: 'zmbc-auth-secret-change-in-production' } as Parameters<typeof getJWTSecret>[0];
    expect(() => getJWTSecret(env)).toThrow(/placeholder/);
    expect(getJWTSecret(makeEnv({ d1: new FakeD1({ routes: [] }) }))).toBe(TEST_JWT_SECRET);
  });
});

describe('route params decoded once', () => {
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

describe('sessions', () => {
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

describe('usernames', () => {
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

describe('admin toggles', () => {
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

/**
 * `resolveShortId` is a PUBLIC endpoint: it must never resolve a video the
 * catalog hides. The security boundary is the `catalog_public` view
 * (`hidden < 2`, `visibility IN ('public','unlisted')`); querying `catalog`
 * or `catalog_meta` directly bypasses it, which is exactly what the
 * "try without status filter" fallback used to do.
 */
describe('resolve short IDs', () => {
  async function world(
    rows: Array<{
      key: string;
      shortId?: string | null;
      hidden?: number;
      title?: string;
      visibility?: string;
    }>,
  ) {
    const db = new DatabaseSync(':memory:');
    db.exec(sql('../../../docs/schema.sql'));
    for (const r of rows) {
      db.prepare(
        "INSERT INTO catalog (object_key, status, short_id, hidden) VALUES (?, 'done', ?, ?)",
      ).run(r.key, r.shortId ?? null, r.hidden ?? 0);
      if (r.title !== undefined) {
        db.prepare('INSERT INTO catalog_meta (object_key, title, visibility) VALUES (?, ?, ?)').run(
          r.key,
          r.title,
          r.visibility ?? 'public',
        );
      }
    }
    const env = makeEnv({ d1: sqliteD1(db) as unknown as FakeD1 });
    const resolve = (v: string) =>
      resolveShortId(
        new Request(`https://api.lowres.stream/api/resolve?v=${encodeURIComponent(v)}`),
        env,
      );
    return { resolve };
  }

  it('resolves a published video by its short id', async () => {
    const { resolve } = await world([
      { key: 'public.zmbc', shortId: 'pub12345', title: 'Public Video' },
    ]);
    const res = await resolve('pub12345');
    expect(res.status).toBe(200);
    expect(((await res.json()) as { key: string }).key).toBe('public.zmbc');
  });

  it('never resolves a moderated/hidden video, by any lookup path', async () => {
    const { resolve } = await world([
      { key: 'hidden.zmbc', shortId: 'hid12345', hidden: 2, title: 'Hidden Video' },
    ]);
    // Short id, slug, object key and title are all public entry points.
    expect((await resolve('hid12345')).status).toBe(404);
    expect((await resolve('hidden-video-0000')).status).toBe(404);
    expect((await resolve('hidden.zmbc')).status).toBe(404);
    expect((await resolve('Hidden Video')).status).toBe(404);
  });

  it('never resolves a private/unlisted-only video by its short id', async () => {
    const { resolve } = await world([
      { key: 'private.zmbc', shortId: 'prv12345', title: 'Private Video', visibility: 'private' },
    ]);
    expect((await resolve('prv12345')).status).toBe(404);
  });
});

describe('backfill short IDs', () => {
  async function setup() {
    const db = new DatabaseSync(':memory:');
    db.exec(sql('../../../docs/schema.sql'));
    db.exec(`
      INSERT INTO users (user_id, email, name, password_hash, admin, created_at, updated_at)
      VALUES ('u-adm', 'adm@x.test', 'Adm', 'x', 1, 0, 0),
             ('u-usr', 'usr@x.test', 'Usr', 'x', 0, 0, 0);
      INSERT INTO catalog (object_key, status, last_modified)
      VALUES ('v1.zmbc', 'done', '2026-01-01'),
             ('v2.zmbc', 'done', '2026-01-02');
      INSERT INTO catalog_meta (object_key, title, visibility)
      VALUES ('v1.zmbc', 'First Video', 'public'),
             ('v2.zmbc', 'Second Video', 'public');
    `);
    const env = makeEnv({ d1: sqliteD1(db) as unknown as FakeD1 });
    const adminToken = await generateJWT(env, 'u-adm', 'adm@x.test', 'Adm', true);
    const userToken = await generateJWT(env, 'u-usr', 'usr@x.test', 'Usr', false);
    return { db, env, adminToken, userToken };
  }

  it('rejects unauthenticated and non-admin requests', async () => {
    const { env, userToken } = await setup();
    const noAuth = new Request('https://api.lowres.stream/api/admin/backfill', { method: 'POST' });
    expect((await backfillShortIds(noAuth, env)).status).toBe(403);

    const nonAdmin = bearer(userToken, { method: 'POST', url: 'https://api.lowres.stream/api/admin/backfill' });
    expect((await backfillShortIds(nonAdmin, env)).status).toBe(403);
  });

  it('rejects requests with invalid origin (CSRF)', async () => {
    const { env, adminToken } = await setup();
    const badOrigin = new Request('https://api.lowres.stream/api/admin/backfill', {
      method: 'POST',
      headers: {
        Authorization: `Bearer ${adminToken}`,
        Origin: 'https://malicious.test',
      },
    });
    expect((await backfillShortIds(badOrigin, env)).status).toBe(403);
  });

  it('populates missing short_id and catalog_meta.id for matching entries', async () => {
    const { db, env, adminToken } = await setup();
    const req = bearer(adminToken, { method: 'POST', url: 'https://api.lowres.stream/api/admin/backfill' });
    const res = await backfillShortIds(req, env);
    expect(res.status).toBe(200);
    const body = (await res.json()) as { updated: number };
    expect(body.updated).toBe(2);

    // Verify rows in db now have short_id and meta.id set
    const rows = db.prepare('SELECT c.object_key, c.short_id, m.id FROM catalog c JOIN catalog_meta m ON m.object_key = c.object_key').all() as any[];
    expect(rows).toHaveLength(2);
    for (const r of rows) {
      expect(r.short_id).toMatch(/^[0-9a-f]{8}$/);
      expect(r.id).toMatch(/^[a-z0-9-]+-[0-9a-f]{4}$/);
    }

    // A second run updates 0 rows
    const res2 = await backfillShortIds(req, env);
    expect(((await res2.json()) as any).updated).toBe(0);
  });
});

