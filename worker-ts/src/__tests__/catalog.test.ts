// GET /api/catalog read cost: one unpaged query for browse,
// an indexed `?id=` lookup, a body ETag with 304s, and an edge cache keyed on
// the normalised URL. Runs docs/schema.sql on a real SQLite database.

import { describe, it, expect, afterEach, vi } from 'vitest';
import { URL } from 'node:url';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
// via require: vite 5 does not know `node:sqlite` and strips the prefix.
const { DatabaseSync } = createRequire(import.meta.url)('node:sqlite');
import { getCatalog } from '../catalog';
import { SESSION_COOKIE, generateJWT } from '../auth';
import { FakeD1, makeEnv } from './helpers';

const schema = readFileSync(new URL('../../../docs/schema.sql', import.meta.url), 'utf8');

/** A real SQLite catalog behind the D1 surface getCatalog uses; `sql`
 *  records every statement so tests can count D1 work. */
function world(rows: [key: string, id: string, visibility: string, lastModified: string][]) {
  const db = new DatabaseSync(':memory:');
  db.exec(schema);
  for (const [key, id, visibility, lm] of rows) {
    db.prepare("INSERT INTO catalog (object_key, status, last_modified, media_type) VALUES (?, 'done', ?, 'zmbc')").run(key, lm);
    db.prepare('INSERT INTO catalog_meta (object_key, id, title, visibility) VALUES (?, ?, ?, ?)').run(key, id, id, visibility);
  }
  const sql: string[] = [];
  const stmt = (q: string, params: unknown[] = []): any => ({
    bind: (...p: unknown[]) => stmt(q, p),
    run: async () => (sql.push(q), { success: true, results: db.prepare(q).all(...params) }),
    // `authenticate()` reads users through `.first()` on a keyed request.
    first: async () => (sql.push(q), db.prepare(q).get(...params) ?? null),
  });
  const d1 = { prepare: (q: string) => stmt(q), batch: async (ss: any[]) => Promise.all(ss.map((x) => x.run())) };
  const env = makeEnv({ d1: d1 as unknown as FakeD1 });
  const get = (query: string, headers: Record<string, string> = {}) =>
    getCatalog(new Request(`https://api.lowres.stream/api/catalog${query}`, { headers }), env);
  return { db, sql, env, get };
}

const ROWS: [string, string, string, string][] = [
  ['a.zmbc', 'a-0001', 'public', '2026-01-01'],
  ['b.zmbc', 'b-0002', 'public', '2026-03-01'],
  ['c.zmbc', 'c-0003', 'unlisted', '2026-02-01'],
];

afterEach(() => vi.unstubAllGlobals());

describe('catalog reads', () => {
  it('?all=1 lists everything public in one query, without COUNT', async () => {
    const w = world(ROWS);
    const body = (await (await w.get('?all=1&limit=1&offset=1')).json()) as any;
    expect(body.entries.map((e: any) => e.object_key)).toEqual(['b.zmbc', 'a.zmbc']);
    expect(body).toMatchObject({ total: 2, offset: 0, limit: 5000 });
    expect(w.sql.join('\n')).not.toMatch(/COUNT/);
    expect(w.sql).toHaveLength(2); // page + MAX(catalog_version), one batch
  });

  it('keeps the paged API (COUNT + LIMIT/OFFSET) for other callers', async () => {
    const w = world(ROWS);
    const body = (await (await w.get('?limit=1&offset=1')).json()) as any;
    expect(body.entries.map((e: any) => e.object_key)).toEqual(['a.zmbc']);
    expect(body).toMatchObject({ total: 2, offset: 1, limit: 1 });
  });

  it('?id= returns that public video only, through idx_catalog_meta_id', async () => {
    const w = world(ROWS);
    const ids = async (q: string) => ((await (await w.get(q)).json()) as any).entries.map((e: any) => e.id);
    expect(await ids('?id=a-0001&limit=1')).toEqual(['a-0001']);
    // A repeated param answers its FIRST value, the one the cache key holds.
    expect(await ids('?id=a-0001&id=b-0002&limit=1')).toEqual(['a-0001']);
    expect(await ids('?id=c-0003&limit=1')).toEqual([]); // unlisted: exact key only
    const plan = w.db
      .prepare("EXPLAIN QUERY PLAN SELECT * FROM catalog_public WHERE id = ? AND (visibility IS NULL OR visibility = 'public')")
      .all('a-0001')
      .map((r: any) => r.detail)
      .join(' | ');
    expect(plan).toContain('idx_catalog_meta_id');
    expect(w.db.prepare('SELECT media_type FROM catalog_public WHERE object_key = ?').get('a.zmbc')).toEqual({ media_type: 'zmbc' });
    expect(w.db.prepare('SELECT COUNT(*) AS c FROM catalog_public WHERE media_type = ?').get('av1_mkv')).toEqual({ c: 0 });
    // The public view lists only media_type = 'zmbc'; an AV1 rendition must not
    // become a listed card before playback ships.
    expect(
      w.db
        .prepare("SELECT COUNT(*) AS c FROM catalog_public WHERE media_type = 'av1_mkv'")
        .get(),
    ).toEqual({ c: 0 });
  });

  it('answers If-None-Match with 304 until the catalog changes', async () => {
    const w = world(ROWS);
    w.db.exec("UPDATE catalog_meta SET catalog_version = 9 WHERE object_key = 'b.zmbc'");
    const first = await w.get('?all=1');
    const etag = first.headers.get('ETag')!;
    expect(etag).toMatch(/^"[0-9a-f]{32}"$/);
    expect(first.headers.get('Cache-Control')).toMatch(/public, max-age=30, stale-while-revalidate/);
    const again = await w.get('?all=1', { 'If-None-Match': `W/${etag}` });
    expect(again.status).toBe(304);
    expect(await again.text()).toBe('');
    // An edit to a row that is not the max catalog_version still changes it.
    w.db.exec("UPDATE catalog_meta SET title = 'renamed' WHERE object_key = 'a.zmbc'");
    expect(w.db.prepare('SELECT MAX(catalog_version) AS v FROM catalog_meta').get().v).toBe(9);
    const changed = await w.get('?all=1', { 'If-None-Match': etag });
    expect(changed.status).toBe(200);
    expect(changed.headers.get('ETag')).not.toBe(etag);
  });

  it('serves repeat requests from the edge cache, keyed on the normalised URL', async () => {
    const store = new Map<string, Response>();
    vi.stubGlobal('caches', {
      default: {
        match: async (r: Request) => store.get(r.url)?.clone(),
        put: async (r: Request, res: Response) => void store.set(r.url, res),
      },
    });
    const w = world(ROWS);
    const first = await w.get('?all=1&featured=false');
    expect(first.status).toBe(200);
    expect(w.sql).toHaveLength(2);
    // Reordered + junk params, any Authorization: same entry, no D1 work.
    const hit = await w.get('?zz=1&featured=false&all=1', { Authorization: 'Bearer x' });
    expect(hit.status).toBe(200);
    expect(((await hit.json()) as any).entries).toHaveLength(2);
    expect(w.sql).toHaveLength(2);
    const notModified = await w.get('?all=1&featured=false', { 'If-None-Match': first.headers.get('ETag')! });
    expect(notModified.status).toBe(304);
    expect(w.sql).toHaveLength(2);
    expect([...store.keys()]).toEqual(['https://api.lowres.stream/api/catalog?all=1&featured=false']);
  });

  it('`?fresh=` skips the edge read but refreshes the entry, without forking the key', async () => {
    const store = new Map<string, Response>();
    vi.stubGlobal('caches', {
      default: {
        match: async (r: Request) => store.get(r.url)?.clone(),
        put: async (r: Request, res: Response) => void store.set(r.url, res),
      },
    });
    const w = world(ROWS);
    await w.get('?all=1');
    expect(w.sql).toHaveLength(2);
    // A new upload lands; the cached listing is now stale.
    w.db.exec("INSERT INTO catalog (object_key, status, last_modified, media_type) VALUES ('new.zmbc', 'done', '2026-04-01', 'zmbc')");
    w.db.exec("INSERT INTO catalog_meta (object_key, id, title, visibility) VALUES ('new.zmbc', 'n-0004', 'n-0004', 'public')");
    const stale = await w.get('?all=1');
    expect(w.sql).toHaveLength(2); // still the cache
    expect(((await stale.json()) as any).entries.map((e: any) => e.object_key)).not.toContain('new.zmbc');

    const fresh = await w.get('?all=1&fresh=123');
    expect(w.sql).toHaveLength(4); // recomputed
    expect(((await fresh.json()) as any).entries.map((e: any) => e.object_key)).toContain('new.zmbc');
    // The recomputed listing replaced the stale entry for everyone.
    const after = await w.get('?all=1');
    expect(w.sql).toHaveLength(4);
    expect(((await after.json()) as any).entries.map((e: any) => e.object_key)).toContain('new.zmbc');
    expect([...store.keys()]).toEqual(['https://api.lowres.stream/api/catalog?all=1']);
  });
});

// ── `?key=` with a session ──────────────────────────────────────────────────
//
// `catalog_public` drops every row above the private ceiling — including, to
// its own uploader, the video the studio is trying to prefill. A keyed request
// that carries a session reads `catalog_owner` instead, and the WHERE clause it
// adds is what stops that view from being a public hole.

const OWNER = 'ua4380fcb';
const STRANGER = 'ub5c6d7e8';
const ADMIN = 'uadmin01f';
const PRIVATE_KEY = 'lowres-stream/u/ua4380fcb/d2229f-private.zmbc';

/** ROWS plus a private video owned by OWNER (`hidden = 2`, `private`) and the
 *  three accounts a lookup can authenticate as. */
function privateWorld() {
  const w = world([...ROWS, [PRIVATE_KEY, 'p-0009', 'private', '2026-04-01']]);
  w.db.prepare('UPDATE catalog SET hidden = 2 WHERE object_key = ?').run(PRIVATE_KEY);
  w.db.prepare('UPDATE catalog_meta SET uploader = ? WHERE object_key = ?').run(OWNER, PRIVATE_KEY);
  const user = w.db.prepare(
    'INSERT INTO users (user_id, email, name, password_hash, admin, created_at, updated_at) VALUES (?, ?, ?, ?, ?, 0, 0)',
  );
  user.run(OWNER, 'owner@x.test', 'Owner', 'x', 0);
  user.run(STRANGER, 'stranger@x.test', 'Stranger', 'x', 0);
  user.run(ADMIN, 'admin@x.test', 'Admin', 'x', 1);
  return w;
}

type PrivateWorld = ReturnType<typeof privateWorld>;

async function keyed(
  w: PrivateWorld,
  userId: string,
  isAdmin = false,
  query = `?key=${encodeURIComponent(PRIVATE_KEY)}&limit=1`,
) {
  const token = await generateJWT(w.env, userId, `${userId}@x.test`, userId, isAdmin);
  const res = await w.get(query, { Cookie: `${SESSION_COOKIE}=${token}` });
  return { res, body: (await res.json()) as any };
}

describe('?key= with a session', () => {
  it('returns a private video to its uploader, uncached', async () => {
    const store = new Map<string, Response>();
    vi.stubGlobal('caches', {
      default: {
        match: async (r: Request) => store.get(r.url)?.clone(),
        put: async (r: Request, res: Response) => void store.set(r.url, res),
      },
    });
    const w = privateWorld();
    const { res, body } = await keyed(w, OWNER);

    expect(res.status).toBe(200);
    expect(body.entries.map((e: any) => e.object_key)).toEqual([PRIVATE_KEY]);
    expect(body.entries[0]).toMatchObject({ visibility: 'private', uploader: OWNER });
    expect(w.sql.join('\n')).toContain('FROM catalog_owner');
    // Caller-dependent: marked private and never written to the shared edge.
    expect(res.headers.get('Cache-Control')).toBe('private, no-store');
    expect([...store.keys()]).toEqual([]);
  });

  it('returns it to an admin', async () => {
    const { body } = await keyed(privateWorld(), ADMIN, true);
    expect(body.entries.map((e: any) => e.object_key)).toEqual([PRIVATE_KEY]);
  });

  it('keeps it from another signed-in user, who still reads public keys', async () => {
    const w = privateWorld();
    expect((await keyed(w, STRANGER)).body.entries).toEqual([]);
    // The wider view is not a wider listing: public rows answer as before.
    const pub = await keyed(w, STRANGER, false, '?key=a.zmbc&limit=1');
    expect(pub.body.entries.map((e: any) => e.object_key)).toEqual(['a.zmbc']);
  });

  it('keeps it from an anonymous request, which never reads catalog_owner', async () => {
    const w = privateWorld();
    const res = await w.get(`?key=${encodeURIComponent(PRIVATE_KEY)}&limit=1`);
    expect(((await res.json()) as any).entries).toEqual([]);
    expect(w.sql.join('\n')).toContain('FROM catalog_public');
    expect(w.sql.join('\n')).not.toContain('catalog_owner');
  });
});
