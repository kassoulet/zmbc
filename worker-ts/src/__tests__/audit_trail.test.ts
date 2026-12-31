// The other end of the admin Activity tab: what a metadata edit leaves in
// `audit_log`. Runs against a real SQLite database built from
// docs/schema.sql, so the catalog write and the audit insert are the SQL the
// Worker actually executes.

import { describe, expect, it } from 'vitest';
import { URL } from 'node:url';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
// via require: vite 5 does not know `node:sqlite` and strips the prefix.
const { DatabaseSync } = createRequire(import.meta.url)('node:sqlite');

import { generateJWT } from '../auth';
import { updateMetadata } from '../update_metadata';
import { makeEnv, sqliteD1, TEST_ORIGIN, USER_A } from './helpers';

const KEY = 'lowres-stream/u/ua1/abc123-demo.zmbc';
const KEEPER = 'user-keeper';

const schema = readFileSync(new URL('../../../docs/schema.sql', import.meta.url), 'utf8');

/** A catalog with one video, owned by USER_A. */
function world() {
  const db = new DatabaseSync(':memory:');
  db.exec(schema);
  db.prepare(
    `INSERT INTO users (user_id, email, name, password_hash, admin, created_at, updated_at)
     VALUES (?1, 'a@x.test', 'Alice', 'x', 0, 0, 0), (?2, 'k@x.test', 'Keeper', 'x', 0, 0, 0)`
  ).run(USER_A, KEEPER);
  db.prepare(
    `INSERT INTO catalog (object_key, status, owner_id) VALUES (?1, 'done', ?2)`
  ).run(KEY, USER_A);
  db.prepare(
    `INSERT INTO catalog_meta (object_key, title, tags, visibility) VALUES (?1, 'Old title', '["x"]', 'public')`
  ).run(KEY);
  return db;
}

interface TrailRow {
  action: string;
  actor_id: string | null;
  actor_name: string | null;
  object_key: string | null;
  detail: string | null;
}

const trail = (db: any): TrailRow[] =>
  db.prepare('SELECT action, actor_id, actor_name, object_key, detail FROM audit_log ORDER BY id').all();

async function patch(db: any, body: Record<string, unknown>, userId = USER_A) {
  const env = makeEnv({ d1: sqliteD1(db) });
  const token = await generateJWT(env, userId, 'a@x.test', 'Alice');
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

describe('metadata edits in the trail', () => {
  it('records who edited what, with old → new for the changed fields only', async () => {
    const db = world();

    const res = await patch(db, {
      title: 'New title',
      tags: ['a', 'b'],
      visibility: 'public', // already public: not a change
      description: 'Same as it never was', // was NULL: a change
    });
    expect(res.status).toBe(200);

    const rows = trail(db);
    expect(rows).toHaveLength(1);
    expect(rows[0]).toMatchObject({
      action: 'video.update',
      actor_id: USER_A,
      actor_name: 'Alice',
      object_key: KEY,
    });
    // Only the fields that changed, each with the value it had before.
    expect(JSON.parse(rows[0].detail!)).toEqual({
      changes: {
        title: { from: 'Old title', to: 'New title' },
        description: { from: null, to: 'Same as it never was' },
        tags: { from: '["x"]', to: '["a","b"]' },
      },
    });

    // The row is what the catalog now holds, not just what was sent.
    const row = db.prepare('SELECT title, tags, description FROM catalog_meta WHERE object_key = ?1').get(KEY);
    expect(row).toMatchObject({ title: 'New title', tags: '["a","b"]', description: 'Same as it never was' });
  });

  it('adds nothing when a save changes nothing', async () => {
    const db = world();
    expect((await patch(db, { title: 'New title' })).status).toBe(200);
    expect((await patch(db, { title: 'New title' })).status).toBe(200);
    expect(trail(db)).toHaveLength(1);
  });

  it('refuses someone else and records nothing', async () => {
    const db = world();
    expect((await patch(db, { title: 'Hijacked' }, KEEPER)).status).toBe(403);
    expect(trail(db)).toEqual([]);
  });
});
