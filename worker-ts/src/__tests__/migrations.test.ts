// D1 is built and changed only by `wrangler d1 migrations apply`, while
// docs/schema.sql stays the reference + local schema. This pins the two
// together: a fresh database migrated 0000..NNNN must equal schema.sql.

import { describe, it, expect } from 'vitest';
import { URL } from 'node:url';
import { readFileSync, readdirSync } from 'node:fs';
import { createRequire } from 'node:module';
// via require: vite 5 does not know `node:sqlite` and strips the prefix.
const { DatabaseSync } = createRequire(import.meta.url)('node:sqlite');

const dir = new URL('../../migrations/', import.meta.url);
const read = (u: URL): string => readFileSync(u, 'utf8');

/** Schema fingerprint: columns, FKs, index columns, and normalised SQL. */
function shape(db: any): unknown {
  const norm = (sql: string | null) =>
    (sql ?? '').replace(/--[^\n]*/g, '').replace(/\s+/g, ' ').replace(/ IF NOT EXISTS/i, '').trim();
  return db
    .prepare("SELECT type, name, tbl_name, sql FROM sqlite_master WHERE name NOT LIKE 'sqlite_%' ORDER BY type, name")
    .all()
    .map((o: any) =>
      o.type === 'table'
        ? [o.name, db.prepare(`PRAGMA table_xinfo(${o.name})`).all(), db.prepare(`PRAGMA foreign_key_list(${o.name})`).all()]
        : o.type === 'index'
          ? [o.name, o.tbl_name, db.prepare(`PRAGMA index_xinfo(${o.name})`).all(), norm(o.sql)]
          : [o.type, o.name, norm(o.sql)],
    );
}

describe('migrations', () => {
  const files = readdirSync(dir).filter((f) => f.endsWith('.sql')).sort();

  it('start from a baseline', () => {
    expect(files[0]).toBe('0000_baseline.sql');
  });

  it('build exactly docs/schema.sql on a fresh database', () => {
    const migrated = new DatabaseSync(':memory:');
    for (const f of files) migrated.exec(read(new URL(f, dir)));
    const reference = new DatabaseSync(':memory:');
    reference.exec(read(new URL('../../../docs/schema.sql', import.meta.url)));
    expect(shape(migrated)).toEqual(shape(reference));
  });
});
