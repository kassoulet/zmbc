// POST /api/upload-complete — grant lifecycle, ownership and tombstones.
//
// This is the security boundary between "bytes in a bucket" and "public
// catalog row", so the properties under test are the ones an attacker would
// try to break:
//
//   - the key must belong to an unexpired, unconsumed `pending_uploads`
//     grant issued to THIS user (no naming an arbitrary key, no replay);
//   - an existing catalog row owned by someone else is never rebound;
//   - a tombstoned (moderation-deleted) key can never be re-catalogued;
//   - the counts in the response come from the FILE, never the request.
//
// The `.zmbc` bytes are real containers built by `buildZmbc`, so the container
// parser runs for real rather than being stubbed — including its CRC-32C
// integrity checks, which are asserted against an independent bitwise oracle.
//
// The AV1 half checks the mirrored boundary: an `.mkv` is always validated
// (`checkAv1Matroska`), published and catalogued — with its in-pass thumbgrid
// when the browser staged one, without otherwise. What a user uploads, they
// can watch and find in browse.

import { describe, it, expect, beforeEach, vi } from 'vitest';
import { uploadComplete, makeMediaId, MEDIA_CACHE_CONTROL } from '../upload_complete';
import { MAX_UPLOAD_BYTES, SOURCE_AVI_CONTENT_TYPE, stagingKey } from '../utils';
import { generateJWT } from '../auth';
import {
  D1Route,
  ExecutedStatement,
  FakeD1,
  FakeR2,
  Row,
  SQL,
  TEST_ORIGIN,
  USER_A,
  USER_B,
  buildMkv,
  buildZmbc,
  crc32c,
  crc32c_check_value,
  jsonRequest,
  keyFor,
  makeEnv,
  pendingRow,
} from './helpers';

let tokenA: string;
let tokenB: string;

beforeEach(async () => {
  const env = makeEnv({ d1: new FakeD1({ routes: [] }) });
  tokenA = await generateJWT(env, USER_A, 'alice@example.test', 'Alice');
  tokenB = await generateJWT(env, USER_B, 'bob@example.test', 'Bob');
});

interface CompleteSetup {
  routes?: D1Route[];
  /** Objects placed in the fake bucket, keyed by object key. */
  objects?: Record<string, Uint8Array>;
  failBatch?: boolean;
}

function setup(opts: CompleteSetup = {}) {
  const bucket = new FakeR2();
  for (const [k, v] of Object.entries(opts.objects ?? {})) bucket.put(k, v);
  const d1 = new FakeD1({ routes: opts.routes ?? [], failBatch: opts.failBatch });
  const env = makeEnv({ d1, bucket });
  return { d1, bucket, env };
}

/** The routes a successful completion needs, all overridable per test. */
function happyRoutes(over: Partial<Record<'pending' | 'owner' | 'duplicate', Row[]>> = {}): D1Route[] {
  return [
    { match: SQL.tombstoneCheck, rows: [] },
    { match: SQL.pendingByKey, rows: over.pending ?? [pendingRow()] },
    { match: SQL.catalogOwner, rows: over.owner ?? [] },
    { match: SQL.catalogDuplicate, rows: over.duplicate ?? [] },
    { match: SQL.catalogInsert, rows: [] },
    { match: SQL.catalogMetaInsert, rows: [] },
    { match: SQL.pendingConsume, rows: [] },
    { match: SQL.shortIdCheck, rows: [] },
  ];
}

async function complete(
  env: ReturnType<typeof makeEnv>,
  body: Record<string, unknown>,
  token = tokenA
) {
  const res = await uploadComplete(
    jsonRequest('/api/upload-complete', { token, origin: TEST_ORIGIN, body }),
    env
  );
  return { res, json: (await res.json()) as Record<string, unknown> };
}

const validBytes = () => buildZmbc({ gopCount: 3, frameCount: 300, width: 320, height: 200 });

/** An upload as the presigned PUT leaves it: at the key's staging twin. */
function objectsFor(key: string, bytes = validBytes()): Record<string, Uint8Array> {
  return { [stagingKey(key, 'lowres-stream/')]: bytes };
}

// ── Harness self-check ─────────────────────────────────────────────────────

describe('container oracle', () => {
  it('matches the published CRC-32C check value', () => {
    expect(crc32c_check_value).toBe(0xe3069283);
  });

  it('builds a container the container parser accepts', async () => {
    const key = keyFor(USER_A);
    const { env } = setup({ routes: happyRoutes(), objects: objectsFor(key) });
    const { res, json } = await complete(env, { key, title: 'ok' });
    expect(res.status).toBe(200);
    expect(json.validated).toBe(true);
    expect(json.total_gops).toBe(3);
  });
});

// ── Auth ───────────────────────────────────────────────────────────────────

describe('upload-complete auth', () => {
  const key = keyFor(USER_A);

  it('rejects a request with no bearer token', async () => {
    const { env } = setup({ routes: happyRoutes(), objects: objectsFor(key) });
    const res = await uploadComplete(
      jsonRequest('/api/upload-complete', {
        token: null,
        body: { key, title: 'x' },
      }),
      env
    );
    expect(res.status).toBe(401);
  });

  it('rejects a foreign origin', async () => {
    const { env } = setup({ routes: happyRoutes(), objects: objectsFor(key) });
    const res = await uploadComplete(
      jsonRequest('/api/upload-complete', {
        token: tokenA,
        origin: 'https://evil.example',
        body: { key, title: 'x' },
      }),
      env
    );
    expect(res.status).toBe(403);
  });

  it('requires key and title', async () => {
    const { env } = setup({ routes: happyRoutes() });
    for (const body of [{}, { key }, { title: 'x' }, { key, title: '' }]) {
      const { res } = await complete(env, body as Record<string, unknown>);
      expect(res.status, JSON.stringify(body)).toBe(400);
    }
  });

  it('caps the title length', async () => {
    const { env } = setup({ routes: happyRoutes(), objects: objectsFor(key) });
    const { res } = await complete(env, { key, title: 'x'.repeat(201) });
    expect(res.status).toBe(400);
  });
});

// ── The key must be granted to this user ───────────────────────────────────

describe('key must match a pending grant', () => {
  it('rejects a key outside the caller namespace', async () => {
    const victimKey = keyFor(USER_A);
    const { env } = setup({ routes: happyRoutes(), objects: objectsFor(victimKey) });
    // Bob names Alice's key. The namespace check must fire before any D1 or
    // R2 work — a grant for it exists, so only the prefix check stops this.
    const { res, json } = await complete(env, { key: victimKey, title: 'stolen' }, tokenB);
    expect(res.status).toBe(403);
    expect(json.error).toBe('key not granted to this user');
  });

  it('rejects a key with no grant row at all', async () => {
    const key = keyFor(USER_A);
    const { env } = setup({
      routes: happyRoutes({ pending: [] }),
      objects: objectsFor(key),
    });
    const { res, json } = await complete(env, { key, title: 'no grant' });
    expect(res.status).toBe(403);
    expect(json.error).toBe('no pending upload for this key');
  });

  it('rejects a grant that belongs to a different user', async () => {
    const key = keyFor(USER_B);
    const { env } = setup({
      // The row exists and is live, but it was issued to Bob.
      routes: happyRoutes({ pending: [pendingRow({ user_id: USER_B })] }),
      objects: objectsFor(key),
    });
    // Alice's namespace check fires first; assert the row-level guard too by
    // asking as Bob with a row owned by Alice.
    const asBob = await complete(env, { key, title: 'x' }, tokenB);
    expect(asBob.res.status).toBe(200);

    const keyA = keyFor(USER_A);
    const env2 = setup({
      routes: happyRoutes({ pending: [pendingRow({ user_id: USER_B })] }),
      objects: objectsFor(keyA),
    });
    const asAlice = await complete(env2.env, { key: keyA, title: 'x' }, tokenA);
    expect(asAlice.res.status).toBe(403);
    expect(asAlice.json.error).toBe('no pending upload for this key');
  });

  it('refuses a replayed, already-consumed grant', async () => {
    const key = keyFor(USER_A);
    const { env } = setup({
      routes: happyRoutes({ pending: [pendingRow({ consumed: 1 })] }),
      objects: objectsFor(key),
    });
    const { res, json } = await complete(env, { key, title: 'replay' });
    expect(res.status).toBe(403);
    expect(json.error).toBe('no pending upload for this key');
  });

  it('returns 410 for an expired grant', async () => {
    const key = keyFor(USER_A);
    const { env } = setup({
      routes: happyRoutes({
        pending: [pendingRow({ expires_at: Math.floor(Date.now() / 1000) - 1 })],
      }),
      objects: objectsFor(key),
    });
    const { res, json } = await complete(env, { key, title: 'stale' });
    expect(res.status).toBe(410);
    expect(json.error).toBe('upload grant expired');
  });

  it('rejects traversal and doubled separators in the key', async () => {
    for (const key of [
      `lowres-stream/u/${USER_A}/../other/evil.zmbc`,
      `lowres-stream/u/${USER_A}//double.zmbc`,
    ]) {
      const { env } = setup({ routes: happyRoutes(), objects: objectsFor(key) });
      const { res, json } = await complete(env, { key, title: 'x' });
      expect(res.status, key).toBe(403);
      expect(json.error).toBe('key not granted to this user');
    }
  });

  it('rejects a key that is neither .zmbc nor .mkv', async () => {
    for (const key of [
      `lowres-stream/u/${USER_A}/manifest.json`,
      `lowres-stream/u/${USER_A}/clip.avi`,
    ]) {
      const { env } = setup({ routes: happyRoutes(), objects: objectsFor(key) });
      const { res } = await complete(env, { key, title: 'x' });
      expect(res.status, key).toBe(403);
    }
  });
});

// ── Moderation tombstones ──────────────────────────────────────────────────

describe('moderation tombstone blocks re-upload', () => {
  const key = keyFor(USER_A);

  it('refuses a tombstoned key even with a live grant', async () => {
    const { env } = setup({
      routes: [
        { match: SQL.tombstoneCheck, rows: [{ '1': 1 }] },
        ...happyRoutes(),
      ],
      objects: objectsFor(key),
    });
    const { res, json } = await complete(env, { key, title: 'banned' });
    expect(res.status).toBe(403);
    expect(json.error).toBe('this video was removed by moderation');
  });

  it('checks the tombstone BEFORE reading the object', async () => {
    const { env, bucket } = setup({
      routes: [{ match: SQL.tombstoneCheck, rows: [{ '1': 1 }] }, ...happyRoutes()],
      objects: objectsFor(key),
    });
    await complete(env, { key, title: 'banned' });
    // A tombstoned key must cost nothing: no R2 read, no batch write.
    expect(bucket.reads).toEqual([]);
  });

  it('does not consume the grant for a tombstoned key', async () => {
    const { env, d1 } = setup({
      routes: [{ match: SQL.tombstoneCheck, rows: [{ '1': 1 }] }, ...happyRoutes()],
      objects: objectsFor(key),
    });
    await complete(env, { key, title: 'banned' });
    expect(d1.batches).toEqual([]);
  });

  it('allows a non-tombstoned key through', async () => {
    const { env } = setup({ routes: happyRoutes(), objects: objectsFor(key) });
    const { res } = await complete(env, { key, title: 'fine' });
    expect(res.status).toBe(200);
  });

  it('blocks a tombstoned AV1 rendition too', async () => {
    const mkv = keyFor(USER_A, 'clip', 'a1b2c3', '.mkv');
    const { env, bucket } = setup({
      routes: [{ match: SQL.tombstoneCheck, rows: [{ '1': 1 }] }, ...happyRoutes()],
      objects: objectsFor(mkv, buildMkv()),
    });
    const { res } = await complete(env, { key: mkv, title: 'banned' });
    expect(res.status).toBe(403);
    expect(bucket.reads).toEqual([]);
  });
});

// ── Ownership takeover ─────────────────────────────────────────────────────

describe('ownership is never taken over', () => {
  const key = keyFor(USER_A);

  it('rejects a catalog row owned by another user', async () => {
    const { env, d1 } = setup({
      routes: happyRoutes({ owner: [{ owner_id: USER_B }] }),
      objects: objectsFor(key),
    });
    const { res, json } = await complete(env, { key, title: 'takeover' });
    expect(res.status).toBe(403);
    expect(json.error).toBe('video belongs to another user');
    // Nothing may be written on a rejected takeover.
    expect(d1.batches).toEqual([]);
  });

  it('lets the same owner re-upload (the normal re-encode path)', async () => {
    const { env } = setup({
      routes: happyRoutes({ owner: [{ owner_id: USER_A }] }),
      objects: objectsFor(key),
    });
    const { res } = await complete(env, { key, title: 'again' });
    expect(res.status).toBe(200);
  });

  it('allows a row with a null owner (pre-ownership catalog row)', async () => {
    const { env } = setup({
      routes: happyRoutes({ owner: [{ owner_id: null }] }),
      objects: objectsFor(key),
    });
    const { res } = await complete(env, { key, title: 'legacy' });
    expect(res.status).toBe(200);
  });

  it('never rebinds owner_id on the upsert', async () => {
    const { env, d1 } = setup({ routes: happyRoutes(), objects: objectsFor(key) });
    await complete(env, { key, title: 'mine' });
    const insert = d1.batches[0].find((s) => SQL.catalogInsert.test(s.sql));
    expect(insert).toBeDefined();
    // owner_id is bound on INSERT only; the conflict branch must not mention it.
    const conflict = insert!.sql.slice(insert!.sql.indexOf('ON CONFLICT'));
    expect(conflict).not.toMatch(/owner_id/);
  });

  it('binds owner_id to the token subject, not the request', async () => {
    const { env, d1 } = setup({ routes: happyRoutes(), objects: objectsFor(key) });
    await complete(env, { key, title: 'mine', owner_id: USER_B, uploader: 'someone else' });
    const insert = d1.batches[0].find((s) => SQL.catalogInsert.test(s.sql));
    // ?8 is owner_id in the catalog INSERT.
    expect(insert?.params[7]).toBe(USER_A);
  });
});

// ── Counts come from the file ──────────────────────────────────────────────

describe('duplicate upload', () => {
  const key = keyFor(USER_A);

  it('refuses bytes this user already published, and deletes the staged copy', async () => {
    const { env, d1, bucket } = setup({
      routes: happyRoutes({ duplicate: [{ object_key: 'lowres-stream/u/a/first.zmbc' }] }),
      objects: objectsFor(key),
    });
    const { res, json } = await complete(env, { key, title: 'again' });
    expect(res.status).toBe(409);
    expect(json).toMatchObject({ error: 'already uploaded', key: 'lowres-stream/u/a/first.zmbc' });
    expect(d1.batches).toEqual([]);
    expect(bucket.objects.size).toBe(0);
  });

  it('scopes the check to the caller and the staged etag', async () => {
    const { env, d1 } = setup({ routes: happyRoutes(), objects: objectsFor(key) });
    const { res } = await complete(env, { key, title: 'first' });
    expect(res.status).toBe(200);
    const q = d1.executed.find((s) => SQL.catalogDuplicate.test(s.sql));
    expect(q?.params).toEqual([USER_A, 'etag-1', key]);
  });
});

describe('validation reads the file, not the request', () => {
  const key = keyFor(USER_A);

  it('ignores client-supplied counts', async () => {
    // gopCount=4, framesPerGop=100 (default) → frameCount=400 to match index sum
    const bytes = buildZmbc({ gopCount: 4, frameCount: 400, width: 640, height: 480 });
    const { env } = setup({ routes: happyRoutes(), objects: objectsFor(key, bytes) });
    const { json } = await complete(env, {
      key,
      title: 'liar',
      total_gops: 9999,
      frame_count: 1,
      width: 1,
      height: 1,
      duration_ms: 1,
    });
    expect(json.total_gops).toBe(4);
    expect(json.frame_count).toBe(400);
    expect(json.width).toBe(640);
    expect(json.height).toBe(480);
  });

  it('rejects a file with a corrupt header CRC', async () => {
    const bytes = buildZmbc({ corruptHeaderCrc: true });
    const { env } = setup({ routes: happyRoutes(), objects: objectsFor(key, bytes) });
    const { res, json } = await complete(env, { key, title: 'x' });
    expect(res.status).toBe(422);
    expect(json.reason).toBe('header CRC mismatch');
  });

  it('rejects a file with a corrupt ZIDX CRC', async () => {
    const bytes = buildZmbc({ corruptZidxCrc: true });
    const { env } = setup({ routes: happyRoutes(), objects: objectsFor(key, bytes) });
    const { res, json } = await complete(env, { key, title: 'x' });
    expect(res.status).toBe(422);
    expect(json.reason).toBe('ZIDX CRC mismatch');
  });

  it('rejects a ZIDX whose entry count disagrees with the header', async () => {
    const bytes = buildZmbc({ gopCount: 3, zidxEntryCountOverride: 2 });
    const { env } = setup({ routes: happyRoutes(), objects: objectsFor(key, bytes) });
    const { res, json } = await complete(env, { key, title: 'x' });
    expect(res.status).toBe(422);
    expect(json.reason).toMatch(/ZIDX/);
  });

  it('rejects a single ZIDX entry over the 256 MiB GOP block cap', async () => {
    // The sum fits inside the file, so only the per-entry cap catches it.
    const big = 256 * 1024 * 1024 + 1;
    const bytes = buildZmbc({ gopCount: 1, entrySizes: [big], gopBytes: new Uint8Array(big) });
    const { env } = setup({ routes: happyRoutes(), objects: objectsFor(key, bytes) });
    const { res, json } = await complete(env, { key, title: 'x' });
    expect(res.status).toBe(422);
    expect(json.reason).toBe('ZIDX entry exceeds max GOP block size');
  });

  it('rejects an unsupported container version', async () => {
    const bytes = buildZmbc({ version: 2 });
    const { env } = setup({ routes: happyRoutes(), objects: objectsFor(key, bytes) });
    const { res, json } = await complete(env, { key, title: 'x' });
    expect(res.status).toBe(422);
    expect(json.reason).toBe('unsupported version');
  });

  it('rejects a zero-dimension header', async () => {
    const bytes = buildZmbc({ width: 0 });
    const { env } = setup({ routes: happyRoutes(), objects: objectsFor(key, bytes) });
    const { res, json } = await complete(env, { key, title: 'x' });
    expect(res.status).toBe(422);
    expect(json.reason).toBe('invalid dimensions');
  });

  it('rejects a truncated file', async () => {
    const { env } = setup({
      routes: happyRoutes(),
      objects: objectsFor(key, new Uint8Array([0x5a, 0x4d, 0x42, 0x43])),
    });
    const { res, json } = await complete(env, { key, title: 'x' });
    expect(res.status).toBe(422);
    expect(json.reason).toBe('file too short');
  });

  it('rejects bytes that are not a .zmbc at all', async () => {
    const junk = new TextEncoder().encode('<!doctype html><h1>404</h1>'.repeat(20));
    const { env } = setup({ routes: happyRoutes(), objects: objectsFor(key, junk) });
    const { res, json } = await complete(env, { key, title: 'x' });
    expect(res.status).toBe(422);
    expect(json.reason).toBe('missing ZMBC magic');
  });
});

// ── AV1 `.mkv` rendition (checked, stored and catalogued) ──────────────────
//
// An accepted rendition is published as `video/x-matroska`, its grant is
// consumed and it gets a catalog row + meta row in one batch, so browse lists
// it and the watch page plays it — thumbgrid or not.

describe('AV1 rendition', () => {
  const key = keyFor(USER_A, 'clip', 'a1b2c3', '.mkv');

  it('publishes and catalogues a valid AV1 + Opus MKV that has no thumbgrid', async () => {
    const { env, d1, bucket } = setup({
      routes: happyRoutes(),
      objects: objectsFor(key, buildMkv()),
    });
    const puts = new Map<string, unknown>();
    const put = bucket.put.bind(bucket);
    bucket.put = (k, b, o) => (puts.set(k, o), put(k, b, o));

    const { res, json } = await complete(env, { key, title: 'rendition' });

    expect(res.status).toBe(200);
    expect(json).toMatchObject({
      key,
      validated: true,
      catalogued: true,
      container: 'matroska',
      video_codec: 'V_AV1',
      audio_codec: 'A_OPUS',
      width: 320,
      height: 240,
      duration_ms: 1000,
    });
    // Published as Matroska, with the media Cache-Control, and the staging
    // copy removed.
    expect(puts.get(key)).toMatchObject({
      httpMetadata: { contentType: 'video/x-matroska', cacheControl: MEDIA_CACHE_CONTROL },
    });
    expect(bucket.objects.has(stagingKey(key, 'lowres-stream/'))).toBe(false);
    // No grid was staged, so none is published and the card has no thumbnail.
    expect(puts.has(key.replace(/\.mkv$/, '-thumbgrid.avif'))).toBe(false);

    // One atomic batch: catalog row + meta row + grant consumption.
    expect(d1.batches).toHaveLength(1);
    expect(d1.batches[0]).toHaveLength(3);
    const insert = d1.executed.find((s) => SQL.catalogInsert.test(s.sql));
    expect(insert?.sql).toContain("'av1_mkv'");
    expect(insert?.params.slice(-3)).toEqual([320, 240, 1000]);
    expect(d1.executed.some((s) => SQL.catalogMetaInsert.test(s.sql))).toBe(true);
    expect(d1.executed.find((s) => SQL.pendingConsume.test(s.sql))?.params).toEqual([key]);
  });

  it('keeps the source capture beside the rendition it was encoded into', async () => {
    const source = key.replace(/\.mkv$/, '-source.avi');
    const { env, bucket } = setup({
      routes: happyRoutes(),
      objects: { ...objectsFor(key, buildMkv()), [stagingKey(source, 'lowres-stream/')]: new Uint8Array([1]) },
    });
    expect((await complete(env, { key, title: 'rendition' })).res.status).toBe(200);
    expect(await bucket.head(source)).not.toBeNull();
    expect(await bucket.head(stagingKey(source, 'lowres-stream/'))).toBeNull();
  });

  it('catalogues a rendition that staged its in-pass thumbgrid', async () => {
    const grid = new Uint8Array([0x00, 0x00, 0x00, 0x1c, 0x66, 0x74, 0x79, 0x70]);
    const staged = stagingKey(
      key.replace(/\.mkv$/, '-thumbgrid.avif'),
      'lowres-stream/'
    );
    const { env, d1 } = setup({
      routes: happyRoutes(),
      objects: { ...objectsFor(key, buildMkv()), [staged]: grid },
    });

    const { res, json } = await complete(env, {
      key,
      title: 'rendition',
      gop_count: 7,
      visibility: 'public',
    });

    expect(res.status).toBe(200);
    expect(json.catalogued).toBe(true);
    // One atomic batch: catalog row + meta row + grant consumption.
    expect(d1.batches).toHaveLength(1);
    expect(d1.batches[0]).toHaveLength(3);
    const insert = d1.executed.find((s) => SQL.catalogInsert.test(s.sql));
    expect(insert?.sql).toContain("'av1_mkv'");
    // gop_count comes from the client here (a display hint), clamped.
    expect(insert?.params).toContain(7);
    expect(insert?.params).toContain(0); // frame_count unknown for WebCodecs
    expect(insert?.params.slice(-3)).toEqual([320, 240, 1000]); // geometry from the container
    expect(d1.executed.some((s) => SQL.catalogMetaInsert.test(s.sql))).toBe(true);
    expect(d1.executed.find((s) => SQL.pendingConsume.test(s.sql))?.params).toEqual([key]);
  });

  it('runs the ownership and duplicate-content guards for a rendition', async () => {
    // A rendition's row obeys the same takeover/duplicate rules as `.zmbc`
    // (the queries run before anything is published).
    const { env, d1 } = setup({ routes: happyRoutes(), objects: objectsFor(key, buildMkv()) });
    const { res } = await complete(env, { key, title: 'rendition' });
    expect(res.status).toBe(200);
    expect(d1.executed.some((s) => SQL.catalogOwner.test(s.sql))).toBe(true);
    expect(d1.executed.some((s) => SQL.catalogDuplicate.test(s.sql))).toBe(true);
  });

  it('lets the uploader choose visibility but not the thumbnail', async () => {
    const { env, d1 } = setup({ routes: happyRoutes(), objects: objectsFor(key, buildMkv()) });
    const { res } = await complete(env, {
      key,
      title: 'rendition',
      visibility: 'private',
      tags: ['x'],
    });
    expect(res.status).toBe(200);
    const meta = d1.executed.find((s) => SQL.catalogMetaInsert.test(s.sql));
    expect(meta).toBeTruthy();
    expect(meta!.params).toContain('private');
    // The thumbnail column is the published grid's key, never request text.
    expect(meta!.params).not.toContain('x-thumbnail');
    expect(meta!.params).toContain('');
  });

  it('rejects an MKV whose video track is not AV1, and deletes the upload', async () => {
    const { env, bucket } = setup({
      routes: happyRoutes(),
      objects: objectsFor(key, buildMkv({ videoCodec: 'V_MPEG4/ISO/AVC' })),
    });
    const { res, json } = await complete(env, { key, title: 'h264' });
    expect(res.status).toBe(422);
    expect(json.error).toBe('invalid .mkv');
    expect(json.reason).toContain('V_MPEG4/ISO/AVC');
    expect(json.reason).toContain('V_AV1');
    expect(bucket.objects.size).toBe(0);
  });

  it('rejects an MKV with no Opus audio track', async () => {
    const { env } = setup({
      routes: happyRoutes(),
      objects: objectsFor(key, buildMkv({ noAudio: true })),
    });
    const { res, json } = await complete(env, { key, title: 'silent' });
    expect(res.status).toBe(422);
    expect(json.reason).toContain('no audio track');
    expect(json.reason).toContain('Opus');
  });

  it('rejects a non-Matroska file sent under an .mkv name', async () => {
    // A `.zmbc` renamed to `.mkv` must not pass the container check.
    const { env, bucket } = setup({
      routes: happyRoutes(),
      objects: objectsFor(key, buildZmbc()),
    });
    const { res, json } = await complete(env, { key, title: 'wrong container' });
    expect(res.status).toBe(422);
    expect(json.reason).toContain('not a Matroska file');
    expect(bucket.objects.size).toBe(0);
  });

  it('does not consume the grant when the rendition is rejected', async () => {
    const { env, d1 } = setup({
      routes: happyRoutes(),
      objects: objectsFor(key, buildMkv({ docType: 'notmatroska' })),
    });
    const { res } = await complete(env, { key, title: 'bad doctype' });
    expect(res.status).toBe(422);
    expect(d1.executed.some((s) => SQL.pendingConsume.test(s.sql))).toBe(false);
  });

  it('413s for a rendition over the upload cap, and deletes it', async () => {
    const { env, bucket } = setup({ routes: happyRoutes(), objects: objectsFor(key, buildMkv()) });
    bucket.get = async () => ({
      size: MAX_UPLOAD_BYTES + 1,
      httpEtag: 'etag-big',
      arrayBuffer: async () => new ArrayBuffer(0),
    });
    const { res, json } = await complete(env, { key, title: 'huge' });
    expect(res.status).toBe(413);
    expect(json.max).toBe(MAX_UPLOAD_BYTES);
    expect(bucket.objects.size).toBe(0);
  });

  it('409s when the object changes between the check and the publish', async () => {
    // A second PUT after the check must fail the etag precondition rather than
    // publish bytes the checker never saw (R2 returns no body in that case).
    const { env, bucket } = setup({ routes: happyRoutes(), objects: objectsFor(key, buildMkv()) });
    const realGet = bucket.get.bind(bucket);
    bucket.get = async (k: string, opts?: { onlyIf?: { etagMatches?: string } }) => {
      if (opts?.onlyIf) return { size: 10, etag: 'etag-changed', httpEtag: 'etag-changed' };
      return realGet(k, opts);
    };
    const { res, json } = await complete(env, { key, title: 'raced' });
    expect(res.status).toBe(409);
    expect(json.error).toContain('upload changed during validation');
    expect(bucket.objects.has(stagingKey(key, 'lowres-stream/'))).toBe(false);
  });

  it('reads only the head of a rendition', async () => {
    const { env, bucket } = setup({ routes: happyRoutes(), objects: objectsFor(key, buildMkv()) });
    const realGet = bucket.get.bind(bucket);
    const ranges: unknown[] = [];
    bucket.get = async (k: string, opts?: { range?: { offset?: number; length?: number } }) => {
      ranges.push(opts?.range);
      return realGet(k, opts);
    };
    const { res } = await complete(env, { key, title: 'head only' });
    expect(res.status).toBe(200);
    expect(ranges[0]).toEqual({ offset: 0, length: expect.any(Number) });
    expect((ranges[0] as { length: number }).length).toBeLessThanOrEqual(4 * 1024 * 1024);
  });

  it('requires the .mkv key to be the caller’s own grant', async () => {
    const foreign = keyFor(USER_A, 'clip', 'a1b2c3', '.mkv');
    const { env } = setup({ routes: happyRoutes(), objects: objectsFor(foreign, buildMkv()) });
    const { res, json } = await complete(env, { key: foreign, title: 'stolen' }, tokenB);
    expect(res.status).toBe(403);
    expect(json.error).toBe('key not granted to this user');
  });

  it('rejects traversal in an .mkv key', async () => {
    const evil = `lowres-stream/u/${USER_A}/../other/evil.mkv`;
    const { env } = setup({ routes: happyRoutes(), objects: objectsFor(evil, buildMkv()) });
    const { res, json } = await complete(env, { key: evil, title: 'x' });
    expect(res.status).toBe(403);
    expect(json.error).toBe('key not granted to this user');
  });
});

// ── R2 + atomic write ──────────────────────────────────────────────────────

describe('upload-complete object handling', () => {
  const key = keyFor(USER_A);

  it('404s when the object is absent from the bucket', async () => {
    const { env } = setup({ routes: happyRoutes(), objects: {} });
    const { res, json } = await complete(env, { key, title: 'ghost' });
    expect(res.status).toBe(404);
    expect(json.error).toBe('object not found');
  });

  it('413s for an object larger than the presign cap', async () => {
    const { env } = setup({ routes: happyRoutes(), objects: objectsFor(key) });
    // Report an oversized `size` without allocating it — the cap check
    // reads `object.size` before the body is fetched.
    (env.ZMBC_BUCKET as unknown as FakeR2).get = async () => ({
      size: MAX_UPLOAD_BYTES + 1,
      httpEtag: 'etag-big',
      arrayBuffer: async () => new ArrayBuffer(0),
    });
    const { res, json } = await complete(env, { key, title: 'huge' });
    expect(res.status).toBe(413);
    expect(json.error).toBe('object too large');
    expect(json.max).toBe(MAX_UPLOAD_BYTES);
  });

  it('reads only the head of the object, never the whole upload', async () => {
    const { env } = setup({ routes: happyRoutes(), objects: objectsFor(key) });
    const bucket = env.ZMBC_BUCKET as unknown as FakeR2;
    const realGet = bucket.get.bind(bucket);
    const ranges: unknown[] = [];
    bucket.get = async (k: string, opts?: { range?: { offset?: number; length?: number } }) => {
      ranges.push(opts?.range);
      return realGet(k, opts);
    };
    const { res } = await complete(env, { key, title: 'head only' });
    expect(res.status).toBe(200);
    // The parse reads a ranged head; the later full read is the
    // etag-pinned copy, streamed in production.
    expect(ranges[0]).toEqual({ offset: 0, length: expect.any(Number) });
    expect((ranges[0] as { length: number }).length).toBeLessThan(512 * 1024);
  });

  it('shares one cap constant between presign and upload-complete', async () => {
    // A drifted constant would let presign grant a size upload-complete then
    // rejects (or worse, vice versa).
    const utils = await import('../utils');
    expect(utils.MAX_UPLOAD_BYTES).toBe(1024 * 1024 * 1024);
  });

  it('writes catalog, meta and grant consumption in ONE batch', async () => {
    const { env, d1 } = setup({ routes: happyRoutes(), objects: objectsFor(key) });
    await complete(env, { key, title: 'atomic' });
    expect(d1.batches).toHaveLength(1);
    const batch = d1.batches[0];
    expect(batch).toHaveLength(3);
    expect(SQL.catalogInsert.test(batch[0].sql)).toBe(true);
    expect(SQL.catalogMetaInsert.test(batch[1].sql)).toBe(true);
    expect(SQL.pendingConsume.test(batch[2].sql)).toBe(true);
  });

  it('returns 500 without partial state when the batch fails', async () => {
    const { env, d1 } = setup({
      routes: happyRoutes(),
      objects: objectsFor(key),
      failBatch: true,
    });
    const { res, json } = await complete(env, { key, title: 'doomed' });
    expect(res.status).toBe(500);
    expect(json.error).toBe('catalog write failed');
    // The batch was attempted but nothing was catalogued.
    expect(d1.batches).toHaveLength(1);
  });

  it('records the media type on the catalog row', async () => {
    const { env, d1 } = setup({ routes: happyRoutes(), objects: objectsFor(key) });
    await complete(env, { key, title: 'typed' });
    const insert = d1.batches[0].find((s) => SQL.catalogInsert.test(s.sql)) as ExecutedStatement;
    // `media_type` is the durable counterpart of the response's `catalogued`:
    // a `.zmbc` row can never be read as something the player must not open.
    expect(insert.sql).toContain('media_type');
    expect(insert.sql).toContain("'zmbc'");
    // A literal, not a bind: the client cannot choose it.
    expect(insert.params).toHaveLength(12);
    expect(insert.params.slice(-3)).toEqual([320, 200, 6000]);
  });

  it('derives the thumbnail key from the granted key, not the request', async () => {
    const grid = `${key.slice(0, -'.zmbc'.length)}-thumbgrid.avif`;
    const { env, d1 } = setup({
      routes: happyRoutes(),
      objects: { ...objectsFor(key), [stagingKey(grid, 'lowres-stream/')]: new Uint8Array([1, 2, 3]) },
    });
    const { json } = await complete(env, {
      key,
      title: 'x',
      thumbnail: 'https://evil.example/whatever.png',
    });
    expect(json.thumbnail).toBe(`${key.slice(0, -'.zmbc'.length)}-thumbgrid.avif`);
    const meta = d1.batches[0].find((s) => SQL.catalogMetaInsert.test(s.sql));
    expect(meta?.params[16]).toBe(json.thumbnail);
  });

  it('derives the uploader from the token, not the request', async () => {
    const { env, d1 } = setup({ routes: happyRoutes(), objects: objectsFor(key) });
    await complete(env, { key, title: 'x', uploader: 'Admin' });
    const meta = d1.batches[0].find((s) => SQL.catalogMetaInsert.test(s.sql));
    // ?14 is uploader in the catalog_meta INSERT.
    expect(meta?.params[13]).toBe('Alice');
  });

  it('leaves moderated = 0 on write-through', async () => {
    const { env, d1 } = setup({ routes: happyRoutes(), objects: objectsFor(key) });
    await complete(env, { key, title: 'x' });
    const insert = d1.batches[0].find((s) => SQL.catalogInsert.test(s.sql)) as ExecutedStatement;
    expect(insert.sql).toMatch(/moderated/);
    expect(insert.params).not.toContain(1); // moderated is a literal 0, not a bind
  });

  it('falls back to public for an unknown visibility', async () => {
    const { env, d1 } = setup({ routes: happyRoutes(), objects: objectsFor(key) });
    await complete(env, { key, title: 'x', visibility: 'nonsense' });
    const meta = d1.batches[0].find((s) => SQL.catalogMetaInsert.test(s.sql));
    expect(meta?.params[12]).toBe('public');
  });

  it('accepts each known visibility verbatim', async () => {
    for (const visibility of ['public', 'unlisted', 'private']) {
      const { env, d1 } = setup({ routes: happyRoutes(), objects: objectsFor(key) });
      await complete(env, { key, title: 'x', visibility });
      const meta = d1.batches[0].find((s) => SQL.catalogMetaInsert.test(s.sql));
      expect(meta?.params[12], visibility).toBe(visibility);
    }
  });

  it('rejects a non-array tags field instead of trusting it', async () => {
    const { env, d1 } = setup({ routes: happyRoutes(), objects: objectsFor(key) });
    const { res, json } = await complete(env, { key, title: 'x', tags: 'not-an-array' });
    expect(res.status).toBe(400);
    expect(json.error).toBe('invalid tags');
    expect(d1.batches).toHaveLength(0);
  });
});

// ── Stable id + media Cache-Control ────────────────────────────────────────

describe('upload-complete publish metadata', () => {
  const key = keyFor(USER_A);

  it('assigns the same `#/watch?id=` id as the catalog tooling, and never replaces one', async () => {
    // Reference values from the operator catalog tooling's make_media_id()
    // (not part of this repo).
    expect(makeMediaId('Second Reality!', key)).toBe('second-reality-1897');
    expect(makeMediaId('Ünïcode — État', key)).toBe('n-code-tat-1897');
    const { env, d1 } = setup({ routes: happyRoutes(), objects: objectsFor(key) });
    await complete(env, { key, title: 'Second Reality!' });
    const meta = d1.batches[0].find((s) => SQL.catalogMetaInsert.test(s.sql)) as ExecutedStatement;
    expect(meta.params[17]).toBe('second-reality-1897');
    expect(meta.sql).toContain('id = COALESCE(catalog_meta.id, excluded.id)');
  });

  it('publishes the .zmbc and its thumbgrid with a Cache-Control', async () => {
    const grid = `${key.slice(0, -'.zmbc'.length)}-thumbgrid.avif`;
    const { env, bucket } = setup({
      routes: happyRoutes(),
      objects: { ...objectsFor(key), [stagingKey(grid, 'lowres-stream/')]: new Uint8Array([1, 2, 3]) },
    });
    const puts = new Map<string, unknown>();
    const put = bucket.put.bind(bucket);
    bucket.put = (k, b, o) => (puts.set(k, o), put(k, b, o));
    expect((await complete(env, { key, title: 'x' })).res.status).toBe(200);
    for (const k of [key, grid]) {
      expect(puts.get(k), k).toMatchObject({ httpMetadata: { cacheControl: MEDIA_CACHE_CONTROL } });
    }
    expect(MEDIA_CACHE_CONTROL).not.toContain('immutable'); // recompress rewrites keys in place
  });

  it('publishes the card poster with the media Cache-Control, and drops an oversized one', async () => {
    const poster = `${key.slice(0, -'.zmbc'.length)}.thumb.avif`;
    const stagedPoster = stagingKey(poster, 'lowres-stream/');
    for (const [size, published] of [[3, true], [256 * 1024 + 1, false]] as const) {
      const { env, bucket } = setup({
        routes: happyRoutes(),
        objects: { ...objectsFor(key), [stagedPoster]: new Uint8Array(size) },
      });
      const puts = new Map<string, unknown>();
      const put = bucket.put.bind(bucket);
      bucket.put = (k, b, o) => (puts.set(k, o), put(k, b, o));
      expect((await complete(env, { key, title: 'x' })).res.status).toBe(200);
      if (published) {
        expect(puts.get(poster)).toMatchObject({ httpMetadata: { contentType: 'image/avif', cacheControl: MEDIA_CACHE_CONTROL } });
      } else {
        expect(puts.has(poster), `size ${size}`).toBe(false);
      }
      expect(await bucket.get(stagedPoster), 'staging is cleaned up').toBeNull();
    }
  });

  it('publishes the retained source capture beside the video, and cleans up staging', async () => {
    const stem = key.slice(0, -'.zmbc'.length);
    const source = `${stem}-source.avi`;
    const stagedSource = stagingKey(source, 'lowres-stream/');
    // A decoy that shares the listing prefix but is not a source part: the
    // publish must not sweep up whatever happens to sit beside the video.
    const decoy = `${stem}-source-notes.avi`;
    const { env, bucket } = setup({
      routes: happyRoutes(),
      objects: {
        ...objectsFor(key),
        [stagedSource]: new Uint8Array([1, 2, 3]),
        [stagingKey(decoy, 'lowres-stream/')]: new Uint8Array([9]),
      },
    });
    const puts = new Map<string, unknown>();
    const put = bucket.put.bind(bucket);
    bucket.put = (k, b, o) => (puts.set(k, o), put(k, b, o));

    expect((await complete(env, { key, title: 'x' })).res.status).toBe(200);
    expect(puts.get(source)).toMatchObject({
      httpMetadata: { contentType: SOURCE_AVI_CONTENT_TYPE, cacheControl: MEDIA_CACHE_CONTROL },
    });
    expect(await bucket.get(stagedSource), 'staging is cleaned up').toBeNull();
    expect(puts.has(decoy), 'not a source part').toBe(false);
    expect(await bucket.get(stagingKey(decoy, 'lowres-stream/'))).not.toBeNull();
  });

  it('copies a retained source inside the bucket when server-side copy is on', async () => {
    const stem = key.slice(0, -'.zmbc'.length);
    const source = `${stem}-source.avi`;
    const stagedSource = stagingKey(source, 'lowres-stream/');
    const { env, bucket } = setup({
      routes: happyRoutes(),
      objects: { ...objectsFor(key), [stagedSource]: new Uint8Array([1, 2, 3]) },
    });
    // The deployment has the bucket's own S3 endpoint (wrangler.toml).
    (env as unknown as Record<string, unknown>).R2_SERVER_SIDE_COPY = '1';

    const copies: Array<{ method: string; source: string }> = [];
    vi.stubGlobal('fetch', async (_url: string, init: RequestInit = {}) => {
      const method = init.method || 'GET';
      copies.push({
        method,
        source: new Headers(init.headers as HeadersInit).get('x-amz-copy-source') || '',
      });
      if (method === 'HEAD') {
        return new Response(null, {
          status: 200,
          headers: { etag: '"source-etag"', 'content-length': '3' },
        });
      }
      return new Response(
        '<CopyObjectResult><ETag>&quot;source-etag&quot;</ETag></CopyObjectResult>',
        { status: 200 }
      );
    });

    try {
      expect((await complete(env, { key, title: 'x' })).res.status).toBe(200);
    } finally {
      vi.unstubAllGlobals();
    }

    // The bucket copied the capture itself, so a 2 GiB source never passes
    // through the Worker and its staging copy is still dropped.
    expect(copies.filter((c) => c.source.endsWith(stagedSource)).map((c) => c.method)).toEqual([
      'PUT',
    ]);
    expect(bucket.reads, 'the source was never read through the binding').not.toContain(stagedSource);
    expect(bucket.objects.has(source), 'nothing streamed into the final key').toBe(false);
    expect(await bucket.get(stagedSource), 'staging is cleaned up').toBeNull();
  });

  it('publishes every part of a joined uploads source', async () => {
    const stem = key.slice(0, -'.zmbc'.length);
    const parts = [1, 2, 3].map((n) => `${stem}-source-${n}.avi`);
    const objects = { ...objectsFor(key) };
    for (const part of parts) objects[stagingKey(part, 'lowres-stream/')] = new Uint8Array([1]);
    const { env, bucket } = setup({ routes: happyRoutes(), objects });

    expect((await complete(env, { key, title: 'x' })).res.status).toBe(200);
    for (const part of parts) {
      expect(await bucket.head(part), part).not.toBeNull();
      expect(await bucket.head(stagingKey(part, 'lowres-stream/')), part).toBeNull();
    }
  });

  it('answers before the retained source copy finishes, then publishes it in the background', async () => {
    const stem = key.slice(0, -'.zmbc'.length);
    const source = `${stem}-source.avi`;
    const stagedSource = stagingKey(source, 'lowres-stream/');
    const { env, bucket } = setup({
      routes: happyRoutes(),
      objects: { ...objectsFor(key), [stagedSource]: new Uint8Array([1, 2, 3]) },
    });
    // A copy that never finishes until the test says so: if the handler
    // awaited it, this request could not return at all — which is exactly
    // what an uploader saw when the client gave up on the response.
    let release!: () => void;
    const gate = new Promise<void>((r) => (release = r));
    const put = bucket.put.bind(bucket);
    bucket.put = (async (k: string, b: Uint8Array, o: unknown) => {
      if (k === source) await gate;
      return put(k, b, o as never);
    }) as typeof bucket.put;

    const pending: Promise<unknown>[] = [];
    const ctx = { waitUntil: (p: Promise<unknown>) => pending.push(p) };
    const res = await uploadComplete(
      jsonRequest('/api/upload-complete', { token: tokenA, origin: TEST_ORIGIN, body: { key, title: 'x' } }),
      env,
      ctx
    );
    expect(res.status).toBe(200);
    expect(await bucket.get(source), 'not copied before the response').toBeNull();
    expect(pending.length, 'the copy was handed to the runtime').toBe(1);

    release();
    await pending[0];
    expect(await bucket.head(source), 'published in the background').not.toBeNull();
    expect(await bucket.get(stagedSource), 'staging is cleaned up').toBeNull();
  });

  it('records the upload in the modification trail', async () => {
    const { env, d1 } = setup({
      routes: [
        ...happyRoutes(),
        { match: /^SELECT name FROM users/, rows: [{ name: 'dev' }] },
        { match: /^INSERT INTO audit_log/, rows: [] },
      ],
      objects: objectsFor(key),
    });
    expect((await complete(env, { key, title: 'x' })).res.status).toBe(200);
    const row = d1.executed.find((s) => /^INSERT INTO audit_log/.test(s.sql));
    expect(row).toBeDefined();
    expect(row!.params[1]).toBe('video.upload');
    expect(row!.params[3]).toBe('dev');
    expect(row!.params[4]).toBe(key);
    expect(JSON.parse(String(row!.params[6]))).toMatchObject({ media_type: 'zmbc' });
  });

  it('publishes the staged encoding report beside the video, and drops an oversized one', async () => {
    const report = `${key.slice(0, -'.zmbc'.length)}.report.json`;
    const stagedReport = stagingKey(report, 'lowres-stream/');
    for (const [size, published] of [[2048, true], [4 * 1024 * 1024 + 1, false]] as const) {
      const body = JSON.stringify({ schema: 'zmbc-encoding-report/1' });
      const object = size === 2048 ? new TextEncoder().encode(body) : new Uint8Array(size);
      const { env, bucket } = setup({
        routes: happyRoutes(),
        objects: { ...objectsFor(key), [stagedReport]: object },
      });
      const puts = new Map<string, unknown>();
      const put = bucket.put.bind(bucket);
      bucket.put = (k, b, o) => (puts.set(k, o), put(k, b, o));
      expect((await complete(env, { key, title: 'x' })).res.status).toBe(200);
      if (published) {
        expect(puts.get(report)).toMatchObject({
          httpMetadata: { contentType: 'application/json', cacheControl: MEDIA_CACHE_CONTROL },
        });
      } else {
        expect(puts.has(report), `size ${size}`).toBe(false);
      }
      expect(await bucket.get(stagedReport), 'staging is cleaned up').toBeNull();
    }
  });
});

// ── Replacing a rendition in place ─────────────────────────────────────────
//
// A recompression publishes new bytes; when it changes the container the
// object key changes with it (`.zmbc` → `.mkv`). The video must not: the
// watch URLs are built from `catalog_meta.id` and `catalog.short_id`, so
// `replace_id` carries both onto the new row, retires the old one, and leaves
// the replaced objects recoverable under `trash/`.

describe('replacing a rendition', () => {
  const VIDEO_ID = 'zilog-a1b2';
  const SHORT_ID = 'q7Xk2p9a';
  const oldKey = `lowres-stream/u/${USER_A}/zilog-8f2a.zmbc`;

  const replacementRow = {
    object_key: oldKey,
    owner_id: USER_A,
    short_id: SHORT_ID,
    uploader: 'Alice',
    visibility: 'public',
  };

  /** Happy-path routes plus the `replace_id` lookup and its retirements. */
  function replaceRoutes(row: Row[] = [replacementRow]): D1Route[] {
    return [
      { match: SQL.catalogMetaById, rows: row },
      { match: SQL.catalogMetaDelete, rows: [] },
      { match: SQL.catalogDelete, rows: [] },
      ...happyRoutes(),
    ];
  }

  it('keeps the video id and short id when the container changes to AV1', async () => {
    const key = keyFor(USER_A, 'zilog', 'aa11bb', '.mkv');
    const { env, d1, bucket } = setup({
      routes: replaceRoutes(),
      // The rendition being replaced is already published, with its sidecars.
      objects: {
        ...objectsFor(key, buildMkv()),
        [oldKey]: new Uint8Array([0x5a, 0x4d, 0x42, 0x43]),
        [`lowres-stream/u/${USER_A}/zilog-8f2a-thumbgrid.avif`]: new Uint8Array([1]),
      },
    });

    const { res, json } = await complete(env, {
      key,
      title: 'Zilog',
      replace_id: VIDEO_ID,
      gop_count: 3,
    });

    expect(res.status).toBe(200);
    expect(json.catalogued).toBe(true);

    // The replaced rows go first inside the same batch: `catalog.short_id` is
    // unique, so the insert would collide with the row it inherits from.
    expect(d1.batches[0].map((s) => s.sql)).toEqual([
      expect.stringMatching(SQL.catalogMetaDelete),
      expect.stringMatching(SQL.catalogDelete),
      expect.stringMatching(SQL.catalogInsert),
      expect.stringMatching(SQL.catalogMetaInsert),
      expect.stringMatching(SQL.pendingConsume),
    ]);

    // Identity survives the container change …
    const insert = d1.executed.find((s) => SQL.catalogInsert.test(s.sql))!;
    expect(insert.params).toContain(SHORT_ID);
    expect(insert.params).toContain(USER_A); // the video's owner, not the caller
    const meta = d1.executed.find((s) => SQL.catalogMetaInsert.test(s.sql))!;
    expect(meta.params).toContain(VIDEO_ID);
    expect(meta.params).toContain('Alice'); // original attribution

    // … and the bytes it replaced are kept under trash/, not destroyed.
    expect(bucket.objects.has(oldKey)).toBe(false);
    expect(bucket.objects.has(`lowres-stream/trash/u/${USER_A}/zilog-8f2a.zmbc`)).toBe(true);
    // The sidecars document bytes that no longer exist, so they go too.
    expect(bucket.objects.has(`lowres-stream/trash/u/${USER_A}/zilog-8f2a-thumbgrid.avif`)).toBe(true);
  });

  it("refuses to replace another user's video", async () => {
    const key = keyFor(USER_A, 'zilog', 'aa11bb', '.mkv');
    const { env, d1 } = setup({
      routes: replaceRoutes([{ ...replacementRow, owner_id: USER_B }]),
      objects: objectsFor(key, buildMkv()),
    });

    const { res, json } = await complete(env, {
      key,
      title: 'Zilog',
      replace_id: VIDEO_ID,
    });

    expect(res.status).toBe(403);
    expect(json.error).toContain('another user');
    expect(d1.batches).toHaveLength(0);
  });

  it('answers 404 for a replace_id that names no video', async () => {
    const key = keyFor(USER_A, 'zilog', 'aa11bb', '.mkv');
    const { env, d1 } = setup({
      routes: replaceRoutes([]),
      objects: objectsFor(key, buildMkv()),
    });

    const { res } = await complete(env, { key, title: 'Zilog', replace_id: VIDEO_ID });

    expect(res.status).toBe(404);
    expect(d1.batches).toHaveLength(0);
  });

  it('recompressing to the same key only updates the row', async () => {
    const key = keyFor(USER_A, 'clip', 'a1b2c3', '.zmbc');
    const { env, d1, bucket } = setup({
      routes: replaceRoutes([{ ...replacementRow, object_key: key }]),
      objects: objectsFor(key),
    });

    const { res } = await complete(env, { key, title: 'clip', replace_id: VIDEO_ID });

    // Same key: nothing is deleted or trashed — the same rendition slot got
    // new bytes.
    expect(res.status).toBe(200);
    expect(d1.batches[0].some((s) => SQL.catalogDelete.test(s.sql))).toBe(false);
    expect(bucket.objects.has(key)).toBe(true);
  });
});
