// GET /api/resolve — the watch page's short-id lookup.
//
// It answers with the media URL *and* the container the catalog says the video
// is. The watch page mounts a player from `media_type`, so a rendition that was
// replaced with a different container still plays under the same video id —
// nothing may infer the player from the URL's extension.

import { describe, it, expect } from 'vitest';
import { resolveShortId } from '../admin';
import { FakeD1, Row, makeEnv } from './helpers';

const SHORT_ID = 'q7Xk2p9a';

/** Resolve `SHORT_ID`, with the short-id lookup answering `rows`. */
async function resolve(rows: Row[], lenient = false) {
  const d1 = new FakeD1({
    routes: [
      {
        // `catalog_public`, not `catalog`: the view is what hides moderated
        // and non-public rows from this public endpoint.
        match: /SELECT object_key, media_type FROM catalog_public WHERE short_id = \?1/,
        rows,
      },
    ],
    lenient,
  });
  const req = new Request(`https://lowres.stream/api/resolve?v=${SHORT_ID}`);
  const res = await resolveShortId(req, makeEnv({ d1 }));
  return { res, json: (await res.json()) as Record<string, unknown> };
}

describe('GET /api/resolve', () => {
  it('reports an AV1 rendition as av1_mkv, whatever the URL looks like', async () => {
    const { res, json } = await resolve([
      { object_key: 'lowres-stream/u/user_a/clip-aa11bb.mkv', media_type: 'av1_mkv' },
    ]);

    expect(res.status).toBe(200);
    expect(json).toMatchObject({
      key: 'lowres-stream/u/user_a/clip-aa11bb.mkv',
      media_type: 'av1_mkv',
    });
    expect(String(json.url)).toMatch(/clip-aa11bb\.mkv$/);
  });

  it('reports a .zmbc as zmbc', async () => {
    const { json } = await resolve([
      { object_key: 'lowres-stream/u/user_a/clip-aa11bb.zmbc', media_type: 'zmbc' },
    ]);

    expect(json.media_type).toBe('zmbc');
  });

  it('answers null for a row that predates media_type', async () => {
    const { json } = await resolve([
      { object_key: 'lowres-stream/u/user_a/old.zmbc', media_type: null },
    ]);

    // Null, not a guess: the client keeps its own suffix check for old rows.
    expect(json.media_type).toBeNull();
  });

  it('answers 404 when nothing matches', async () => {
    const { res } = await resolve([], true);
    expect(res.status).toBe(404);
  });
});
