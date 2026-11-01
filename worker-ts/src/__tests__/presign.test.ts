// POST /api/presign-upload — key policy.
//
// The presign response is the only thing standing between a browser and a
// signed PUT URL for an arbitrary R2 key. These tests pin the four
// properties that make that safe:
//
//   1. keys are namespaced per user — a caller cannot name someone else's
//      key, or any key outside their own namespace;
//   2. the signature covers the EXACT key (not a `starts-with` prefix
//      policy), so a granted upload cannot be redirected to another object;
//   3. the content type is an exact-match allowlist, one entry per video
//      kind (`.zmbc` → application/octet-stream, AV1 `.mkv` →
//      video/x-matroska) plus `image/avif` for sidecars;
//   4. credentials missing → fail closed, never sign with empty keys.
//
// Plus the thumbgrid path, which is the one place a client *does* name a key
// — and must therefore prove an existing pending grant for it.

import { describe, it, expect, beforeEach, vi } from 'vitest';
import { presignUpload } from '../presign';
import { MAX_UPLOAD_BYTES, MAX_SOURCE_AVI_BYTES, MAX_SOURCE_PARTS, SOURCE_AVI_CONTENT_TYPE, PRESIGN_TTL_SECS, COMPLETE_WINDOW_SECS, UPLOAD_HOURLY_LIMIT, UPLOAD_DAILY_LIMIT, MEDIA_CACHE_CONTROL, sanitizeStem } from '../utils';
import { generateJWT } from '../auth';
import {
  D1Route,
  FakeD1,
  QUOTA_ROUTES,
  SQL,
  TEST_ORIGIN,
  USER_A,
  USER_B,
  jsonRequest,
  keyFor,
  makeEnv,
  pendingRow,
  type Row,
} from './helpers';

let tokenA: string;
let tokenB: string;

async function tokenFor(userId: string): Promise<string> {
  const env = makeEnv({ d1: new FakeD1({ routes: [] }) });
  return generateJWT(env, userId, `${userId}@example.test`, userId);
}

beforeEach(async () => {
  tokenA = await tokenFor(USER_A);
  tokenB = await tokenFor(USER_B);
});

interface PresignSetup {
  routes?: D1Route[];
  credentials?: { accessKeyId: string; secretAccessKey: string } | null;
}

function setup(opts: PresignSetup = {}) {
  // The grant INSERT and the fresh-key check are on every success path, so
  // they are routed by default (a test's own routes come first and win);
  // a test that omits them would trip the strict "no route" guard.
  const d1 = new FakeD1({
    routes: [
      ...(opts.routes ?? []),
      ...QUOTA_ROUTES,
      // No counters yet: the pre-flight's read-only quota query allows.
      { match: SQL.uploadQuotaRead, rows: [] },
      { match: SQL.pendingInsert, rows: [] },
      { match: SQL.keyTaken, rows: [] },
    ],
  });
  const env = makeEnv({ d1, r2Credentials: opts.credentials });
  return { d1, env };
}

const OCTET = 'application/octet-stream';
const MATROSKA = 'video/x-matroska';

async function post(env: ReturnType<typeof makeEnv>, body: unknown, token = tokenA) {
  const res = await presignUpload(
    jsonRequest('/api/presign-upload', { token, origin: TEST_ORIGIN, body }),
    env
  );
  return { res, json: (await res.json()) as Record<string, unknown> };
}

// ── Auth + origin ──────────────────────────────────────────────────────────

describe('presign auth', () => {
  it('rejects a request with no bearer token', async () => {
    const { env } = setup();
    const res = await presignUpload(
      jsonRequest('/api/presign-upload', { token: null, body: {} }),
      env
    );
    expect(res.status).toBe(401);
  });

  it('rejects a token signed with a different secret', async () => {
    const { env } = setup();
    // A genuinely different secret — reusing TEST_JWT_SECRET here would mint a
    // perfectly valid token and the assertion would pass for the wrong reason.
    const foreignEnv = {
      ...makeEnv({ d1: new FakeD1({ routes: [] }) }),
      JWT_SECRET: 'a-completely-different-secret-of-32-plus-chars',
    } as ReturnType<typeof makeEnv>;
    const foreign = await generateJWT(foreignEnv, USER_A, 'a@b.test', 'a');
    const { res } = await post(env, { filename: 'a.avi', file_size: 4096, content_type: OCTET }, foreign);
    expect(res.status).toBe(401);
  });

  it('rejects an expired token', async () => {
    const { env } = setup();
    // `generateJWT` issues a 30-day TTL, so mint one and then step the clock
    // past its `exp`.
    const stale = await generateJWT(env, USER_A, 'a@b.test', 'a');
    vi.useFakeTimers();
    try {
      vi.setSystemTime(Date.now() + 31 * 24 * 3600 * 1000);
      const { res } = await post(env, {
        filename: 'a.avi',
        file_size: 4096,
        content_type: OCTET,
      }, stale);
      expect(res.status).toBe(401);
    } finally {
      vi.useRealTimers();
    }
  });

  it('rejects a request from a foreign origin', async () => {
    const { env } = setup();
    const res = await presignUpload(
      jsonRequest('/api/presign-upload', {
        token: tokenA,
        origin: 'https://evil.example',
        body: { filename: 'a.avi', file_size: 10, content_type: OCTET },
      }),
      env
    );
    expect(res.status).toBe(403);
  });

  it('accepts a request with no Origin header (non-browser client)', async () => {
    const { env } = setup();
    const { res } = await post(env, { filename: 'a.avi', file_size: 4096, content_type: OCTET });
    expect(res.status).toBe(200);
  });
});

// ── Rate-limit pre-check (frontend calls /api/auth/upload-ok before starting)
// ─────────────────────────────────────────────────────────────────────────────

import { uploadOk } from '../upload_ok';

function uploadOkRequest(token: string | null, action: string): Request {
  return jsonRequest('/api/auth/upload-ok', { token, origin: TEST_ORIGIN, body: { action } });
}

describe('upload-ok pre-check', () => {
  /** The counters `checkUploadQuota` reads, as D1 would return them. */
  function counters(over: { hour?: number; day?: number } = {}): D1Route {
    const now = Math.floor(Date.now() / 1000);
    const rows: Row[] = [];
    if (over.hour !== undefined) {
      rows.push({ action: 'upload', count: over.hour, window_start: now - (now % 3600) });
    }
    if (over.day !== undefined) {
      rows.push({ action: 'upload_daily', count: over.day, window_start: now - (now % 86400) });
    }
    return { match: SQL.uploadQuotaRead, rows };
  }

  it('returns 200 for a signed-in user within quota', async () => {
    const { env } = setup({ routes: [counters({ hour: 3, day: 4 })] });
    const r = await uploadOk(uploadOkRequest(tokenA, 'upload'), env) as unknown as {
      status: number;
      json: () => Promise<{ ok: boolean }>;
    };
    expect(r.status).toBe(200);
    expect((await r.json()).ok).toBe(true);
  });

  it('returns 200 when the user has no counters yet', async () => {
    const { env } = setup({ routes: [counters()] });
    const r = await uploadOk(uploadOkRequest(tokenA, 'upload'), env) as unknown as { status: number };
    expect(r.status).toBe(200);
  });

  it('returns 429 once the hourly quota is spent, with the time it resets', async () => {
    const { env } = setup({ routes: [counters({ hour: UPLOAD_HOURLY_LIMIT, day: 12 })] });
    const r = await uploadOk(uploadOkRequest(tokenA, 'upload'), env) as unknown as {
      status: number;
      json: () => Promise<{ error: string; limit: string; retry_after: number }>;
    };
    expect(r.status).toBe(429);
    const body = await r.json();
    expect(body.error).toBe('rate limit exceeded');
    expect(body.limit).toBe('hour');
    expect(body.retry_after).toBeGreaterThan(0);
    expect(body.retry_after).toBeLessThanOrEqual(3600);
  });

  it('returns 429 on an exhausted daily quota, however fresh the hour is', async () => {
    const { env } = setup({ routes: [counters({ hour: 1, day: UPLOAD_DAILY_LIMIT })] });
    const r = await uploadOk(uploadOkRequest(tokenA, 'upload'), env) as unknown as {
      status: number;
      json: () => Promise<{ limit: string; retry_after: number }>;
    };
    expect(r.status).toBe(429);
    const body = await r.json();
    expect(body.limit).toBe('day');
    expect(body.retry_after).toBeGreaterThan(3600);
  });

  it('does not spend quota: the pre-flight never writes a counter', async () => {
    // Asking "may I start?" must not change the answer — the pre-flight is a
    // pure read, while the presign call is the one that counts.
    const { env, d1 } = setup({ routes: [counters({ hour: 3 })] });
    const probe = await uploadOk(uploadOkRequest(tokenA, 'upload'), env);
    expect(probe.status).toBe(200);

    const writes = d1.executed.filter((s) => /rate_limits/.test(s.sql) && !/^\s*SELECT/i.test(s.sql));
    expect(writes).toEqual([]);
    expect(d1.executed.some((s) => SQL.pendingInsert.test(s.sql))).toBe(false);
  });

  it('returns 401 without a valid token', async () => {
    const { env } = setup();
    const r = await uploadOk(uploadOkRequest(null, 'upload'), env) as unknown as { status: number };
    expect(r.status).toBe(401);
  });

  it('returns 400 for an unknown action', async () => {
    const { env } = setup();
    const r = await uploadOk(uploadOkRequest(tokenA, 'encode'), env) as unknown as { status: number; json: () => Promise<{ error: string }> };
    expect(r.status).toBe(400);
    expect((await r.json()).error).toBe('unsupported action');
  });

  it('still writes the pending_uploads grant on a presign after upload-ok returned 200', async () => {
    const { env, d1 } = setup();
    const token = await tokenFor(USER_A);
    const probe = await uploadOk(uploadOkRequest(token, 'upload'), env);
    expect(probe.status).toBe(200);
    const presign = await post(env, { filename: 'a.avi', file_size: 4096, content_type: OCTET }, token);
    expect(presign.res.status).toBe(200);
    expect(d1.executed.some((s) => SQL.pendingInsert.test(s.sql))).toBe(true);
  });
});

// ── The key is derived, never client-chosen ────────────────────────────────

describe('presign key policy', () => {
  it('namespaces the key under the caller identity', async () => {
    const { env } = setup();
    const { res, json } = await post(env, {
      filename: 'my capture.avi',
      file_size: 4096,
      content_type: OCTET,
    });
    expect(res.status).toBe(200);
    expect(json.key).toMatch(new RegExp(`^lowres-stream/u/${USER_A}/`));
    expect(json.key).toMatch(/\.zmbc$/);
  });

  it('ignores any key the client tries to supply', async () => {
    const { env } = setup();
    const { json } = await post(env, {
      filename: 'a.avi',
      file_size: 4096,
      content_type: OCTET,
      // Every one of these is attacker-controlled and must not reach the key.
      key: `lowres-stream/u/${USER_B}/stolen.zmbc`,
      object_key: 'lowres-stream/manifest.json',
    });
    expect(json.key).not.toContain('stolen');
    expect(json.key).not.toContain('manifest.json');
    expect(json.key).toContain(USER_A);
  });

  it('never lets a filename escape the user namespace', async () => {
    const { env } = setup();
    const { json } = await post(env, {
      filename: '../../../../etc/passwd',
      file_size: 4096,
      content_type: OCTET,
    });
    const key = json.key as string;
    expect(key).toMatch(new RegExp(`^lowres-stream/u/${USER_A}/[0-9a-f-]+-`));
    // Exactly the namespace's own separators: no traversal segment, and no
    // `..` (upload-complete rejects a key containing either, so a key that
    // carried one could never be completed).
    const stem = key.slice(`lowres-stream/u/${USER_A}/`.length);
    expect(stem).not.toContain('..');
    expect(stem).not.toContain('/');
    expect(key.split('/')).toHaveLength(4);
  });

  it('strips a `.zmbc` extension so keys never double up', async () => {
    const { env } = setup();
    const { json } = await post(env, {
      filename: 'clip.zmbc',
      file_size: 4096,
      content_type: OCTET,
    });
    expect(json.key).toMatch(/-clip\.zmbc$/);
    expect(json.key).not.toMatch(/\.zmbc\.zmbc$/);
  });

  it('gives two uploads distinct keys (short hash prefix)', async () => {
    const { env } = setup();
    const first = await post(env, { filename: 'a.avi', file_size: 4096, content_type: OCTET });
    const second = await post(env, { filename: 'a.avi', file_size: 4096, content_type: OCTET });
    expect(first.json.key).toMatch(new RegExp(`^lowres-stream/u/${USER_A}/[0-9a-f]{6}-a\\.avi\\.zmbc$`));
    expect(first.json.key).not.toBe(second.json.key);
  });

  it('redraws a key that was already granted or catalogued — never reuses it', async () => {
    let checks = 0;
    const { env, d1 } = setup({
      routes: [{ match: SQL.keyTaken, rows: () => (++checks === 1 ? [{ '1': 1 }] : []) }],
    });
    const { res, json } = await post(env, { filename: 'a.avi', file_size: 4096, content_type: OCTET });
    expect(res.status).toBe(200);
    const probed = d1.executed.filter((s) => SQL.keyTaken.test(s.sql)).map((s) => s.params[0]);
    expect(probed).toHaveLength(2);
    expect(json.key).toBe(probed[1]);
    expect(json.key).not.toBe(probed[0]);
  });

  it('gives up with 503 when every drawn key is taken', async () => {
    const { env, d1 } = setup({ routes: [{ match: SQL.keyTaken, rows: [{ '1': 1 }] }] });
    const { res } = await post(env, { filename: 'a.avi', file_size: 4096, content_type: OCTET });
    expect(res.status).toBe(503);
    expect(d1.executed.some((s) => SQL.pendingInsert.test(s.sql))).toBe(false);
  });

  it('issues a PUT against the exact final key, with no prefix policy', async () => {
    const { env } = setup();
    const { json } = await post(env, { filename: 'a.avi', file_size: 4096, content_type: OCTET });
    const url = new URL(json.url as string);

    expect(json.method).toBe('PUT');
    // The URL names the FINAL key: the PUT lands where the object is served,
    // and nothing is copied afterwards.
    expect(url.pathname).toBe(`/zmbc-media/${json.key as string}`);
    expect(json.key).toMatch(/^lowres-stream\/u\//);
    // SigV4 query auth only — a `policy` document would imply a prefix grant.
    expect(url.searchParams.get('X-Amz-Algorithm')).toBe('AWS4-HMAC-SHA256');
    // Size, type and cache policy are signed, so R2 refuses any other PUT.
    expect(url.searchParams.get('X-Amz-SignedHeaders')).toBe(
      'cache-control;content-length;content-type;host'
    );
    expect((json.headers as Record<string, string>)['Cache-Control']).toBe(MEDIA_CACHE_CONTROL);
    expect(url.searchParams.get('X-Amz-Signature')).toMatch(/^[0-9a-f]{64}$/);
    expect(url.searchParams.has('policy')).toBe(false);
    expect(url.search).not.toContain('starts-with');
  });

  it('names the browser-facing endpoint, never the Worker-internal one', async () => {
    const { env } = setup();
    // The dev stack splits the two: `R2_ENDPOINT` is the host the *browser*
    // resolves (possibly a `.local` alias only the client knows),
    // `R2_ENDPOINT_INTERNAL` the loopback the Worker uses for its own reads.
    // A presigned URL carrying the internal host would be unreachable from the
    // browser; carrying the public one is the whole point.
    const split = {
      ...env,
      R2_ENDPOINT: 'http://zen.local:9000',
      R2_ENDPOINT_INTERNAL: 'http://localhost:9000',
    } as typeof env;
    const { json } = await post(split, { filename: 'a.avi', file_size: 4096, content_type: OCTET });
    const url = new URL(json.url as string);
    expect(url.host).toBe('zen.local:9000');
    expect(json.url).not.toContain('localhost');
  });

  it('binds the signature to the key — a different key yields a different signature', async () => {
    const { env } = setup();
    const first = await post(env, { filename: 'a.avi', file_size: 4096, content_type: OCTET });
    const second = await post(env, { filename: 'b.avi', file_size: 4096, content_type: OCTET });
    const sigOf = (u: string) => new URL(u).searchParams.get('X-Amz-Signature');
    expect(sigOf(first.json.url as string)).not.toBe(sigOf(second.json.url as string));
  });

  it('derives thumbgrid_key from the granted video key', async () => {
    const { env } = setup();
    const { json } = await post(env, { filename: 'a.avi', file_size: 4096, content_type: OCTET });
    const key = json.key as string;
    expect(json.thumbgrid_key).toBe(`${key.slice(0, -'.zmbc'.length)}-thumbgrid.avif`);
  });
});

// ── Wire contract ──────────────────────────────────────────────────────────

describe('presign request validation', () => {
  it('accepts camelCase fields as well as snake_case', async () => {
    const { env } = setup();
    const { res } = await post(env, { filename: 'a.avi', fileSize: 4096, contentType: OCTET });
    expect(res.status).toBe(200);
  });

  it('allows exactly the video kinds plus thumbgrids', async () => {
    // `image/avif` is only meaningful as a thumbgrid sidecar, so it must name
    // an owned `.zmbc` video key — a bare filename is correctly refused.
    const { env } = setup({ routes: [{ match: SQL.pendingGrantForThumbgrid, rows: [{ '1': 1 }] }] });
    const octet = await post(env, {
      filename: 'a.avi',
      file_size: 4096,
      content_type: OCTET,
    });
    expect(octet.res.status).toBe(200);

    const matroska = await post(env, {
      filename: 'a.mkv',
      file_size: 4096,
      content_type: MATROSKA,
    });
    expect(matroska.res.status).toBe(200);

    const avif = await post(env, {
      filename: keyFor(USER_A),
      file_size: 4096,
      content_type: 'image/avif',
    });
    expect(avif.res.status).toBe(200);
  });

  it('grants an AV1 `.mkv` under its own extension with its own grid key', async () => {
    const { env } = setup();
    const { res, json } = await post(env, {
      filename: 'capture.mkv',
      file_size: 900 * 1024 * 1024,
      content_type: MATROSKA,
    });
    expect(res.status).toBe(200);
    const key = json.key as string;
    expect(key).toMatch(new RegExp(`^lowres-stream/u/${USER_A}/[0-9a-f]{6}-capture\\.mkv$`));
    expect(json.headers).toEqual({
      'Content-Type': MATROSKA,
      // Signed, so the browser can only store the object with this policy.
      'Cache-Control': MEDIA_CACHE_CONTROL,
    });
    // The rendition's in-pass grid attaches to the `.mkv`, exactly like a
    // `.zmbc`'s — same `<stem>-thumbgrid.avif` convention.
    expect(json.thumbgrid_key).toBe(key.replace(/\.mkv$/, '-thumbgrid.avif'));
  });

  it('refuses a video whose name and content type disagree', async () => {
    const { env } = setup();
    // The extension picks the exact content type the PUT is signed for (see
    // VIDEO_KINDS), so neither format can be uploaded under the other's name.
    const mkvAsOctet = await post(env, {
      filename: 'capture.mkv',
      file_size: 4096,
      content_type: OCTET,
    });
    expect(mkvAsOctet.res.status).toBe(400);
    expect(mkvAsOctet.json.error).toContain('video/x-matroska');

    const zmbcAsMatroska = await post(env, {
      filename: 'capture.zmbc',
      file_size: 4096,
      content_type: MATROSKA,
    });
    expect(zmbcAsMatroska.res.status).toBe(400);
    expect(zmbcAsMatroska.json.error).toContain('application/octet-stream');
  });

  it('strips a `.mkv` extension so keys never double up', async () => {
    const { env } = setup();
    const { json } = await post(env, {
      filename: 'capture.mkv',
      file_size: 4096,
      content_type: MATROSKA,
    });
    expect(json.key).not.toContain('.mkv.mkv');
    expect((json.key as string).endsWith('.mkv')).toBe(true);
  });

  it('refuses any other content type', async () => {
    const { env } = setup();
    // `application/json` is not in this list: it is the encoding report's own
    // type, and the sidecar branch refuses it unless it names an owned video.
    for (const ct of [
      'text/html',
      'image/png',
      'text/plain',
      'video/mp4',
      'video/webm',
      'video/x-matroska-evil',
    ]) {
      const { res, json } = await post(env, { filename: 'a.avi', file_size: 4096, content_type: ct });
      expect(res.status, ct).toBe(400);
      expect(json.error).toBe('content type not allowed');
    }
  });

  it('does not accept a content-type prefix or suffix match', async () => {
    const { env } = setup();
    // An allowlist checked with `startsWith` would let both of these through.
    for (const ct of ['application/octet-stream-evil', 'x-application/octet-stream']) {
      const { res } = await post(env, { filename: 'a.avi', file_size: 4096, content_type: ct });
      expect(res.status, ct).toBe(400);
    }
  });

  it('rejects a size above the cap that upload-complete enforces', async () => {
    const { env } = setup();
    const { res, json } = await post(env, {
      filename: 'a.avi',
      file_size: MAX_UPLOAD_BYTES + 1,
      content_type: OCTET,
    });
    expect(res.status).toBe(400);
    expect(json.error).toBe('file size out of range (max 1024 MiB)');
    expect(json.max).toBe(MAX_UPLOAD_BYTES);
  });

  it('rejects a zero or negative size', async () => {
    const { env } = setup();
    for (const size of [0, -1]) {
      const { res } = await post(env, { filename: 'a.avi', file_size: size, content_type: OCTET });
      expect(res.status, String(size)).toBe(400);
    }
  });

  it('rejects a non-numeric size', async () => {
    const { env } = setup();
    for (const size of ['big', null, undefined, {}]) {
      const { res } = await post(env, { filename: 'a.avi', file_size: size, content_type: OCTET });
      expect(res.status, JSON.stringify(size)).toBe(400);
    }
  });

  it('rejects an empty filename', async () => {
    const { env } = setup();
    for (const name of ['', '!!!', '///']) {
      const { res } = await post(env, { filename: name, file_size: 4096, content_type: OCTET });
      expect(res.status, JSON.stringify(name)).toBe(400);
    }
  });

  it('fails closed when R2 credentials are absent', async () => {
    // No bucket configured: answer a JSON 503 instead of signing a URL with
    // empty credentials (or crashing into a 500 the page can only report as
    // "failed").
    const { env } = setup({ credentials: null });
    const res = await presignUpload(
      jsonRequest('/api/presign-upload', {
        token: tokenA,
        origin: TEST_ORIGIN,
        body: { filename: 'a.avi', file_size: 4096, content_type: OCTET },
      }),
      env
    );
    expect(res.status).toBe(503);
    expect(((await res.json()) as { error: string }).error).toMatch(/not configured/i);
  });
});

// ── Every grant is recorded ────────────────────────────────────────────────

describe('presign records the pending_uploads grant', () => {
  it('inserts a grant for the exact key it signed', async () => {
    const { env, d1 } = setup();
    const { json } = await post(env, { filename: 'a.avi', file_size: 4096, content_type: OCTET });
    const key = json.key as string;

    const insert = d1.executed.find((s) => SQL.pendingInsert.test(s.sql));
    expect(insert).toBeDefined();
    expect(insert?.params[0]).toBe(key);
    expect(insert?.params[1]).toBe(USER_A);
    expect(Number(insert?.params[3])).toBeGreaterThan(Math.floor(Date.now() / 1000));
  });

  it('keeps the grant completable long after the URL stops accepting a new PUT', async () => {
    const { env, d1 } = setup();
    const { json } = await post(env, { filename: 'a.avi', file_size: 4096, content_type: OCTET });
    const insert = d1.executed.find((s) => SQL.pendingInsert.test(s.sql));
    const ttl = Number(insert?.params[3]) - Number(insert?.params[2]);
    expect(ttl).toBe(PRESIGN_TTL_SECS + COMPLETE_WINDOW_SECS);
    expect(json.expires).toBe(PRESIGN_TTL_SECS); // the signed URL itself stays short
  });

  it('re-arms a consumed grant rather than failing the upsert', async () => {
    const { env, d1 } = setup();
    await post(env, { filename: 'a.avi', file_size: 4096, content_type: OCTET });
    const insert = d1.executed.find((s) => SQL.pendingInsert.test(s.sql));
    // The ON CONFLICT branch must clear `consumed`, or a replayed key could
    // never be re-uploaded.
    expect(insert?.sql).toMatch(/ON CONFLICT\(key\) DO UPDATE SET/i);
    expect(insert?.sql).toMatch(/consumed = 0/i);
  });
});

// ── Thumbgrids: the one path where the client names the key ────────────────

describe('presign thumbgrid targeting', () => {
  /** The caller holds a live grant for the video being sidecarred. */
  const granted = (): D1Route => ({
    match: SQL.pendingGrantForThumbgrid,
    rows: [{ '1': 1 }],
  });

  it('issues a thumbgrid key beside the video the caller owns', async () => {
    const videoKey = keyFor(USER_A);
    const { env } = setup({ routes: [granted()] });
    const { res, json } = await post(env, {
      filename: videoKey,
      file_size: 8192,
      content_type: 'image/avif',
    });
    expect(res.status).toBe(200);
    expect(json.key).toBe(`${videoKey.slice(0, -'.zmbc'.length)}-thumbgrid.avif`);
  });

  it('refuses a thumbgrid for a key in another user namespace', async () => {
    const { env } = setup({ routes: [granted()] });
    const { res, json } = await post(env, {
      filename: keyFor(USER_B),
      file_size: 8192,
      content_type: 'image/avif',
    });
    expect(res.status).toBe(400);
    expect(json.error).toBe('invalid thumbgrid target');
  });

  it('refuses a thumbgrid for a video with no pending grant', async () => {
    const { env } = setup({ routes: [{ match: SQL.pendingGrantForThumbgrid, rows: [] }] });
    const { res, json } = await post(env, {
      filename: keyFor(USER_A),
      file_size: 8192,
      content_type: 'image/avif',
    });
    expect(res.status).toBe(403);
    expect(json.error).toBe('no pending upload for this key');
  });

  it('refuses a non-.zmbc thumbgrid target', async () => {
    const { env } = setup({ routes: [granted()] });
    const { res } = await post(env, {
      filename: `${keyFor(USER_A)}-thumbgrid.avif`,
      file_size: 8192,
      content_type: 'image/avif',
    });
    expect(res.status).toBe(400);
  });

  it('issues a capped card-poster key beside the video', async () => {
    const videoKey = keyFor(USER_A);
    const { env } = setup({ routes: [granted()] });
    const ok = await post(env, { filename: videoKey, file_size: 20_000, content_type: 'image/avif', kind: 'poster' });
    expect(ok.res.status).toBe(200);
    expect(ok.json.key).toBe(`${videoKey.slice(0, -'.zmbc'.length)}.thumb.avif`);
    const big = await post(env, { filename: videoKey, file_size: 256 * 1024 + 1, content_type: 'image/avif', kind: 'poster' });
    expect(big.res.status).toBe(400);
    expect(big.json.error).toBe('poster too large');
  });

  it('refuses a poster for a video with no pending grant', async () => {
    const { env } = setup({ routes: [{ match: SQL.pendingGrantForThumbgrid, rows: [] }] });
    const { res } = await post(env, { filename: keyFor(USER_A), file_size: 8192, content_type: 'image/avif', kind: 'poster' });
    expect(res.status).toBe(403);
  });

  it('does not let a thumbgrid request write outside the namespace', async () => {
    const videoKey = keyFor(USER_A);
    const { env } = setup({ routes: [granted()] });
    const { json } = await post(env, {
      filename: videoKey,
      file_size: 8192,
      content_type: 'image/avif',
    });
    expect(json.key).toMatch(new RegExp(`^lowres-stream/u/${USER_A}/`));
  });

  it('issues a capped encoding-report key beside the video', async () => {
    const videoKey = keyFor(USER_A);
    const { env } = setup({ routes: [granted()] });
    const ok = await post(env, {
      filename: videoKey,
      file_size: 12_000,
      content_type: 'application/json',
      kind: 'report',
    });
    expect(ok.res.status).toBe(200);
    expect(ok.json.key).toBe(`${videoKey.slice(0, -'.zmbc'.length)}.report.json`);
    // An AV1 rendition gets its own report, beside its own key.
    const mkv = await post(env, {
      filename: `${keyFor(USER_A).replace(/\.zmbc$/, '')}.mkv`,
      file_size: 12_000,
      content_type: 'application/json',
      kind: 'report',
    });
    expect(mkv.json.key).toMatch(/\.report\.json$/);

    const big = await post(env, {
      filename: videoKey,
      file_size: 4 * 1024 * 1024 + 1,
      content_type: 'application/json',
      kind: 'report',
    });
    expect(big.res.status).toBe(400);
    expect(big.json.error).toBe('report too large');
  });

  it('refuses an image sidecar sent as application/json', async () => {
    const { env } = setup({ routes: [granted()] });
    const { res } = await post(env, {
      filename: keyFor(USER_A),
      file_size: 8192,
      content_type: 'application/json',
      kind: 'thumbgrid',
    });
    expect(res.status).toBe(400);
  });

  it('refuses a report for a video with no pending grant', async () => {
    const { env } = setup({ routes: [{ match: SQL.pendingGrantForThumbgrid, rows: [] }] });
    const { res } = await post(env, {
      filename: keyFor(USER_A),
      file_size: 8192,
      content_type: 'application/json',
      kind: 'report',
    });
    expect(res.status).toBe(403);
  });
});

// ── Retained source captures (`<stem>-source.avi`) ─────────────────────────
//
// The capture a video was encoded from is stored beside it so the encoding can
// be redone later. It is a sidecar — it belongs to a video the caller owns and
// is pending — but it is the one sidecar that may be larger than the video
// itself, so its cap is its own.

describe('presign retained sources', () => {
  const granted = (): D1Route => ({
    match: SQL.pendingGrantForThumbgrid,
    rows: [{ '1': 1 }],
  });

  const source = (filename: string, extra: Record<string, unknown> = {}) => ({
    filename,
    file_size: 8192,
    content_type: SOURCE_AVI_CONTENT_TYPE,
    kind: 'source',
    ...extra,
  });

  it('issues a source key beside the video the caller owns', async () => {
    const videoKey = keyFor(USER_A);
    const { env } = setup({ routes: [granted()] });
    const { res, json } = await post(env, source(videoKey));
    expect(res.status).toBe(200);
    expect(json.key).toBe(`${videoKey.slice(0, -'.zmbc'.length)}-source.avi`);
  });

  it('accepts a capture larger than the 1 GiB rendition cap', async () => {
    // A 2 GiB capture may produce a 700 MB rendition, so the source cannot be
    // held to the rendition's cap — but it is held to its own.
    const videoKey = keyFor(USER_A);
    const { env } = setup({ routes: [granted()] });
    const ok = await post(env, source(videoKey, { file_size: MAX_UPLOAD_BYTES + 1 }));
    expect(ok.res.status).toBe(200);

    const tooBig = await post(env, source(videoKey, { file_size: MAX_SOURCE_AVI_BYTES + 1 }));
    expect(tooBig.res.status).toBe(400);
    expect(tooBig.json.error).toBe('source capture too large');
    expect(tooBig.json.max).toBe(MAX_SOURCE_AVI_BYTES);
  });

  it('numbers the parts of a joined upload', async () => {
    const videoKey = keyFor(USER_A);
    const { env } = setup({ routes: [granted(), granted(), granted()] });
    const stem = videoKey.slice(0, -'.zmbc'.length);
    const keys: string[] = [];
    for (const part of [1, 2, 3]) {
      const { res, json } = await post(env, source(videoKey, { part, parts: 3 }));
      expect(res.status).toBe(200);
      keys.push(json.key as string);
    }
    expect(keys).toEqual([`${stem}-source-1.avi`, `${stem}-source-2.avi`, `${stem}-source-3.avi`]);
  });

  it('refuses a source that does not say it is one', async () => {
    const { env } = setup({ routes: [granted()] });
    // A bare `video/x-msvideo` upload is not a sidecar the caller may place.
    const { res, json } = await post(env, {
      filename: keyFor(USER_A),
      file_size: 8192,
      content_type: SOURCE_AVI_CONTENT_TYPE,
    });
    expect(res.status).toBe(400);
    expect(json.error).toBe('source captures must be sent with kind=source');
  });

  it('refuses a part that cannot exist', async () => {
    const { env } = setup({ routes: [granted()] });
    for (const bad of [
      { part: 0, parts: 2 },
      { part: 3, parts: 2 },
      { part: 1.5, parts: 2 },
      { part: 1, parts: 0 },
      { part: 1, parts: MAX_SOURCE_PARTS + 1 },
    ]) {
      const { res, json } = await post(env, source(keyFor(USER_A), bad));
      expect(res.status, JSON.stringify(bad)).toBe(400);
      expect(json.error).toBe('invalid source part');
    }
  });

  it('rides on the video that is still pending, and nobody else\'s', async () => {
    const noGrant = await post(
      setup({ routes: [{ match: SQL.pendingGrantForThumbgrid, rows: [] }] }).env,
      source(keyFor(USER_A))
    );
    expect(noGrant.res.status).toBe(403);

    const foreign = await post(setup({ routes: [granted()] }).env, source(keyFor(USER_B)));
    expect(foreign.res.status).toBe(400);
  });
});

// ── Fake D1 self-check ─────────────────────────────────────────────────────
// If the doubles themselves were wrong, every assertion above could pass for
// the wrong reason. These two pin the harness.

describe('test harness sanity', () => {
  it('the fake D1 throws on an unrouted query', async () => {
    const d1 = new FakeD1({ routes: [] });
    expect(() => d1.exec('SELECT * FROM nowhere', [])).toThrow(/no route/i);
  });

  it('pendingRow defaults describe an unconsumed live grant', () => {
    const row = pendingRow();
    expect(row.consumed).toBe(0);
    expect(Number(row.expires_at)).toBeGreaterThan(Math.floor(Date.now() / 1000));
  });
});

describe('filename length', () => {
  it('caps the stem at 200 characters, without a trailing dot', () => {
    expect(sanitizeStem('a'.repeat(5000) + '.zmbc')).toBe('a'.repeat(200));
    expect(sanitizeStem('a'.repeat(199) + '.b.zmbc')).toBe('a'.repeat(199));
  });
});
