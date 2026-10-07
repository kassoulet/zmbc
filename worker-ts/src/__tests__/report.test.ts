// Operator report: bucket sweep (orphans / missing) + digest.

import { describe, it, expect } from 'vitest';
import { registeredKeys, digestText, buildReport, sweepStaging, STAGING_MAX_AGE_SECS, Report } from '../report';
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
});

describe('buildReport', () => {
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
  const empty: Report = { run_at: 0, since: 0, scanned: 0, orphans: [], missing: [], new_users: [], new_videos: [], removed: [] };

  it('is empty when nothing changed (no mail)', () => {
    expect(digestText(empty, true)).toBe('');
  });

  it('mails sweep findings only on the weekly run', () => {
    const r = { ...empty, orphans: [{ key: 'k', size: 1 }] };
    expect(digestText(r, false)).toBe('');
    expect(digestText(r, true)).toContain('Unregistered bucket files (1)');
  });

  it('lists new videos by title and uploader', () => {
    const r = { ...empty, new_videos: [{ key: 'k', title: 'Demo', uploader: 'Kassoulet' }] };
    expect(digestText(r, false)).toContain('Demo by Kassoulet');
  });
});
