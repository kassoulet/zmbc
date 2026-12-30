// PATCH /api/catalog/:key — the thumbnail a studio user picks.
//
// The regression this pins: the studio sent `thumbnail_gop` on save and the
// endpoint's field allowlist did not name it, so the request answered 200
// while silently dropping the choice — reloading the page showed the old
// thumbnail, which is what the operator reported as "selecting a GOP does
// nothing". Runs against a real SQLite database built from docs/schema.sql,
// so the stored column is the one the catalogue actually reads.

import { afterEach, describe, expect, it, vi } from 'vitest';
import { URL } from 'node:url';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
// via require: vite 5 does not know `node:sqlite` and strips the prefix.
const { DatabaseSync } = createRequire(import.meta.url)('node:sqlite');

import { generateJWT } from '../auth';
import { getCatalog } from '../catalog';
import { updateMetadata } from '../update_metadata';
import { makeEnv, sqliteD1, TEST_ORIGIN, USER_A } from './helpers';

const KEY = 'lowres-stream/u/ua1/abc123-demo.zmbc';

const schema = readFileSync(new URL('../../../docs/schema.sql', import.meta.url), 'utf8');

/** A catalog with one video, owned by USER_A, and no thumbnail chosen. */
function world() {
  const db = new DatabaseSync(':memory:');
  db.exec(schema);
  db.prepare(
    `INSERT INTO users (user_id, email, name, password_hash, admin, created_at, updated_at)
     VALUES (?1, 'a@x.test', 'Alice', 'x', 0, 0, 0)`
  ).run(USER_A);
  db.prepare(
    `INSERT INTO catalog (object_key, status, owner_id, media_type) VALUES (?1, 'done', ?2, 'zmbc')`
  ).run(KEY, USER_A);
  db.prepare(
    `INSERT INTO catalog_meta (object_key, title, visibility) VALUES (?1, 'Title', 'public')`
  ).run(KEY);
  return db;
}

async function patch(db: any, body: Record<string, unknown>) {
  const env = makeEnv({ d1: sqliteD1(db) });
  const token = await generateJWT(env, USER_A, 'a@x.test', 'Alice');
  const req = new Request('https://api.lowres.stream/api/catalog/x', {
    method: 'PATCH',
    headers: {
      Authorization: `Bearer ${token}`,
      Origin: TEST_ORIGIN,
      'Content-Type': 'application/json',
    },
    body: JSON.stringify(body),
  });
  return updateMetadata(req, env, { key: KEY });
}

/** A read path over the same SQLite file, shaped like the D1 surface
 *  `getCatalog` uses, so the assertion runs the catalogue's own SQL. */
function reader(db: any) {
  const stmt = (q: string, params: unknown[] = []): any => ({
    bind: (...p: unknown[]) => stmt(q, p),
    run: async () => ({ success: true, results: db.prepare(q).all(...params) }),
    first: async () => db.prepare(q).get(...params) ?? null,
  });
  const d1 = {
    prepare: (q: string) => stmt(q),
    batch: async (ss: any[]) => Promise.all(ss.map((x) => x.run())),
  };
  const env = makeEnv({ d1: d1 as any });
  return (query: string) =>
    getCatalog(new Request(`https://api.lowres.stream/api/catalog${query}`), env);
}

const row = (db: any) =>
  db
    .prepare('SELECT thumbnail_gop, thumbnail_keyframe FROM catalog_meta WHERE object_key = ?1')
    .get(KEY) as { thumbnail_gop: number | null; thumbnail_keyframe: number | null };

afterEach(() => vi.unstubAllGlobals());

describe('thumbnail GOP on PATCH', () => {
  it('stores the GOP a studio user picked', async () => {
    const db = world();

    expect((await patch(db, { thumbnail_gop: 14, thumbnail_keyframe: 700 })).status).toBe(200);

    expect(row(db)).toEqual({ thumbnail_gop: 14, thumbnail_keyframe: 700 });
  });

  it('keeps GOP 0 instead of treating it as unset', async () => {
    const db = world();

    expect((await patch(db, { thumbnail_gop: 0, thumbnail_keyframe: 0 })).status).toBe(200);

    // Stored as 0, not NULL: row 0 is the first GOP, a real choice.
    expect(row(db)).toEqual({ thumbnail_gop: 0, thumbnail_keyframe: 0 });
  });

  it('floors a fractional GOP and refuses a negative one', async () => {
    const db = world();

    expect((await patch(db, { thumbnail_gop: 3.9, thumbnail_keyframe: 195 })).status).toBe(200);
    expect(row(db).thumbnail_gop).toBe(3);

    expect((await patch(db, { thumbnail_gop: -1 })).status).toBe(400);
    expect(row(db).thumbnail_gop).toBe(3); // unchanged
  });

  it('reads the picked GOP back through the catalogue, including GOP 0', async () => {
    const db = world();
    const get = reader(db);
    const lookup = async () =>
      ((await (await get(`?key=${encodeURIComponent(KEY)}&limit=1`)).json()) as any).entries[0];

    expect((await patch(db, { thumbnail_gop: 14, thumbnail_keyframe: 700 })).status).toBe(200);
    // This is the reload the operator saw unchanged: the keyed read is what
    // the studio prefills from, so it must carry the choice back.
    expect(await lookup()).toMatchObject({ thumbnail_gop: 14, thumbnail_keyframe: 700 });

    expect((await patch(db, { thumbnail_gop: 0, thumbnail_keyframe: 0 })).status).toBe(200);
    const first = await lookup();
    expect(first.thumbnail_gop).toBe(0); // not undefined: GOP 0 is a choice
    expect(first.thumbnail_keyframe).toBe(0);
  });

  it('drops the cached listing so the new thumbnail shows immediately', async () => {
    const db = world();
    const deleted: string[] = [];
    // `caches` is a Workers global; vitest has none, so the purge is a no-op
    // there unless a test supplies one.
    vi.stubGlobal('caches', {
      default: { delete: async (k: Request) => (deleted.push(k.url), true) },
    });
    try {
      expect((await patch(db, { thumbnail_gop: 14, thumbnail_keyframe: 700 })).status).toBe(200);
    } finally {
      vi.unstubAllGlobals();
    }

    // The browse grid's edge entry, or a card keeps the old cell.
    expect(deleted).toContain('https://api.lowres.stream/api/catalog?all=1');
    // And the cached single-video lookups for this row.
    expect(deleted.some((u) => u.includes(`key=${encodeURIComponent(KEY)}`))).toBe(true);
  });

  it('still ignores the server-derived grid key', async () => {
    const db = world();

    // `thumbnail` is derived from the uploaded grid, never request text.
    expect((await patch(db, { thumbnail: 'https://evil.example/x.png' })).status).toBe(200);

    const stored = db
      .prepare('SELECT thumbnail FROM catalog_meta WHERE object_key = ?1')
      .get(KEY) as { thumbnail: string | null };
    expect(stored.thumbnail).toBeNull();
  });
});
