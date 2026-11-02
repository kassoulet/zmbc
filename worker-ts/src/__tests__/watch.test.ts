// Watch telemetry (`watch.ts`): the public record route stores the viewer's
// account-or-address, and the aggregate answers the stats tab. Runs
// docs/schema.sql on a real SQLite database behind the D1 surface.

import { describe, it, expect } from 'vitest';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
// via require: vite 5 does not know `node:sqlite` and strips the prefix.
const { DatabaseSync } = createRequire(import.meta.url)('node:sqlite');
import { recordWatch, listWatch, watchTotals } from '../watch';
import { FakeD1, makeEnv } from './helpers';

const schema = readFileSync(new URL('../../../docs/schema.sql', import.meta.url), 'utf8');

const KEY = 'lowres-stream/u/alice/0a1b2c-demo.zmbc';

function world() {
  const db = new DatabaseSync(':memory:');
  db.exec(schema);
  const stmt = (q: string, params: unknown[] = []): any => ({
    bind: (...p: unknown[]) => stmt(q, p),
    run: async () => ({ success: true, results: db.prepare(q).all(...params) }),
    first: async () => db.prepare(q).get(...params) ?? null,
    all: async () => ({ results: db.prepare(q).all(...params) }),
  });
  const d1 = {
    prepare: (q: string) => stmt(q),
    batch: async (ss: any[]) => Promise.all(ss.map((x) => x.run())),
  };
  const env = makeEnv({ d1: d1 as unknown as FakeD1 });
  const post = (ip: string, body: unknown) =>
    recordWatch(
      new Request('https://api.lowres.stream/api/watch', {
        method: 'POST',
        headers: { 'CF-Connecting-IP': ip, 'Content-Type': 'application/json' },
        body: JSON.stringify(body),
      }),
      env
    );
  return { db, env, post };
}

describe('watch telemetry', () => {
  it('records an anonymous watch with the client address', async () => {
    const w = world();
    const res = await w.post('203.0.113.7', { key: KEY });
    expect(res.status).toBe(202);
    expect(w.db.prepare('SELECT object_key, user_id, ip FROM watch_events').all()).toEqual([
      { object_key: KEY, user_id: null, ip: '203.0.113.7' },
    ]);
  });

  it('refuses a key that is not a video, writing nothing', async () => {
    const w = world();
    const res = await w.post('203.0.113.7', { key: 'lowres-stream/manifest.json' });
    expect(res.status).toBe(400);
    expect(w.db.prepare('SELECT COUNT(*) AS c FROM watch_events').get()).toEqual({ c: 0 });
  });

  it('counts viewers by account where there is one, address otherwise', async () => {
    const w = world();
    const insert = w.db.prepare(
      'INSERT INTO watch_events (created_at, object_key, user_id, ip) VALUES (?, ?, ?, ?)'
    );
    const now = Math.floor(Date.now() / 1000);
    // u1 on two networks is ONE viewer; the same address twice is ONE.
    insert.run(now, KEY, 'u1', '198.51.100.1');
    insert.run(now, KEY, 'u1', '198.51.100.2');
    insert.run(now - 86400, KEY, null, '203.0.113.9');
    insert.run(now - 86400, KEY, null, '203.0.113.9');

    const totals = await watchTotals(w.env, now);
    expect(totals.totalWatches).toBe(4);
    expect(totals.uniqueViewers).toBe(2);
    expect(totals.watchesToday).toBe(2);
    expect(totals.topWatches).toEqual([{ object_key: KEY, title: null, watches: 4, viewers: 2 }]);
  });

  it('keeps the trace admin-only', async () => {
    const w = world();
    const res = await listWatch(new Request('https://api.lowres.stream/api/admin/watch'), w.env);
    expect(res.status).toBe(403);
  });
});
