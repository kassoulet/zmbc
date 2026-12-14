import { describe, expect, it } from 'vitest';

import { AUDIT_RETENTION_SECS, audit, diffFields } from '../audit';
import { FakeD1, makeEnv, type D1Route, type Row } from './helpers';

const INSERT = /^INSERT INTO audit_log/;
const ACTOR = /^SELECT name FROM users/;

function setup(routes: D1Route[]) {
  const d1 = new FakeD1({ routes });
  const env = makeEnv({ d1 });
  return { d1, env };
}

/** The audit row a test executed, as `[sql, params]`. */
function insertOf(d1: FakeD1): { sql: string; params: unknown[] } {
  const found = d1.executed.find((s) => INSERT.test(s.sql));
  if (!found) throw new Error('no audit_log insert was executed');
  return found;
}

describe('audit()', () => {
  it('records the action, its object and the JSON detail', async () => {
    const { d1, env } = setup([
      { match: ACTOR, rows: [{ name: 'dev' }] as Row[] },
      { match: INSERT, rows: [] },
    ]);

    await audit(env, {
      action: 'video.visibility',
      actorId: 'uc9b87912',
      objectKey: 'lowres-stream/u/uc9b87912/x.zmbc',
      detail: { visibility: 'private' },
    });

    const row = insertOf(d1);
    expect(row.params).toHaveLength(7);
    // created_at, action, actor_id, actor_name, object_key, subject_id, detail
    expect(typeof row.params[0]).toBe('number');
    expect(row.params[1]).toBe('video.visibility');
    expect(row.params[2]).toBe('uc9b87912');
    expect(row.params[3]).toBe('dev'); // resolved from the account
    expect(row.params[4]).toBe('lowres-stream/u/uc9b87912/x.zmbc');
    expect(row.params[5]).toBeNull();
    expect(JSON.parse(String(row.params[6]))).toEqual({ visibility: 'private' });
  });

  it('takes an explicit actor name (a service) without a users lookup', async () => {
    const { d1, env } = setup([{ match: INSERT, rows: [] }]);

    await audit(env, {
      action: 'video.recompress',
      actorName: 'catalog-poller',
      objectKey: 'lowres-stream/x/z.zmbc',
    });

    const row = insertOf(d1);
    expect(row.params[3]).toBe('catalog-poller');
    expect(row.params[6]).toBeNull(); // no detail
    expect(d1.executed.some((s) => ACTOR.test(s.sql))).toBe(false);
  });

  it('never fails the request it records', async () => {
    // An unmatched statement makes the fake D1 throw, like a real D1 outage.
    const { env } = setup([]);
    await expect(
      audit(env, { action: 'video.delete', objectKey: 'lowres-stream/x/y.zmbc' })
    ).resolves.toBeUndefined();
  });

  it('keeps half a year of trail', () => {
    expect(AUDIT_RETENTION_SECS).toBe(180 * 24 * 60 * 60);
  });
});

describe('diffFields', () => {
  it('reports only the fields that change', () => {
    const changes = diffFields(
      { title: 'Old', description: 'same', tags: '["a"]' },
      { title: 'New', description: 'same', tags: ['a'] }
    );
    expect(changes).toEqual({ title: { from: 'Old', to: 'New' } });
  });

  it('treats an absent value and null alike, and normalises what D1 stores', () => {
    const changes = diffFields(
      { visibility: null, hidden: 0, title: null },
      { visibility: null, hidden: false, title: undefined }
    );
    expect(changes).toEqual({});
  });

  it('stringifies arrays the way the column stores them', () => {
    const changes = diffFields({ groups: null }, { groups: ['Fairlight', 'TRSI'] });
    expect(changes.groups).toEqual({ from: null, to: '["Fairlight","TRSI"]' });
  });
});
