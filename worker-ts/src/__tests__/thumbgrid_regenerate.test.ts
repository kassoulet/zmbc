// Who may queue a thumbgrid regeneration: the video's owner (the studio's
// button is theirs) or an admin. Runs against a real SQLite database built from
// docs/schema.sql, so the ownership read, the UPDATE and the audit insert are
// the SQL the Worker actually executes.
//
// The regression this pins: the endpoint was admin-only, so an uploader whose
// own grid had gone missing got 403 {"error":"admin required"} from a button
// the studio showed them.

import { describe, expect, it } from 'vitest';
import { URL } from 'node:url';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
const { DatabaseSync } = createRequire(import.meta.url)('node:sqlite');

import { generateJWT } from '../auth';
import { regenerateThumbgrid } from '../admin';
import { makeEnv, sqliteD1, TEST_ORIGIN, USER_A } from './helpers';

const KEY = 'lowres-stream/u/ua1/abc123-demo.zmbc';
const STRANGER = 'user-stranger';
const ADMIN = 'user-admin';
const GRID = 'lowres-stream/u/ua1/abc123-demo-thumbgrid.avif';

const schema = readFileSync(new URL('../../../docs/schema.sql', import.meta.url), 'utf8');

/** A catalog with one video, owned by USER_A, whose thumbgrid exists. */
function world() {
  const db = new DatabaseSync(':memory:');
  db.exec(schema);
  const insertUser = db.prepare(
    `INSERT INTO users (user_id, email, name, password_hash, admin, created_at, updated_at)
     VALUES (?1, ?2, ?3, 'x', ?4, 0, 0)`
  );
  insertUser.run(USER_A, 'a@x.test', 'Alice', 0);
  insertUser.run(STRANGER, 's@x.test', 'Sam', 0);
  insertUser.run(ADMIN, 'admin@x.test', 'Root', 1);
  db.prepare(
    `INSERT INTO catalog (object_key, status, owner_id, thumbgrid) VALUES (?1, 'done', ?2, ?3)`
  ).run(KEY, USER_A, GRID);
  return db;
}

const grid = (db: any): string | null =>
  (db.prepare('SELECT thumbgrid FROM catalog WHERE object_key = ?1').get(KEY) as any)?.thumbgrid ?? null;

const trail = (db: any): any[] =>
  db.prepare('SELECT action, actor_id, object_key FROM audit_log ORDER BY id').all();

async function regen(db: any, userId: string, key = KEY) {
  const env = makeEnv({ d1: sqliteD1(db) });
  const token = await generateJWT(env, userId, 'x@x.test', 'X');
  const req = new Request('https://api.lowres.stream/api/admin/thumbgrid/regenerate', {
    method: 'POST',
    headers: {
      Authorization: `Bearer ${token}`,
      Origin: TEST_ORIGIN,
      'Content-Type': 'application/json',
    },
    body: JSON.stringify({ key }),
  });
  return regenerateThumbgrid(req, env);
}

describe('thumbgrid regeneration', () => {
  it('queues it for the video owner', async () => {
    const db = world();
    const res = await regen(db, USER_A);
    expect(res.status).toBe(200);
    expect(await res.json()).toMatchObject({ ok: true });

    // The queue marker replaces the path. `''`, not NULL: the consumer picks
    // out an explicit request, where NULL means "never had a grid".
    expect(grid(db)).toBe('');
    expect(trail(db)).toEqual([
      { action: 'video.thumbgrid_regenerate', actor_id: USER_A, object_key: KEY },
    ]);
  });

  it('queues it for an admin who does not own the video', async () => {
    const db = world();
    expect((await regen(db, ADMIN)).status).toBe(200);
    expect(grid(db)).toBe('');
  });

  it('refuses a stranger and leaves the grid and the trail alone', async () => {
    const db = world();
    const res = await regen(db, STRANGER);
    expect(res.status).toBe(403);
    expect(await res.json()).toMatchObject({ error: 'not authorized to regenerate this video' });
    expect(grid(db)).toBe(GRID);
    expect(trail(db)).toEqual([]);
  });

  it('is a 404 for a key that is not in the catalog', async () => {
    const db = world();
    const res = await regen(db, USER_A, 'lowres-stream/u/ua1/nope.zmbc');
    expect(res.status).toBe(404);
    expect(trail(db)).toEqual([]);
  });
});
