// Object storage for the Worker.
//
// In production the bucket is an R2 binding (`env.ZMBC_BUCKET`): Cloudflare
// talks to R2 for us. A local `wrangler dev` has no such route — its R2
// binding is a private simulation nothing else in the dev stack can see — so
// local development stores objects in the S3-compatible server the stack
// already runs (RustFS, `lowres-platform/up.sh`) and speaks S3 to it here.
// Uploads, validation reads, publishing copies, admin deletes and the sweep
// then all hit the bucket catalog-sync mirrors, so a video uploaded from the
// page is in the bucket like in production.
//
// Requests are SigV4 header-signed with `UNSIGNED-PAYLOAD`: a 1 GiB video is
// never hashed (or buffered) to sign it. Every body written by the Worker is
// a server-side copy of an object already in the bucket — the browser PUTs
// its own bytes with a presigned URL (`presign.ts`) — so no request here
// needs a length-carrying stream (RustFS answers a chunked PUT `411`).

import { Env, sourceSuffix } from './utils';
import {
  amzDates,
  authorizationHeader,
  hexEncode,
  hmacSHA256,
  sha256Hex,
  signingKey,
} from './sigv4';

/** The bucket interface the Worker uses: `env.ZMBC_BUCKET` in production,
 *  {@link S3ObjectStore} in local development. */
export type ObjectStore = Env['ZMBC_BUCKET'];

export interface S3Endpoint {
  endpoint: string;
  bucket: string;
  accessKey: string;
  secretKey: string;
  region: string;
}

const UNSIGNED_PAYLOAD = 'UNSIGNED-PAYLOAD';

/** Move a video's objects under `<prefix>trash/`, preserving the relative
 *  key so a per-user upload stays in its user folder
 *  (`lowres-stream/u/<id>/x.zmbc` → `lowres-stream/trash/u/<id>/x.zmbc`). */
export function trashKey(key: string, prefix: string): string {
  const rel = key.startsWith(prefix) ? key.slice(prefix.length) : key;
  return `${prefix}trash/${rel.replace(/^\/+/, '')}`;
}

/** Move one object to its trash key. Returns false when the object is already
 *  gone (nothing to retire).
 *
 *  The copy goes through {@link publishCopy}: what gets retired is usually a
 *  whole rendition, as large as the one that replaced it, so it is copied
 *  inside the bucket wherever the deployment has its S3 endpoint instead of
 *  being streamed through the Worker (where a binding is all there is, the
 *  body is streamed and never buffered whole). */
export async function moveToTrash(
  env: Env,
  bucket: ObjectStore,
  key: string,
  dest: string
): Promise<boolean> {
  const object = await bucket.head(key);
  if (!object) return false;
  await publishCopy(env, bucket, key, dest, {
    httpMetadata: object.httpMetadata,
    customMetadata: object.customMetadata,
  });
  await bucket.delete(key);
  return true;
}

/**
 * Keys of a video's retained source captures: `<stem>-source.avi`, or one
 * object per part (`-source-1.avi` …) for an upload joined from several
 * AVIs. Empty when the uploader kept none.
 *
 * A prefix listing rather than a fixed list: the number of parts is the
 * upload's, not something a delete or a replacement can know. Works on a
 * final stem and on its staging twin.
 */
export async function listRetainedSources(bucket: ObjectStore, stem: string): Promise<string[]> {
  const keys: string[] = [];
  let cursor: string | undefined;
  do {
    const page = await bucket.list({ prefix: `${stem}-source`, cursor });
    for (const object of page.objects) {
      if (sourceSuffix(object.key, stem)) keys.push(object.key);
    }
    cursor = page.truncated ? page.cursor : undefined;
  } while (cursor);
  return keys;
}

/** The S3 endpoint local development stores objects in, or null anywhere else
 *  (production is the R2 binding; dev without credentials has no bucket).
 *
 *  `R2_ENDPOINT_INTERNAL` wins over `R2_ENDPOINT` for the requests the Worker
 *  makes itself. In the dev stack RustFS runs on this machine, so the Worker
 *  can reach it on `localhost`, while the presigned URL has to name the host
 *  the *browser* resolves (`R2_ENDPOINT`) — which may be a `.local` alias or a
 *  LAN name that this host knows nothing about. Signing both with one host
 *  made the Worker's own reads fail with `getaddrinfo(): DNS lookup failed`
 *  and upload-complete answer 500, for uploads the browser had already staged
 *  successfully. */
export function devS3(env: Env): S3Endpoint | null {
  if (env.ENVIRONMENT !== 'development') return null;
  const endpoint = (env.R2_ENDPOINT_INTERNAL || env.R2_ENDPOINT || '').replace(/\/+$/, '');
  if (!/^https?:\/\//i.test(endpoint)) return null;
  const accessKey = env.R2_ACCESS_KEY_ID || '';
  const secretKey = env.R2_SECRET_ACCESS_KEY || '';
  if (!accessKey || !secretKey) return null;
  return {
    endpoint,
    bucket: env.R2_BUCKET_NAME || 'zmbc-media',
    accessKey,
    secretKey,
    region: env.R2_REGION || 'auto',
  };
}

/** The Worker's object storage: the R2 binding, or the dev stack's S3 bucket. */
export function objectStore(env: Env): ObjectStore {
  const s3 = devS3(env);
  return s3 ? (new S3ObjectStore(s3) as unknown as ObjectStore) : env.ZMBC_BUCKET;
}

/** True when this deployment stores objects somewhere the Worker reaches over
 *  S3 rather than through a binding. */
export function usesS3Store(env: Env): boolean {
  return devS3(env) !== null;
}

/** The bucket's own S3 endpoint, from the credentials presigning already
 *  needs — the address `R2_ENDPOINT` names for the browser. Null when they
 *  are absent (a deployment that cannot presign cannot copy either). */
export function r2S3(env: Env): S3Endpoint | null {
  const endpoint = (env.R2_ENDPOINT || '').replace(/\/+$/, '');
  if (!/^https?:\/\//i.test(endpoint)) return null;
  const accessKey = env.R2_ACCESS_KEY_ID || '';
  const secretKey = env.R2_SECRET_ACCESS_KEY || '';
  if (!accessKey || !secretKey) return null;
  return {
    endpoint,
    bucket: env.R2_BUCKET_NAME || 'zmbc-media',
    accessKey,
    secretKey,
    region: env.R2_REGION || 'auto',
  };
}

/**
 * The bucket over its S3 endpoint, for the copy that publishes an upload.
 *
 * Opt-in (`R2_SERVER_SIDE_COPY = "1"`, set in wrangler.toml): an S3 client
 * speaking to the bucket from inside the Worker is a second path to the same
 * objects, so it is turned on deliberately rather than inferred from the
 * presence of credentials.
 */
export function serverSideCopyStore(env: Env): S3ObjectStore | null {
  if (env.R2_SERVER_SIDE_COPY !== '1') return null;
  const s3 = r2S3(env);
  return s3 ? new S3ObjectStore(s3) : null;
}

export interface CopyOptions {
  httpMetadata?: R2HTTPMetadata;
  customMetadata?: Record<string, string>;
  /** Only publish the object if its etag still matches (R2's
   *  `onlyIf: { etagMatches }`, S3's `x-amz-copy-source-if-match`). */
  etagMatch?: string;
}

/**
 * Copy one object to another key, replacing its HTTP metadata.
 *
 * R2 bindings have no server-side copy, so production streams the source
 * into a `put()`; the S3 store copies inside the bucket, so not one byte of a
 * video crosses the Worker. Returns null when the source is gone or no longer
 * matches `etagMatch`.
 */
export async function copyObject(
  bucket: ObjectStore,
  from: string,
  to: string,
  opts: CopyOptions = {}
): Promise<{ httpEtag: string } | null> {
  if (bucket instanceof S3ObjectStore) return bucket.copy(from, to, opts);

  const src = await bucket.get(
    from,
    opts.etagMatch ? { onlyIf: { etagMatches: opts.etagMatch } } : undefined
  );
  if (!src || !('body' in src)) return null;
  return bucket.put(to, await putBody(src), {
    httpMetadata: opts.httpMetadata,
    customMetadata: opts.customMetadata,
  });
}

/** Quotes and a weak-validator prefix off an etag, for comparison: the
 *  binding, the S3 API and the R2 dashboard disagree about both. */
function bareEtag(etag: string): string {
  return etag.replace(/^W\//, '').replace(/"/g, '');
}

/**
 * Publish the staged object `from` as `to` — the copy `upload-complete` makes
 * once it has validated and catalogued an upload.
 *
 * Through a `ZMBC_BUCKET` binding, the only copy there is streams the object
 * through the Worker, so a 1 GiB rendition passes a gigabyte through the
 * isolate (and, before the client's deadline grew, past it). With
 * `R2_SERVER_SIDE_COPY` on, the bucket's own S3 endpoint does the COPY and not
 * one video byte crosses the Worker.
 *
 * `etagMatch` still has to hold, and R2's COPY implements no
 * `x-amz-copy-source-if-match` (its compatibility matrix marks the conditional
 * copy headers unsupported, unlike PutObject's), so it is enforced by reading
 * the staging object again once the copy has run: a re-PUT that landed
 * meanwhile changed that object's etag, and the copy is deleted instead of
 * published. The same guarantee as the binding's `onlyIf` — checked after the
 * copy instead of atomically with it.
 *
 * Returns null when the source is gone or no longer matches; a failure of the
 * S3 path itself falls back to the binding, so a wrong endpoint or key costs
 * speed rather than every upload, and is logged.
 */
export async function publishCopy(
  env: Env,
  bucket: ObjectStore,
  from: string,
  to: string,
  opts: CopyOptions = {}
): Promise<{ httpEtag: string } | null> {
  const store = bucket instanceof S3ObjectStore ? null : serverSideCopyStore(env);
  if (!store) return copyObject(bucket, from, to, opts);
  try {
    // No `etagMatch` here on purpose: R2 would reject the header, and the
    // precondition is verified below instead.
    const copied = await store.copy(from, to, {
      httpMetadata: opts.httpMetadata,
      customMetadata: opts.customMetadata,
    });
    if (!copied) return null; // the source disappeared: nothing to publish
    if (opts.etagMatch) {
      const source = await bucket.head(from);
      if (!source || bareEtag(source.etag) !== bareEtag(opts.etagMatch)) {
        await store.delete(to);
        return null;
      }
    }
    // The destination's own etag, not the copy result's: it is what every
    // later read of this key will report (duplicate detection compares it).
    const published = await store.head(to);
    return published ? { httpEtag: published.httpEtag } : null;
  } catch (e) {
    console.error('[s3] server-side publish copy failed, copying through the Worker:', e);
    return copyObject(bucket, from, to, opts);
  }
}

/** An object's content as a `put()` body: streamed with its known length in
 *  the Workers runtime (no buffering of a 1 GiB upload), buffered in tests
 *  (no FixedLengthStream there). */
async function putBody(obj: R2ObjectBody): Promise<ReadableStream | ArrayBuffer> {
  return typeof FixedLengthStream !== 'undefined'
    ? obj.body.pipeThrough(new FixedLengthStream(obj.size))
    : obj.arrayBuffer();
}

/** `S3 <OP> <key> failed (HTTP n): <Code> — <Message>`, from S3's error XML.
 *  A rejected signature is silent otherwise. */
async function s3Error(op: string, key: string, res: Response): Promise<Error> {
  let detail = '';
  try {
    const xml = await res.text();
    const code = xmlText(xml, 'Code');
    const message = xmlText(xml, 'Message');
    if (code || message) detail = `: ${code}${code && message ? ' — ' : ''}${message}`;
  } catch {
    // Body already consumed or unreadable: the status alone still helps.
  }
  return new Error(`S3 ${op} ${key} failed (HTTP ${res.status})${detail}`);
}

/** `<Key>a</Key>` out of an S3 XML document, entities decoded. */
function xmlText(xml: string, tag: string): string {
  const m = new RegExp(`<${tag}>([\\s\\S]*?)</${tag}>`).exec(xml);
  if (!m) return '';
  return m[1]
    .replace(/&lt;/g, '<')
    .replace(/&gt;/g, '>')
    .replace(/&quot;/g, '"')
    .replace(/&apos;/g, "'")
    .replace(/&amp;/g, '&');
}

/** Every `<tag>…</tag>` in an S3 XML document. */
function xmlAll(xml: string, tag: string): string[] {
  const out: string[] = [];
  const re = new RegExp(`<${tag}>([\\s\\S]*?)</${tag}>`, 'g');
  let m: RegExpExecArray | null;
  while ((m = re.exec(xml))) out.push(xmlText(m[0], tag));
  return out;
}

/** `bytes 0-262143/116900842` → 116900842 (the object's full size). */
function contentRangeTotal(res: Response): number | null {
  const m = /^bytes\s+\d+-\d+\/(\d+)$/.exec((res.headers.get('content-range') || '').trim());
  return m ? Number(m[1]) : null;
}

function r2Object(key: string, res: Response, size: number): R2Object {
  const httpMetadata: R2HTTPMetadata = {};
  const contentType = res.headers.get('content-type');
  if (contentType) httpMetadata.contentType = contentType;
  const cacheControl = res.headers.get('cache-control');
  if (cacheControl) httpMetadata.cacheControl = cacheControl;
  const contentEncoding = res.headers.get('content-encoding');
  if (contentEncoding) httpMetadata.contentEncoding = contentEncoding;
  const contentDisposition = res.headers.get('content-disposition');
  if (contentDisposition) httpMetadata.contentDisposition = contentDisposition;
  const contentLanguage = res.headers.get('content-language');
  if (contentLanguage) httpMetadata.contentLanguage = contentLanguage;

  const customMetadata: Record<string, string> = {};
  res.headers.forEach((value, name) => {
    if (name.startsWith('x-amz-meta-')) customMetadata[name.slice('x-amz-meta-'.length)] = value;
  });

  const httpEtag = res.headers.get('etag') || '';
  return {
    key,
    size,
    etag: httpEtag.replace(/^W\//, '').replace(/"/g, ''),
    httpEtag,
    uploaded: new Date(res.headers.get('last-modified') || Date.now()),
    httpMetadata,
    customMetadata,
    writeHttpMetadata(headers: Headers) {
      if (httpMetadata.contentType) headers.set('Content-Type', httpMetadata.contentType);
      if (httpMetadata.cacheControl) headers.set('Cache-Control', httpMetadata.cacheControl);
    },
  } as unknown as R2Object;
}

function r2ObjectBody(key: string, res: Response, size: number): R2ObjectBody {
  const base = r2Object(key, res, size);
  return {
    ...base,
    body: res.body as ReadableStream,
    arrayBuffer: () => res.arrayBuffer(),
    text: () => res.text(),
    json: <T>() => res.json() as Promise<T>,
    blob: () => res.blob(),
  } as unknown as R2ObjectBody;
}

/** An S3 bucket over HTTP — the object store of a local dev stack. */
export class S3ObjectStore {
  constructor(private readonly cfg: S3Endpoint) {}

  /** Path-style object path: `/{bucket}/{key}`, each segment encoded. */
  private path(key: string): string {
    const encoded = key
      .split('/')
      .map((seg) => encodeURIComponent(seg))
      .join('/');
    return encoded ? `/${this.cfg.bucket}/${encoded}` : `/${this.cfg.bucket}`;
  }

  /** A SigV4 header-signed request. `host` is signed but not set: the runtime
   *  sends it, and it is the URL's host by construction. */
  private async sign(
    method: string,
    key: string,
    query: Record<string, string> = {},
    extra: Record<string, string> = {}
  ): Promise<{ url: string; headers: Headers }> {
    const path = this.path(key);
    const search = Object.keys(query)
      .sort()
      .map((k) => `${encodeURIComponent(k)}=${encodeURIComponent(query[k])}`)
      .join('&');

    const { datetime, date } = amzDates(new Date());
    const headers = new Headers(extra);
    headers.set('x-amz-content-sha256', UNSIGNED_PAYLOAD);
    headers.set('x-amz-date', datetime);

    const toSign: Record<string, string> = {
      host: new URL(this.cfg.endpoint).host,
      'x-amz-content-sha256': UNSIGNED_PAYLOAD,
      'x-amz-date': datetime,
    };
    for (const [name, value] of Object.entries(extra)) {
      // The runtime owns `content-length`; signing it would tie the signature
      // to a value we never send.
      if (name.toLowerCase() === 'content-length') continue;
      toSign[name.toLowerCase()] = value.trim();
    }
    const names = Object.keys(toSign).sort();
    const canonicalHeaders = names.map((n) => `${n}:${toSign[n]}\n`).join('');
    const canonicalRequest = [
      method,
      path,
      search,
      canonicalHeaders,
      names.join(';'),
      UNSIGNED_PAYLOAD,
    ].join('\n');

    const scope = `${date}/${this.cfg.region}/s3/aws4_request`;
    const stringToSign = [
      'AWS4-HMAC-SHA256',
      datetime,
      scope,
      await sha256Hex(canonicalRequest),
    ].join('\n');
    const signature = hexEncode(
      await hmacSHA256(await signingKey(this.cfg.secretKey, date, this.cfg.region), stringToSign)
    );
    headers.set('authorization', authorizationHeader(this.cfg.accessKey, scope, names, signature));

    return { url: `${this.cfg.endpoint}${path}${search ? `?${search}` : ''}`, headers };
  }

  async get(
    key: string,
    opts: { range?: { offset?: number; length?: number }; onlyIf?: { etagMatches?: string } } = {}
  ): Promise<R2ObjectBody | null> {
    const extra: Record<string, string> = {};
    if (opts.range) {
      const offset = opts.range.offset ?? 0;
      const end = opts.range.length === undefined ? '' : offset + opts.range.length - 1;
      extra.range = `bytes=${offset}-${end}`;
    }
    if (opts.onlyIf?.etagMatches) extra['if-match'] = `"${opts.onlyIf.etagMatches}"`;

    const { url, headers } = await this.sign('GET', key, {}, extra);
    const res = await fetch(url, { method: 'GET', headers });
    if (res.status === 404 || res.status === 412) {
      await res.body?.cancel();
      return null;
    }
    if (!res.ok) throw await s3Error('GET', key, res);
    const length = Number(res.headers.get('content-length') ?? 0);
    return r2ObjectBody(key, res, contentRangeTotal(res) ?? length);
  }

  async head(key: string): Promise<R2Object | null> {
    const { url, headers } = await this.sign('HEAD', key);
    const res = await fetch(url, { method: 'HEAD', headers });
    await res.body?.cancel();
    if (res.status === 404) return null;
    if (!res.ok) throw await s3Error('HEAD', key, res);
    return r2Object(key, res, Number(res.headers.get('content-length') ?? 0));
  }

  /** Write an object whose length is known up front. Content the Worker
   *  publishes is copied instead ({@link copy}); a stream body is refused
   *  rather than silently sent without the `Content-Length` RustFS requires. */
  async put(
    key: string,
    body: ArrayBuffer | ArrayBufferView | string | Blob,
    opts: { httpMetadata?: R2HTTPMetadata; customMetadata?: Record<string, string> } = {}
  ): Promise<{ httpEtag: string }> {
    if (typeof ReadableStream !== 'undefined' && body instanceof ReadableStream) {
      throw new Error('S3 put() needs a body of known length — use copy()');
    }
    const { url, headers } = await this.sign('PUT', key, {}, metadataHeaders(opts));
    const res = await fetch(url, { method: 'PUT', headers, body: body as BodyInit });
    if (!res.ok) throw await s3Error('PUT', key, res);
    return { httpEtag: res.headers.get('etag') || '' };
  }

  /** Server-side copy, metadata replaced. Null on a missing source or a failed
   *  `etagMatch` precondition. */
  async copy(from: string, to: string, opts: CopyOptions = {}): Promise<{ httpEtag: string } | null> {
    const extra: Record<string, string> = {
      ...metadataHeaders(opts),
      'x-amz-copy-source': this.path(from),
      'x-amz-metadata-directive': 'REPLACE',
    };
    if (opts.etagMatch) extra['x-amz-copy-source-if-match'] = `"${opts.etagMatch}"`;

    const { url, headers } = await this.sign('PUT', to, {}, extra);
    const res = await fetch(url, { method: 'PUT', headers });
    const xml = await res.text();
    if (res.status === 404 || res.status === 412) return null;
    if (!res.ok) throw await s3Error('COPY', from, res);
    return { httpEtag: xmlText(xml, 'ETag') };
  }

  async delete(keys: string | string[]): Promise<void> {
    for (const key of Array.isArray(keys) ? keys : [keys]) {
      const { url, headers } = await this.sign('DELETE', key);
      const res = await fetch(url, { method: 'DELETE', headers });
      if (!res.ok && res.status !== 404) throw await s3Error('DELETE', key, res);
      await res.body?.cancel();
    }
  }

  async list(
    opts: { prefix?: string; cursor?: string; limit?: number } = {}
  ): Promise<{ objects: R2Object[]; truncated: boolean; cursor?: string }> {
    const query: Record<string, string> = { 'list-type': '2' };
    if (opts.prefix) query.prefix = opts.prefix;
    if (opts.cursor) query['continuation-token'] = opts.cursor;
    if (opts.limit) query['max-keys'] = String(opts.limit);

    const { url, headers } = await this.sign('GET', '', query);
    const res = await fetch(url, { method: 'GET', headers });
    if (!res.ok) throw await s3Error('LIST', '', res);
    const xml = await res.text();

    const objects = xmlAll(xml, 'Contents').map((entry) => {
      const httpEtag = xmlText(entry, 'ETag');
      return {
        key: xmlText(entry, 'Key'),
        size: Number(xmlText(entry, 'Size') || 0),
        etag: httpEtag.replace(/"/g, ''),
        httpEtag,
        uploaded: new Date(xmlText(entry, 'LastModified') || Date.now()),
      } as unknown as R2Object;
    });
    const truncated = xmlText(xml, 'IsTruncated') === 'true';
    const cursor = truncated ? xmlText(xml, 'NextContinuationToken') : undefined;
    return { objects, truncated, cursor };
  }
}

/** `httpMetadata`/`customMetadata` as S3 request headers. */
function metadataHeaders(opts: {
  httpMetadata?: R2HTTPMetadata;
  customMetadata?: Record<string, string>;
}): Record<string, string> {
  const out: Record<string, string> = {};
  const meta = opts.httpMetadata;
  if (meta?.contentType) out['content-type'] = meta.contentType;
  if (meta?.cacheControl) out['cache-control'] = meta.cacheControl;
  if (meta?.contentEncoding) out['content-encoding'] = meta.contentEncoding;
  if (meta?.contentDisposition) out['content-disposition'] = meta.contentDisposition;
  if (meta?.contentLanguage) out['content-language'] = meta.contentLanguage;
  for (const [name, value] of Object.entries(opts.customMetadata ?? {})) {
    out[`x-amz-meta-${name.toLowerCase()}`] = value;
  }
  return out;
}
