// Local-dev storage: a local upload must reach `upload-complete` (and so the
// catalog database) through the Worker, and production must be untouched.

import { describe, it, expect, beforeEach } from 'vitest';
import { presignUpload } from '../presign';
import { devMedia, devUpload } from '../dev_storage';
import { stagingKey } from '../utils';
import { generateJWT } from '../auth';
import {
  FakeD1,
  FakeR2,
  QUOTA_ROUTES,
  SQL,
  TEST_ORIGIN,
  USER_A,
  USER_B,
  jsonRequest,
  keyFor,
  makeEnv,
} from './helpers';

const PREFIX = 'lowres-stream/';
let token: string;

beforeEach(async () => {
  token = await generateJWT(makeEnv({ d1: new FakeD1({ routes: [] }) }), USER_A, 'a@example.test', USER_A);
});

function devEnv(opts: { granted?: boolean; environment?: string; credentials?: boolean } = {}) {
  const bucket = new FakeR2();
  const d1 = new FakeD1({
    routes: [
      ...QUOTA_ROUTES,
      { match: SQL.pendingInsert, rows: [] },
      { match: SQL.keyTaken, rows: [] },
      { match: SQL.pendingGrantForThumbgrid, rows: opts.granted === false ? [] : [{ '1': 1 }] },
    ],
  });
  const env = makeEnv({
    d1,
    bucket,
    environment: opts.environment ?? 'development',
    r2Credentials: opts.credentials ? undefined : null,
  });
  return { env, bucket, d1 };
}

function put(key: string, body: Uint8Array, headers: Record<string, string> = {}): Request {
  return new Request(`http://localhost:8787/api/dev-upload?key=${encodeURIComponent(key)}`, {
    method: 'PUT',
    headers: { Authorization: `Bearer ${token}`, 'Content-Type': 'video/x-matroska', ...headers },
    body,
  });
}

describe('presign in local development', () => {
  it('signs for the Worker itself when no R2 credentials exist', async () => {
    const { env } = devEnv();
    const res = await presignUpload(
      jsonRequest('/api/presign-upload', {
        token,
        origin: TEST_ORIGIN,
        body: { filename: 'clip.mkv', file_size: 1000, content_type: 'video/x-matroska' },
      }),
      env,
    );
    expect(res.status).toBe(200);
    const json = (await res.json()) as { url: string; key: string };
    expect(json.url).toBe(`/api/dev-upload?key=${encodeURIComponent(stagingKey(json.key, PREFIX))}`);
  });

  it('still fails closed in production without credentials', async () => {
    const { env } = devEnv({ environment: 'production' });
    await expect(
      presignUpload(
        jsonRequest('/api/presign-upload', {
          token,
          origin: TEST_ORIGIN,
          body: { filename: 'clip.mkv', file_size: 1000, content_type: 'video/x-matroska' },
        }),
        env,
      ),
    ).rejects.toThrow(/R2 credentials not configured/);
  });
});

describe('PUT /api/dev-upload', () => {
  const final = keyFor(USER_A, 'clip', 'a1b2c3', '.mkv');
  const staged = stagingKey(final, PREFIX);

  it('stores the staging object where upload-complete will read it', async () => {
    const { env, bucket } = devEnv();
    const res = await devUpload(put(staged, new Uint8Array([1, 2, 3, 4]), { 'Content-Length': '4' }), env);
    expect(res.status).toBe(200);
    expect([...bucket.objects.get(staged)!.body]).toEqual([1, 2, 3, 4]);
  });

  it('needs a live pending grant for that key', async () => {
    const { env, bucket } = devEnv({ granted: false });
    const res = await devUpload(put(staged, new Uint8Array([1]), { 'Content-Length': '1' }), env);
    expect(res.status).toBe(403);
    expect(bucket.objects.size).toBe(0);
  });

  it('only writes staging keys, never published ones', async () => {
    const { env, bucket } = devEnv();
    const res = await devUpload(put(final, new Uint8Array([1]), { 'Content-Length': '1' }), env);
    expect(res.status).toBe(403);
    expect(bucket.objects.size).toBe(0);
  });

  it('requires a session', async () => {
    const { env } = devEnv();
    const req = new Request(`http://localhost:8787/api/dev-upload?key=${encodeURIComponent(staged)}`, {
      method: 'PUT',
      headers: { 'Content-Length': '1' },
      body: new Uint8Array([1]),
    });
    expect((await devUpload(req, env)).status).toBe(401);
  });

  it('does not exist in production', async () => {
    const { env } = devEnv({ environment: 'production' });
    expect((await devUpload(put(staged, new Uint8Array([1]), { 'Content-Length': '1' }), env)).status).toBe(404);
  });

  it('is not usable by another user’s grant', async () => {
    const { env } = devEnv({ granted: false });
    const other = await generateJWT(env, USER_B, 'b@example.test', USER_B);
    const req = put(staged, new Uint8Array([1]), { Authorization: `Bearer ${other}`, 'Content-Length': '1' });
    expect((await devUpload(req, env)).status).toBe(403);
  });
});

describe('GET /<prefix>/… (dev media)', () => {
  const key = `${PREFIX}u/${USER_A}/a1b2c3-clip.mkv`;

  it('serves a published object, whole or by range', async () => {
    const { env, bucket } = devEnv();
    bucket.put(key, new Uint8Array([10, 11, 12, 13, 14, 15]));

    const whole = await devMedia(new Request(`http://localhost:8787/${key}`), env);
    expect(whole.status).toBe(200);
    expect([...new Uint8Array(await whole.arrayBuffer())]).toEqual([10, 11, 12, 13, 14, 15]);

    const part = await devMedia(new Request(`http://localhost:8787/${key}`, { headers: { Range: 'bytes=2-4' } }), env);
    expect(part.status).toBe(206);
    expect(part.headers.get('Content-Range')).toBe('bytes 2-4/6');
    expect([...new Uint8Array(await part.arrayBuffer())]).toEqual([12, 13, 14]);
  });

  it('never serves staging objects, nor anything outside the prefix', async () => {
    const { env, bucket } = devEnv();
    bucket.put(stagingKey(key, PREFIX), new Uint8Array([1]));
    bucket.put('secrets/x', new Uint8Array([1]));
    expect((await devMedia(new Request(`http://localhost:8787/${stagingKey(key, PREFIX)}`), env)).status).toBe(404);
    expect((await devMedia(new Request('http://localhost:8787/secrets/x'), env)).status).toBe(404);
  });

  it('404s in production', async () => {
    const { env, bucket } = devEnv({ environment: 'production' });
    bucket.put(key, new Uint8Array([1]));
    expect((await devMedia(new Request(`http://localhost:8787/${key}`), env)).status).toBe(404);
  });
});
