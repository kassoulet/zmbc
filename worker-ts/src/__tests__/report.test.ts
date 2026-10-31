// Operator report: bucket sweep (orphans / missing) + digest.

import { describe, it, expect } from 'vitest';
import { registeredKeys, digestText, buildReport, runReport, pruneD1, sweepStaging, STAGING_MAX_AGE_SECS, REPORT_MAX_LISTED, Report } from '../report';
import { FakeD1, makeEnv } from './helpers';

const P = 'lowres-stream/';
const VIDEO = `${P}u/ua1/abc123-demo.zmbc`;

describe('registeredKeys', () => {
  it('covers a video, its sidecars, its thumbnail, the manifest and in-flight uploads', () => {
    const keys = registeredKeys([VIDEO], [`${P}custom-thumb.avif`], [`${P}u/ua1/ffffff-new.zmbc`], P);
    for (const k of [
      VIDEO,
      `${P}u/ua1/abc123-demo-thumbgrid.avif`,
      `${P}u/ua1/abc123-demo.meta.json`,
      `${P}u/ua1/abc123-demo.thumb.avif`,
      `${P}custom-thumb.avif`,
      `${P}manifest.json`,
      `${P}u/ua1/ffffff-new.zmbc`,
    ]) {
      expect(keys.has(k), k).toBe(true);
    }
    expect(keys.has(`${P}u/ua1/zzzzzz-stray.zmbc`)).toBe(false);
  });

  it('uses the same stem for an AV1 .mkv sidecar', () => {
    const mkv = `${P}u/ua1/abc123-demo.mkv`;
    const keys = registeredKeys([mkv], [], [], P);
    expect(keys.has(`${P}u/ua1/abc123-demo-thumbgrid.avif`)).toBe(true);
    expect(keys.has(`${P}u/ua1/abc123-demo.thumb.avif`)).toBe(true);
  });
});

/** A report world: these bucket objects, one catalogued video, no changes
 *  since the stored watermark `runAt`. */
function reportEnv(objects: { key: string; size: number }[], runAt = 1000) {
  const d1 = new FakeD1({
    routes: [
      { match: /SELECT run_at FROM operator_reports/, rows: [{ run_at: runAt }] },
      { match: /SELECT object_key, status FROM catalog/, rows: [{ object_key: VIDEO, status: 'done' }] },
      { match: /SELECT thumbnail FROM catalog_meta|FROM pending_uploads|FROM users|SELECT c.object_key AS key|FROM moderation_tombstones/, rows: [] },
      { match: /INSERT OR REPLACE INTO operator_reports/, rows: [] },
    ],
  });
  const bucket = { list: async () => ({ objects, truncated: false }) };
  return { d1, env: { ...makeEnv({ d1 }), ZMBC_BUCKET: bucket } as unknown as Parameters<typeof buildReport>[0] };
}

describe('planted orphans cannot blind the report', () => {
  it('stores counts plus the first N orphans, keys clipped', async () => {
    const planted = Array.from({ length: 2500 }, (_, i) => ({ key: `${P}incoming/u1/${i}-${'x'.repeat(1000)}.zmbc`, size: 1 }));
    const { env } = reportEnv([{ key: VIDEO, size: 10 }, ...planted]);
    const r = await buildReport(env, 5000);
    expect(r.orphan_count).toBe(2500);
    expect(r.orphans).toHaveLength(REPORT_MAX_LISTED);
    expect(Math.max(...r.orphans.map((o) => Array.from(o.key).length))).toBeLessThanOrEqual(200);
    expect(JSON.stringify(r).length).toBeLessThan(100_000); // D1 row limit: 2 MB
    expect(digestText(r, true)).toContain(`Unregistered bucket files (2500)`);
    expect(digestText(r, true)).toContain(`… and ${2500 - REPORT_MAX_LISTED} more`);
  });
});

describe('digest watermark', () => {
  const storedRunAt = async (mail: boolean) => {
    const { d1, env } = reportEnv([{ key: VIDEO, size: 10 }]);
    await runReport(env, 5000, mail);
    return d1.executed.find((s) => /INSERT OR REPLACE INTO operator_reports/.test(s.sql))!.params[0];
  };

  it('only the cron run advances it; an admin "Run now" keeps the old one', async () => {
    expect(await storedRunAt(true)).toBe(5000);
    expect(await storedRunAt(false)).toBe(1000);
  });
});

describe('pruneD1', () => {
  it('drops ended rate-limit windows, long-dead grants and stale audit rows', async () => {
    const d1 = new FakeD1({ routes: [{ match: /^DELETE FROM (rate_limits|pending_uploads|audit_log)/, rows: [] }] });
    await pruneD1(makeEnv({ d1 }), 1_000_000);
    expect(d1.batches[0].map((s) => [s.sql, s.params[0]])).toEqual([
      ['DELETE FROM rate_limits WHERE window_start < ?1', 1_000_000 - 2 * 86400],
      ['DELETE FROM pending_uploads WHERE expires_at < ?1', 1_000_000 - 7 * 86400],
      // Half a year of trail, then it goes.
      ['DELETE FROM audit_log WHERE created_at < ?1', 1_000_000 - 180 * 86400],
    ]);
  });
});

describe('buildReport', () => {
  it('does not report trashed objects as orphans', async () => {
    const { env } = reportEnv([
      { key: VIDEO, size: 10 },
      { key: `${P}trash/u/ua1/abc123-demo.zmbc`, size: 10 },
    ]);
    const r = await buildReport(env, 5000);
    expect(r.orphan_count).toBe(0);
  });

  it('counts retained source captures as registered, not orphans', async () => {
    const { env } = reportEnv([
      { key: VIDEO, size: 10 },
      // One capture kept for the video, and one part of a joined upload.
      { key: `${P}u/ua1/abc123-demo-source.avi`, size: 40 },
      { key: `${P}u/ua1/abc123-demo-source-2.avi`, size: 30 },
      // Same suffix, no video of that stem: that one is an orphan.
      { key: `${P}u/ua1/zzzzzz-other-source.avi`, size: 20 },
    ]);
    const r = await buildReport(env, 5000);
    expect(r.orphans).toEqual([{ key: `${P}u/ua1/zzzzzz-other-source.avi`, size: 20 }]);
  });

  it('finds orphans across pages, missing objects and what changed since the last run', async () => {
    const pages = [
      { objects: [{ key: VIDEO, size: 10 }, { key: `${P}u/ua1/dead00-lost.zmbc`, size: 7 }], truncated: true, cursor: 'c1' },
      { objects: [{ key: `${P}manifest.json`, size: 2 }], truncated: false },
    ];
    const bucket = { list: async ({ cursor }: { cursor?: string }) => pages[cursor ? 1 : 0] };
    const d1 = new FakeD1({
      routes: [
        { match: /SELECT run_at FROM operator_reports/, rows: [{ run_at: 1000 }] },
        {
          match: /SELECT object_key, status FROM catalog/,
          rows: [
            { object_key: VIDEO, status: 'done' },
            { object_key: `${P}u/ua1/gone00-x.zmbc`, status: 'done' },
            { object_key: `${P}old.zmbc`, status: 'removed' },
          ],
        },
        { match: /SELECT thumbnail FROM catalog_meta/, rows: [] },
        { match: /FROM pending_uploads WHERE expires_at/, rows: [] },
        { match: /SELECT name FROM users WHERE created_at > \?1/, rows: (p) => (p[0] === 1000 ? [{ name: 'Kassoulet' }] : []) },
        { match: /SELECT c.object_key AS key/, rows: [{ key: VIDEO, title: 'Demo', uploader: 'Kassoulet' }] },
        { match: /FROM moderation_tombstones/, rows: [] },
      ],
    });
    const env = { ...makeEnv({ d1 }), ZMBC_BUCKET: bucket } as unknown as Parameters<typeof buildReport>[0];

    const r = await buildReport(env, 5000);
    expect(r.since).toBe(1000);
    expect(r.scanned).toBe(3);
    expect(r.orphans).toEqual([{ key: `${P}u/ua1/dead00-lost.zmbc`, size: 7 }]);
    expect(r.missing).toEqual([`${P}u/ua1/gone00-x.zmbc`]); // removed rows are expected to be gone
    expect(r.new_users).toEqual(['Kassoulet']);
    expect(r.new_videos).toEqual([{ key: VIDEO, title: 'Demo', uploader: 'Kassoulet' }]);
  });
});

describe('sweepStaging', () => {
  it('deletes staged uploads past every completion window, and only those', async () => {
    const now = 1_000_000;
    const at = (ageSecs: number) => new Date((now - ageSecs) * 1000);
    const objects = [
      { key: `${P}incoming/ua1/aaaaaa-stale.zmbc`, uploaded: at(STAGING_MAX_AGE_SECS + 1) },
      { key: `${P}incoming/ua1/bbbbbb-inflight.zmbc`, uploaded: at(STAGING_MAX_AGE_SECS - 60) },
    ];
    const listed: (string | undefined)[] = [];
    const deleted: string[] = [];
    const bucket = {
      list: async ({ prefix }: { prefix?: string }) => (listed.push(prefix), { objects, truncated: false }),
      delete: async (keys: string[]) => void deleted.push(...keys),
    };
    const env = { ...makeEnv({ d1: new FakeD1({ routes: [] }) }), ZMBC_BUCKET: bucket } as unknown as Parameters<typeof sweepStaging>[0];

    expect(await sweepStaging(env, now)).toEqual([objects[0].key]);
    expect(deleted).toEqual([objects[0].key]);
    expect(listed).toEqual([`${P}incoming/`]); // never lists published objects
  });
});

describe('digestText', () => {
  const empty: Report = {
    run_at: 0, since: 0, scanned: 0, orphans: [], missing: [], orphan_count: 0, missing_count: 0,
    new_users: [], new_videos: [], removed: [],
  };

  it('is empty when nothing changed (no mail)', () => {
    expect(digestText(empty, true)).toBe('');
  });

  it('mails sweep findings only on the weekly run', () => {
    const r = { ...empty, orphans: [{ key: 'k', size: 1 }], orphan_count: 1 };
    expect(digestText(r, false)).toBe('');
    expect(digestText(r, true)).toContain('Unregistered bucket files (1)');
  });

  it('lists new videos by title and uploader', () => {
    const r = { ...empty, new_videos: [{ key: 'k', title: 'Demo', uploader: 'Kassoulet' }] };
    expect(digestText(r, false)).toContain('Demo by Kassoulet');
  });

  it('CRLF lines only, ≤ 998 octets, no smuggled controls or bidi', () => {
    const title = 'Evil\r\nBcc: x@y.test\u202Egpj.exe' + 'é'.repeat(2000);
    const text = digestText({ ...empty, new_videos: [{ key: 'k', title, uploader: '😀'.repeat(400) }] }, false);
    expect(text).toContain('EvilBcc: x@y.testgpj.exe');
    expect(text).not.toMatch(/[^\r]\n|\r[^\n]|\u202E/);
    for (const l of text.split('\r\n')) expect(new TextEncoder().encode(l).length).toBeLessThanOrEqual(998);
  });
});
