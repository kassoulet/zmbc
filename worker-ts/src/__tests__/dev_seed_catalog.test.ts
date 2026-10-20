// The local catalog mirror writes rows straight into the Worker's SQLite
// schema, and the Worker reads them back through the `catalog_public` view.
// These tests pin the shape that matters: the columns the view selects, the
// determinism and uniqueness of `short_id` (unique index
// `idx_catalog_short_id`), and JSON encoding of the array fields the catalog
// handler `json_each`es over.

import { describe, it, expect } from 'vitest';
import { buildSeedSql, shortIdFor } from '../../scripts/dev-seed-catalog.mjs';

const entry = {
  url: 'lowres-stream/andropolis.zmbc',
  id: 'andropolis-333c',
  title: "Andropolis",
  groups: ['Booze Design', 'Instinct'],
  group: 'Booze Design',
  pouet_id: 53501,
  platform: 'Commodore 64',
  platforms: ['Commodore 64'],
  type: 'demo',
  releaseDate: '2009-07-15',
  releaseParty: 'Little Computer People',
  ranked: 1,
  popularity: 0.9554,
  visibility: 'public',
  uploader: 'Admin User',
  thumbnailGop: 24,
  thumbnailKeyframe: 6120,
  thumbnail: 'lowres-stream/andropolis-thumbgrid.avif',
  frameCount: 19301,
  gopCount: 76,
  uploadedAt: '2026-09-09T06:42:11.178000+00:00',
};

describe('dev-seed-catalog', () => {
  it('emits an upsert into both tables a manifest entry needs', () => {
    const sql = buildSeedSql({ catalogVersion: 7, entries: [entry] }, { now: 1_700_000_000 });
    expect(sql).toMatch(/INSERT INTO catalog \(object_key, status, size, last_modified, first_seen, frame_count, gop_count, moderated, catalog_version, created_at, short_id, media_type\)/);
    expect(sql).toMatch(/INSERT INTO catalog_meta \(object_key, id, title,/);
    expect(sql).toMatch(/ON CONFLICT\(object_key\) DO UPDATE SET/);
    // The counts and the editorial fields must carry through.
    expect(sql).toContain('19301');
    expect(sql).toContain('76');
    expect(sql).toContain("'andropolis-333c'");
    expect(sql).toContain(`'${JSON.stringify(entry.groups)}'`);
    expect(sql).toContain("'2009-07-15'");
    expect(sql).toContain("'zmbc'");
  });

  it('mirrors an AV1 .mkv with its media type', () => {
    const av1 = {
      url: 'lowres-stream/rendition.mkv',
      title: 'Rendition',
      mediaType: 'av1_mkv',
      thumbnail: 'lowres-stream/rendition-thumbgrid.avif',
    };
    const sql = buildSeedSql({ entries: [av1] });
    expect(sql).toContain("'lowres-stream/rendition.mkv'");
    expect(sql).toContain("'av1_mkv'");
    expect(sql).toMatch(/media_type = excluded\.media_type/);
  });

  it('writes the status the catalog_public view requires', () => {
    // A row whose status is not one of done/validated/thumbnailed/processing
    // is invisible to every catalog read, so the mirror would look empty.
    expect(buildSeedSql({ entries: [entry] })).toMatch(/VALUES\n  \('lowres-stream\/andropolis\.zmbc', 'done',/);
  });

  it('defaults a missing visibility to public', () => {
    const sql = buildSeedSql({ entries: [{ url: 'lowres-stream/a.zmbc', title: 'A' }] });
    expect(sql).toContain("'public'");
  });

  it('prunes rows absent from the manifest, unless asked not to', () => {
    const pruned = buildSeedSql({ entries: [entry] });
    expect(pruned).toMatch(/DELETE FROM catalog_meta WHERE object_key NOT IN \('lowres-stream\/andropolis\.zmbc'\)/);
    expect(pruned).toMatch(/DELETE FROM catalog WHERE object_key NOT IN \(/);
    expect(buildSeedSql({ entries: [entry] }, { prune: false })).not.toMatch(/DELETE FROM/);
  });

  it('emits no statements for an empty manifest', () => {
    const sql = buildSeedSql({ entries: [] });
    expect(sql).not.toMatch(/INSERT INTO/);
    // Pruning an empty manifest clears the mirror rather than leaving it stale.
    expect(sql).toMatch(/DELETE FROM catalog WHERE object_key NOT IN \(''\)/);
  });

  it('rejects entries that are not .zmbc/.mkv object keys', () => {
    expect(() => buildSeedSql({ entries: [{ url: 'lowres-stream/a.png', title: 'A' }] }))
      .toThrow(/not a \.zmbc\/\.mkv object key/);
    expect(() => buildSeedSql({ entries: [{ title: 'no url' }] }))
      .toThrow(/missing the required/);
  });

  it('escapes quotes so a title cannot break out of its literal', () => {
    const sql = buildSeedSql({ entries: [{ url: 'lowres-stream/a.zmbc', title: "o'brien" }] });
    expect(sql).toContain("'o''brien'");
  });

  it('derives a stable, unique, 8-char short_id per key', () => {
    const a = shortIdFor('lowres-stream/andropolis.zmbc');
    expect(a).toBe(shortIdFor('lowres-stream/andropolis.zmbc'));
    expect(a).toMatch(/^[0-9A-Za-z]{8}$/);
    expect(shortIdFor('lowres-stream/saint.zmbc')).not.toBe(a);

    // The unique index would reject duplicates: the mirror must avoid them.
    const taken = new Set<string>();
    for (let i = 0; i < 500; i++) {
      const id = shortIdFor(`lowres-stream/video-${i}.zmbc`, taken);
      expect(taken.has(id)).toBe(false);
      taken.add(id);
    }
  });
});
