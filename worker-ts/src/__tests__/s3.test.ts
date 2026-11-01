// The dev-stack object store: local development keeps videos in the S3 bucket
// (RustFS) the rest of the stack uses, not in a Worker-local simulation. These
// cover the S3 binding surface the Worker relies on — reads with Range and
// If-Match, server-side copies, deletes, listing — plus the SigV4 request it
// signs.

import { afterEach, describe, expect, it, vi } from 'vitest';
import { S3ObjectStore, copyObject, devS3, objectStore, publishCopy } from '../s3';
import { FakeR2, makeEnv } from './helpers';

const ENDPOINT = 'http://localhost:9000';
const BUCKET = 'lowres-media-dev';

function devEnv(overrides: Record<string, unknown> = {}) {
  return {
    ...makeEnv({ d1: undefined as never, bucket: undefined, environment: 'development' }),
    ENVIRONMENT: 'development',
    R2_ENDPOINT: ENDPOINT,
    R2_BUCKET_NAME: BUCKET,
    R2_ACCESS_KEY_ID: 'rustfsadmin',
    R2_SECRET_ACCESS_KEY: 'rustfsadmin',
    R2_REGION: 'auto',
    ...overrides,
  } as Parameters<typeof objectStore>[0];
}

function store(): S3ObjectStore {
  const cfg = devS3(devEnv());
  if (!cfg) throw new Error('dev S3 not configured');
  return new S3ObjectStore(cfg);
}

interface Call {
  url: string;
  method: string;
  headers: Headers;
}

/** Stub `fetch` with one canned response, recording the request. */
function stubFetch(status: number, headers: Record<string, string> = {}, body = '') {
  const calls: Call[] = [];
  vi.stubGlobal('fetch', async (url: string, init: RequestInit = {}) => {
    calls.push({
      url: String(url),
      method: init.method || 'GET',
      headers: new Headers(init.headers as HeadersInit),
    });
    return new Response(body || null, { status, headers });
  });
  return calls;
}

afterEach(() => {
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

describe('which store the Worker uses', () => {
  it('is the R2 binding in production', () => {
    const bucket = new FakeR2();
    const env = makeEnv({ d1: undefined as never, bucket });
    expect(objectStore(env)).toBe(env.ZMBC_BUCKET);
    expect(devS3(env)).toBeNull();
  });

  it('is the dev stack S3 bucket in development', () => {
    const env = devEnv();
    expect(devS3(env)).toMatchObject({ endpoint: ENDPOINT, bucket: BUCKET });
    expect(objectStore(env)).toBeInstanceOf(S3ObjectStore);
  });

  it('reaches its own requests at the Worker-internal endpoint when one is set', async () => {
    // The dev stack's browser may know the server by a name this host cannot
    // resolve (`zen.local` here): the presigned URL must name that host, but
    // the Worker's own reads must not — they used to die with
    // `getaddrinfo(): DNS lookup failed` and fail upload-complete with a 500.
    const cfg = devS3(
      devEnv({ R2_ENDPOINT: 'http://zen.local:9000', R2_ENDPOINT_INTERNAL: 'http://localhost:9000' }),
    );
    expect(cfg).toMatchObject({ endpoint: 'http://localhost:9000' });

    const calls = stubFetch(404);
    await new S3ObjectStore(cfg!).head('lowres-stream/a.zmbc');
    expect(new URL(calls[0].url).host).toBe('localhost:9000');
  });

  it('falls back to the binding when development has no credentials or endpoint', () => {
    const env = devEnv({ R2_SECRET_ACCESS_KEY: '' });
    expect(devS3(env)).toBeNull();
    expect(objectStore(env)).not.toBeInstanceOf(S3ObjectStore);

    const noEndpoint = devEnv({ R2_ENDPOINT: '' });
    expect(devS3(noEndpoint)).toBeNull();
  });
});

describe('SigV4 request signing', () => {
  it('signs host, content type and the unsigned payload', async () => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date('2026-10-25T09:30:00Z'));
    const calls = stubFetch(200, { etag: '"e1"', 'content-length': '3' });

    const bucket = store();
    await bucket.put('lowres-stream/u/u1/a b.mkv', new Uint8Array([1, 2, 3]), {
      httpMetadata: { contentType: 'video/x-matroska', cacheControl: 'public, max-age=60' },
      customMetadata: { Uploader: 'dev' },
    });

    const call = calls[0];
    expect(call.method).toBe('PUT');
    // Path-style, key segments encoded (the space, never the slash).
    expect(call.url).toBe(`${ENDPOINT}/${BUCKET}/lowres-stream/u/u1/a%20b.mkv`);
    expect(call.headers.get('x-amz-content-sha256')).toBe('UNSIGNED-PAYLOAD');
    expect(call.headers.get('x-amz-date')).toBe('20261025T093000Z');
    expect(call.headers.get('content-type')).toBe('video/x-matroska');
    expect(call.headers.get('cache-control')).toBe('public, max-age=60');
    expect(call.headers.get('x-amz-meta-uploader')).toBe('dev');
    const auth = call.headers.get('authorization') || '';
    expect(auth).toMatch(/^AWS4-HMAC-SHA256 Credential=rustfsadmin\/20261025\/auto\/s3\/aws4_request, /);
    expect(auth).toContain(
      'SignedHeaders=cache-control;content-type;host;x-amz-content-sha256;x-amz-date;x-amz-meta-uploader'
    );
    expect(auth).toMatch(/Signature=[0-9a-f]{64}$/);
    // The runtime sends Host itself; signing it must not mean setting it.
    expect(call.headers.get('host')).toBeNull();
  });

  it('is deterministic for one request at one time', async () => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date('2026-10-25T09:30:00Z'));
    const sign = async () => {
      const calls = stubFetch(204);
      await store().delete('lowres-stream/u/u1/x.zmbc');
      vi.unstubAllGlobals();
      return calls[0].headers.get('authorization');
    };
    expect(await sign()).toBe(await sign());
  });
});

describe('reads', () => {
  it('reports the object size, not the ranged chunk', async () => {
    stubFetch(206, {
      etag: '"etag-1"',
      'content-type': 'application/octet-stream',
      'cache-control': 'public, max-age=86400',
      'content-range': 'bytes 0-3/116900842',
      'content-length': '4',
    }, 'head');
    const object = await store().get('k.zmbc', { range: { offset: 0, length: 4 } });
    expect(object).not.toBeNull();
    expect(object!.size).toBe(116900842);
    expect(object!.etag).toBe('etag-1');
    expect(object!.httpEtag).toBe('"etag-1"');
    expect(object!.httpMetadata?.contentType).toBe('application/octet-stream');
    expect(new TextDecoder().decode(await object!.arrayBuffer())).toBe('head');
  });

  it('sends Range and If-Match', async () => {
    const calls = stubFetch(206, { 'content-range': 'bytes 0-0/10', 'content-length': '1' });
    await store().get('k.zmbc', { range: { offset: 0, length: 1 }, onlyIf: { etagMatches: 'e9' } });
    expect(calls[0].headers.get('range')).toBe('bytes=0-0');
    expect(calls[0].headers.get('if-match')).toBe('"e9"');
  });

  it('answers null for a missing object or a failed precondition', async () => {
    stubFetch(404);
    expect(await store().get('gone.zmbc')).toBeNull();
    stubFetch(412);
    expect(await store().get('k.zmbc', { onlyIf: { etagMatches: 'other' } })).toBeNull();
  });

  it('surfaces a real error instead of pretending the object is gone', async () => {
    stubFetch(500, {}, '<Error/>');
    await expect(store().get('k.zmbc')).rejects.toThrow(/S3 GET .* failed \(HTTP 500\)/);
  });

  it('heads metadata without reading a body', async () => {
    const calls = stubFetch(200, { etag: '"e2"', 'content-length': '26' }, 'ignored');
    const object = await store().head('lowres-stream/u/u1/x-thumbgrid.avif');
    expect(calls[0].method).toBe('HEAD');
    expect(object?.size).toBe(26);
    stubFetch(404);
    expect(await store().head('missing.avif')).toBeNull();
  });
});

describe('writes', () => {
  it('refuses a stream body (RustFS needs a Content-Length)', async () => {
    const stream = new ReadableStream();
    await expect(store().put('k', stream as unknown as Blob)).rejects.toThrow(/known length/);
  });

  it('copies server-side, preserving nothing but the metadata it is given', async () => {
    const calls = stubFetch(200, {}, '<CopyObjectResult><ETag>&quot;etag-copy&quot;</ETag></CopyObjectResult>');
    const published = await store().copy('lowres-stream/incoming/u/u1/x.zmbc', 'lowres-stream/u/u1/x.zmbc', {
      httpMetadata: { contentType: 'application/octet-stream', cacheControl: 'public, max-age=86400' },
      etagMatch: 'staged-etag',
    });
    expect(calls[0].method).toBe('PUT');
    expect(calls[0].url).toBe(`${ENDPOINT}/${BUCKET}/lowres-stream/u/u1/x.zmbc`);
    expect(calls[0].headers.get('x-amz-copy-source')).toBe(
      `/${BUCKET}/lowres-stream/incoming/u/u1/x.zmbc`
    );
    expect(calls[0].headers.get('x-amz-metadata-directive')).toBe('REPLACE');
    expect(calls[0].headers.get('x-amz-copy-source-if-match')).toBe('"staged-etag"');
    expect(calls[0].headers.get('content-type')).toBe('application/octet-stream');
    expect(published).toEqual({ httpEtag: '"etag-copy"' });
  });

  it('answers null when the copy precondition fails', async () => {
    stubFetch(412, {}, '<Error/>');
    expect(await store().copy('a', 'b', { etagMatch: 'stale' })).toBeNull();
  });

  it('deletes one key per request', async () => {
    const calls = stubFetch(204);
    await store().delete(['a.zmbc', 'b.avif']);
    expect(calls.map((c) => [c.method, c.url])).toEqual([
      ['DELETE', `${ENDPOINT}/${BUCKET}/a.zmbc`],
      ['DELETE', `${ENDPOINT}/${BUCKET}/b.avif`],
    ]);
  });
});

describe('listing', () => {
  it('reads keys, sizes, etags and the continuation token', async () => {
    const xml = `<?xml version="1.0" encoding="UTF-8"?>
      <ListBucketResult>
        <IsTruncated>true</IsTruncated>
        <NextContinuationToken>tok&amp;2</NextContinuationToken>
        <Contents><Key>lowres-stream/u/u1/a.zmbc</Key><Size>12</Size><ETag>&quot;e1&quot;</ETag>
          <LastModified>2026-10-25T09:00:00.000Z</LastModified></Contents>
        <Contents><Key>lowres-stream/u/u1/b.avif</Key><Size>34</Size><ETag>&quot;e2&quot;</ETag>
          <LastModified>2026-10-25T09:01:00.000Z</LastModified></Contents>
      </ListBucketResult>`;
    const calls = stubFetch(200, {}, xml);
    const page = await store().list({ prefix: 'lowres-stream/', limit: 2 });

    expect(calls[0].url).toBe(
      `${ENDPOINT}/${BUCKET}?list-type=2&max-keys=2&prefix=lowres-stream%2F`
    );
    expect(page.truncated).toBe(true);
    expect(page.cursor).toBe('tok&2');
    expect(page.objects.map((o) => [o.key, o.size, o.httpEtag])).toEqual([
      ['lowres-stream/u/u1/a.zmbc', 12, '"e1"'],
      ['lowres-stream/u/u1/b.avif', 34, '"e2"'],
    ]);
  });
});

describe('copyObject', () => {
  it('streams through a binding (R2 has no server-side copy)', async () => {
    const bucket = new FakeR2();
    bucket.put('staged.zmbc', new Uint8Array([7, 8, 9]), 'etag-stage');
    const copied = await copyObject(bucket as never, 'staged.zmbc', 'published.zmbc', {
      etagMatch: 'etag-stage',
      httpMetadata: { contentType: 'application/octet-stream' },
    });
    expect(copied?.httpEtag).toBe('etag-copy-published.zmbc');
    expect([...(bucket.objects.get('published.zmbc')!.body as Uint8Array)]).toEqual([7, 8, 9]);
  });

  it('is a no-op when the binding source no longer matches the etag', async () => {
    const bucket = new FakeR2();
    bucket.put('staged.zmbc', new Uint8Array([1]), 'etag-old');
    expect(
      await copyObject(bucket as never, 'staged.zmbc', 'published.zmbc', { etagMatch: 'etag-new' })
    ).toBeNull();
    expect(bucket.objects.has('published.zmbc')).toBe(false);
  });
});

describe('publishCopy', () => {
  const STAGED = 'lowres-stream/incoming/u/u1/x.zmbc';
  const FINAL = 'lowres-stream/u/u1/x.zmbc';

  /** Production: the binding is what the handler reads, the bucket's S3
   *  endpoint is what copies. */
  function prodEnv(overrides: Record<string, unknown> = {}) {
    return {
      ...devEnv(),
      ENVIRONMENT: '',
      R2_ENDPOINT: ENDPOINT,
      R2_SERVER_SIDE_COPY: undefined,
      ...overrides,
    } as Parameters<typeof objectStore>[0];
  }

  /** Stub `fetch` the way R2 answers a COPY (a result document) and a HEAD. */
  function stubCopyFetch(): Call[] {
    const calls: Call[] = [];
    vi.stubGlobal('fetch', async (url: string, init: RequestInit = {}) => {
      const method = init.method || 'GET';
      calls.push({
        url: String(url),
        method,
        headers: new Headers(init.headers as HeadersInit),
      });
      if (method === 'HEAD') {
        return new Response(null, {
          status: 200,
          headers: { etag: '"etag-new"', 'content-length': '3' },
        });
      }
      if (method === 'DELETE') return new Response(null, { status: 204 });
      return new Response(
        '<CopyObjectResult><ETag>&quot;etag-new&quot;</ETag></CopyObjectResult>',
        { status: 200 }
      );
    });
    return calls;
  }

  it('copies inside the bucket when R2_SERVER_SIDE_COPY is on', async () => {
    const calls = stubCopyFetch();
    const bucket = new FakeR2();
    bucket.put(STAGED, new Uint8Array([7, 8, 9]), 'etag-new');

    const published = await publishCopy(
      prodEnv({ R2_SERVER_SIDE_COPY: '1' }),
      bucket as never,
      STAGED,
      FINAL,
      { etagMatch: 'etag-new', httpMetadata: { contentType: 'application/octet-stream' } }
    );

    // One PUT naming the source, then a HEAD of the destination for its real
    // etag. Nothing was read or written through the binding: a gigabyte-scale
    // video never passes through the Worker.
    expect(calls.map((c) => c.method)).toEqual(['PUT', 'HEAD']);
    expect(calls[0].url).toBe(`${ENDPOINT}/${BUCKET}/${FINAL}`);
    expect(calls[0].headers.get('x-amz-copy-source')).toBe(`/${BUCKET}/${STAGED}`);
    expect(calls[0].headers.get('x-amz-metadata-directive')).toBe('REPLACE');
    expect(calls[0].headers.get('content-type')).toBe('application/octet-stream');
    // R2 implements no conditional COPY (unlike PutObject), so sending this
    // header would fail the request outright.
    expect(calls[0].headers.get('x-amz-copy-source-if-match')).toBeNull();
    expect(calls[1].url).toBe(`${ENDPOINT}/${BUCKET}/${FINAL}`);
    expect(published).toEqual({ httpEtag: '"etag-new"' });
    expect(bucket.objects.has(FINAL)).toBe(false);
  });

  it('discards the copy when a re-PUT landed while it ran', async () => {
    const calls = stubCopyFetch();
    const bucket = new FakeR2();
    // The staging object is no longer the version the handler validated.
    bucket.put(STAGED, new Uint8Array([1]), 'etag-other');

    const published = await publishCopy(
      prodEnv({ R2_SERVER_SIDE_COPY: '1' }),
      bucket as never,
      STAGED,
      FINAL,
      { etagMatch: 'etag-new' }
    );

    expect(published).toBeNull();
    expect(calls.map((c) => c.method)).toEqual(['PUT', 'DELETE']);
    expect(calls[1].url).toBe(`${ENDPOINT}/${BUCKET}/${FINAL}`);
  });

  it('streams through the binding when the deployment has not opted in', async () => {
    const calls = stubCopyFetch();
    const bucket = new FakeR2();
    bucket.put(STAGED, new Uint8Array([7, 8, 9]), 'etag-new');

    const published = await publishCopy(prodEnv(), bucket as never, STAGED, FINAL, {
      etagMatch: 'etag-new',
    });

    expect(calls).toHaveLength(0);
    expect(published?.httpEtag).toBe(`etag-copy-${FINAL}`);
    expect([...(bucket.objects.get(FINAL)!.body as Uint8Array)]).toEqual([7, 8, 9]);
  });

  it('falls back to the binding when the endpoint refuses the copy', async () => {
    const logged = vi.spyOn(console, 'error').mockImplementation(() => {});
    vi.stubGlobal(
      'fetch',
      async () =>
        new Response('<Error><Code>AccessDenied</Code></Error>', { status: 403 })
    );
    const bucket = new FakeR2();
    bucket.put(STAGED, new Uint8Array([7, 8, 9]), 'etag-new');

    const published = await publishCopy(
      prodEnv({ R2_SERVER_SIDE_COPY: '1' }),
      bucket as never,
      STAGED,
      FINAL,
      { etagMatch: 'etag-new' }
    );

    // Slow, but the upload still completes; the failure is logged.
    expect(published?.httpEtag).toBe(`etag-copy-${FINAL}`);
    expect(bucket.objects.has(FINAL)).toBe(true);
    expect(logged).toHaveBeenCalled();
  });
});
