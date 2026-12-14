// Test doubles for the Cloudflare bindings the Worker talks to.
//
// Nothing here reaches the network. D1 is a tiny SQL router over
// pre-programmed rows (every statement the handler issues must be routed —
// an unmatched query THROWS, because a silent `null` would make an assertion
// like "this returns 403" pass for the wrong reason), and R2 is a Map of
// byte arrays. The `.zmbc` builder emits a real container so the container parser
// under test is genuinely exercised rather than stubbed.

import type { Env } from '../utils';

// ── CRC-32C oracle ─────────────────────────────────────────────────────────
//
// Deliberately a BITWISE implementation while `upload_complete.ts` uses a
// table-driven one: two independent encodings of the same spec that must
// agree. `crc32c_check_value` below pins the implementation to the published
// Castagnoli check value, so a broken oracle cannot make every CRC assertion
// in the suite vacuously true.

export function crc32c(bytes: Uint8Array): number {
  let crc = 0xffffffff;
  for (let i = 0; i < bytes.length; i++) {
    crc ^= bytes[i];
    for (let bit = 0; bit < 8; bit++) {
      crc = (crc >>> 1) ^ (0x82f63b78 & -(crc & 1));
    }
  }
  return (crc ^ 0xffffffff) >>> 0;
}

/** CRC-32C("123456789") === 0xE3069283 (RFC 3720 / iSCSI check value). */
export const crc32c_check_value = crc32c(new TextEncoder().encode('123456789'));

// ── .zmbc container builder ────────────────────────────────────────────────

export interface ZmbcSpec {
  version?: number;
  width?: number;
  height?: number;
  pixelFormat?: number;
  compression?: number;
  audioCodec?: number;
  framerateNum?: number;
  framerateDen?: number;
  frameCount?: number;
  flags?: number;
  par?: number;
  /** GOP count written into the header (u24 at 0x1D) AND the ZIDX count. */
  gopCount?: number;
  /** Frames per ZIDX entry (u8) — only used for realism. */
  framesPerGop?: number;
  /** Flip the header chunk's CRC so the container integrity check must reject it. */
  corruptHeaderCrc?: boolean;
  /** Flip the ZIDX chunk's CRC. */
  corruptZidxCrc?: boolean;
  /** Declare a ZIDX entry count that disagrees with the header's. */
  zidxEntryCountOverride?: number;
  /** Bytes of GOP payload appended after the index. */
  gopBytes?: Uint8Array;
  /** Per-entry keyframe block sizes written into ZIDX (default 64 each). */
  entrySizes?: number[];
}

const te = new TextEncoder();

function u16(v: number): Uint8Array {
  const b = new Uint8Array(2);
  new DataView(b.buffer).setUint16(0, v, true);
  return b;
}
function u32(v: number): Uint8Array {
  const b = new Uint8Array(4);
  new DataView(b.buffer).setUint32(0, v >>> 0, true);
  return b;
}
function concat(parts: Uint8Array[]): Uint8Array {
  const total = parts.reduce((n, p) => n + p.length, 0);
  const out = new Uint8Array(total);
  let off = 0;
  for (const p of parts) {
    out.set(p, off);
    off += p.length;
  }
  return out;
}

/** `[name(4)][length u32 LE][crc32c u32 LE][content]` (docs/FORMAT.md). */
function chunk(name: string, content: Uint8Array, corruptCrc = false): Uint8Array {
  const crc = corruptCrc ? (crc32c(content) ^ 0xffffffff) >>> 0 : crc32c(content);
  return concat([te.encode(name), u32(content.length), u32(crc), content]);
}

/**
 * Build a container the container parser accepts: a 32-byte "ZMBC" header chunk
 * followed by an at-start "ZIDX" index chunk (u32 count + 5-byte entries,
 * no sentinel), then GOP payload.
 */
export function buildZmbc(spec: ZmbcSpec = {}): Uint8Array {
  const {
    version = 1,
    width = 320,
    height = 200,
    pixelFormat = 3,
    compression = 1,
    audioCodec = 0,
    framerateNum = 50,
    framerateDen = 1,
    frameCount = 300,
    flags = 0,
    par = 1,
    gopCount = 3,
    framesPerGop = 100,
    corruptHeaderCrc = false,
    corruptZidxCrc = false,
    zidxEntryCountOverride,
  } = spec;

  const header = new Uint8Array(32);
  const dv = new DataView(header.buffer);
  dv.setUint16(0x00, version, true);
  dv.setUint16(0x02, width, true);
  dv.setUint16(0x04, height, true);
  header[0x06] = pixelFormat;
  header[0x07] = compression;
  header[0x08] = audioCodec;
  header[0x09] = 1; // channels
  header[0x0a] = 16; // bits per sample
  dv.setUint32(0x0b, 48000, true); // audio sample rate
  dv.setUint32(0x0f, framerateNum, true);
  dv.setUint32(0x13, framerateDen, true);
  dv.setUint32(0x17, frameCount, true);
  header[0x1b] = flags;
  header[0x1c] = par;
  // gop count is a u24 at 0x1D
  header[0x1d] = gopCount & 0xff;
  header[0x1e] = (gopCount >>> 8) & 0xff;
  header[0x1f] = (gopCount >>> 16) & 0xff;

  const entryCount = zidxEntryCountOverride ?? gopCount;
  const entryBytes: Uint8Array[] = [u32(entryCount)];
  const KEYFRAME_BYTES = 64;
  for (let i = 0; i < entryCount; i++) {
    entryBytes.push(u32(spec.entrySizes?.[i] ?? KEYFRAME_BYTES));
    entryBytes.push(new Uint8Array([framesPerGop & 0xff]));
  }
  const zidxContent = concat(entryBytes);

  const gops =
    spec.gopBytes ?? new Uint8Array(entryCount * KEYFRAME_BYTES).fill(0x5a);

  return concat([
    chunk('ZMBC', header, corruptHeaderCrc),
    chunk('ZIDX', zidxContent, corruptZidxCrc),
    gops,
  ]);
}

// ── Matroska (`.mkv`) builder ──────────────────────────────────────────────
//
// A minimal EBML writer, so the AV1 accept/reject table needs no binary
// fixtures and no ffmpeg. `testdata/av1/*.mkv` (real ffmpeg output, also read
// by the Rust suite) covers the other direction: the parser must accept a
// file a real muxer wrote, not only one this builder wrote.

export interface MkvSpec {
  docType?: string;
  /** `V_AV1`, `V_MPEG4/ISO/AVC`, … */
  videoCodec?: string;
  audioCodec?: string;
  width?: number;
  height?: number;
  channels?: number;
  sampleRateHz?: number;
  timestampScale?: number;
  /** `Info > Duration` in ticks; `null` omits the element. */
  durationTicks?: number | null;
  /** Declare a Segment size other than the real payload length. */
  segmentSizeOverride?: number;
  /** Write `Tracks` after `Cluster` (a malformed stream). */
  clusterBeforeTracks?: boolean;
  /** Extra `TrackEntry` codec IDs (e.g. a subtitle track). */
  extraTracks?: { trackType: number; codecId: string }[];
  /** Omit the video track entirely. */
  noVideo?: boolean;
  /** Omit the audio track entirely. */
  noAudio?: boolean;
  /** PixelWidth/PixelHeight as written (0 = a geometry-free video track). */
  widthOverride?: number;
  heightOverride?: number;
}

/** EBML size prefix (1–8 bytes, marker bit included). */
function vintSize(n: number): Uint8Array {
  for (let len = 1; len <= 8; len++) {
    const bits = 7 * len;
    if (n < 2 ** bits) {
      const value = BigInt(n) | (1n << BigInt(bits));
      const out = new Uint8Array(len);
      for (let i = len - 1; i >= 0; i--) {
        out[i] = Number(value >> BigInt(8 * (len - 1 - i))) & 0xff;
      }
      return out;
    }
  }
  throw new Error(`size ${n} does not fit an EBML vint`);
}

function bigEndian(value: number, bytes: number): Uint8Array {
  const out = new Uint8Array(bytes);
  for (let i = bytes - 1; i >= 0; i--) {
    out[i] = value % 256;
    value = Math.floor(value / 256);
  }
  return out;
}

function mkvElem(id: number[], payload: Uint8Array): Uint8Array {
  return concat([new Uint8Array(id), vintSize(payload.length), payload]);
}

const idBytes = (id: number): number[] => {
  const out: number[] = [];
  for (let shift = 24; shift >= 0; shift -= 8) {
    const b = (id >>> shift) & 0xff;
    if (out.length || b) out.push(b);
  }
  return out.length ? out : [0];
};

const mkvUint = (id: number, value: number, bytes = 4) => mkvElem(idBytes(id), bigEndian(value, bytes));
const mkvStr = (id: number, value: string) => mkvElem(idBytes(id), te.encode(value));
function mkvFloat(id: number, value: number): Uint8Array {
  const buf = new Uint8Array(8);
  new DataView(buf.buffer).setFloat64(0, value, false);
  return mkvElem(idBytes(id), buf);
}

/**
 * Build a Matroska file the checker should accept, unless a spec field asks
 * for one specific defect. Mirrors the Rust `Fixture` builder in
 * `crates/zmbc-inspect/src/container.rs`.
 */
export function buildMkv(spec: MkvSpec = {}): Uint8Array {
  const {
    docType = 'matroska',
    videoCodec = 'V_AV1',
    audioCodec = 'A_OPUS',
    width = 320,
    height = 240,
    channels = 2,
    sampleRateHz = 48000,
    timestampScale = 1_000_000,
    durationTicks = 1000,
    segmentSizeOverride,
    clusterBeforeTracks = false,
    extraTracks = [],
    noVideo = false,
    noAudio = false,
    widthOverride,
    heightOverride,
  } = spec;

  const header = mkvElem(idBytes(0x1a45dfa3), concat([
    mkvUint(0x4286, 1, 1), // EBMLVersion
    mkvUint(0x42f7, 1, 1), // EBMLReadVersion
    mkvStr(0x4282, docType), // DocType
    mkvUint(0x4287, 4, 1), // DocTypeVersion
    mkvUint(0x4285, 2, 1), // DocTypeReadVersion
  ]));

  const infoPayload: Uint8Array[] = [mkvUint(0x2ad7b1, timestampScale, 4)];
  if (durationTicks !== null) infoPayload.push(mkvFloat(0x4489, durationTicks));
  const info = mkvElem(idBytes(0x1549a966), concat(infoPayload));

  const trackEntries: Uint8Array[] = [];
  if (!noVideo) {
    trackEntries.push(mkvElem(idBytes(0xae), concat([
      mkvUint(0x83, 1, 1), // TrackType: video
      mkvStr(0x86, videoCodec),
      mkvElem(idBytes(0xe0), concat([
        mkvUint(0xb0, widthOverride ?? width),
        mkvUint(0xba, heightOverride ?? height),
      ])),
    ])));
  }
  if (!noAudio) {
    trackEntries.push(mkvElem(idBytes(0xae), concat([
      mkvUint(0x83, 2, 1), // TrackType: audio
      mkvStr(0x86, audioCodec),
      mkvElem(idBytes(0xe1), concat([
        mkvFloat(0xb5, sampleRateHz),
        mkvUint(0x9f, channels, 1),
      ])),
    ])));
  }
  for (const extra of extraTracks) {
    trackEntries.push(mkvElem(idBytes(0xae), concat([
      mkvUint(0x83, extra.trackType, 1),
      mkvStr(0x86, extra.codecId),
    ])));
  }
  const tracks = mkvElem(idBytes(0x1654ae6b), concat(trackEntries));
  const cluster = mkvElem(idBytes(0x1f43b675), new Uint8Array([0, 0, 0, 0]));

  const children = clusterBeforeTracks
    ? concat([info, cluster, tracks])
    : concat([info, tracks, cluster]);

  const declaredSize = segmentSizeOverride ?? children.length;
  const segment = concat([
    new Uint8Array(idBytes(0x18538067)),
    vintSize(declaredSize),
    children,
  ]);

  return concat([header, segment]);
}

// ── Fake D1 ────────────────────────────────────────────────────────────────

export type Row = Record<string, unknown>;

export interface ExecutedStatement {
  sql: string;
  params: unknown[];
}

export interface D1Route {
  /** Matched against the whitespace-collapsed SQL. */
  match: RegExp;
  /** Result rows. A function receives the bound params. */
  rows?: Row[] | ((params: unknown[]) => Row[]);
}

export interface FakeD1Options {
  routes: D1Route[];
  /** When the batch runs, throw — exercises the "catalog write failed" path. */
  failBatch?: boolean;
  /** Allow unmatched queries to return no rows instead of throwing. */
  lenient?: boolean;
}

export function normaliseSql(sql: string): string {
  return sql.replace(/\s+/g, ' ').trim();
}

/** Statement handle returned by `prepare().bind()`. */
class FakeStatement {
  constructor(
    private readonly d1: FakeD1,
    readonly sql: string,
    readonly params: unknown[] = []
  ) {}

  bind(...params: unknown[]): FakeStatement {
    return new FakeStatement(this.d1, this.sql, params);
  }

  async first<T = Row>(): Promise<T | null> {
    const rows = this.d1.exec(this.sql, this.params);
    return (rows[0] as T | undefined) ?? null;
  }

  async all<T = Row>(): Promise<{ results: T[] }> {
    return { results: this.d1.exec(this.sql, this.params) as T[] };
  }

  async run(): Promise<unknown> {
    this.d1.exec(this.sql, this.params);
    return { success: true };
  }

  /** Only used to satisfy `batch()`'s parameter type. */
  get __statement(): true {
    return true;
  }
}

/** Plumbing every authenticated route now issues; a test's own routes win.
 *  - authenticate(): the caller is a live, non-admin user at token version 0.
 *  - register/login limiters: well under quota. */
export const IMPLICIT_ROUTES: D1Route[] = [
  { match: /^SELECT admin, token_version FROM users WHERE user_id = \?1$/, rows: [{ admin: 0, token_version: 0 }] },
  { match: /INSERT INTO rate_limits .*'register'/, rows: [{ count: 1 }] },
  { match: /SELECT action, count FROM rate_limits/, rows: [] },
  { match: /SELECT object_key FROM catalog WHERE owner_id = \?1 AND etag = \?2/, rows: [] },
  { match: /INSERT INTO rate_limits .*login_fail|VALUES \(\?1, \?2, \?3, 1\)/, rows: [] },
];

export class FakeD1 {
  /** Every statement executed outside a batch, in order. */
  readonly executed: ExecutedStatement[] = [];
  /** Each `batch()` call as a list of its statements. */
  readonly batches: ExecutedStatement[][] = [];
  readonly unmatched: ExecutedStatement[] = [];

  constructor(private readonly opts: FakeD1Options) {}

  prepare(sql: string): FakeStatement {
    return new FakeStatement(this, normaliseSql(sql));
  }

  async batch(statements: FakeStatement[]): Promise<unknown[]> {
    const list = statements.map((s) => ({ sql: normaliseSql(s.sql), params: s.params }));
    this.batches.push(list);
    if (this.opts.failBatch) {
      throw new Error('simulated D1 batch failure');
    }
    for (const s of list) this.exec(s.sql, s.params);
    return list.map(() => ({ success: true }));
  }

  /** Route a statement to its programmed rows. Throws when unmatched. */
  exec(sql: string, params: unknown[]): Row[] {
    const normalised = normaliseSql(sql);
    const route =
      this.opts.routes.find((r) => r.match.test(normalised)) ??
      IMPLICIT_ROUTES.find((r) => r.match.test(normalised));
    if (!route) {
      this.unmatched.push({ sql: normalised, params });
      if (!this.opts.lenient) {
        throw new Error(
          `FakeD1: no route for query:\n  ${normalised}\n  params: ${JSON.stringify(params)}`
        );
      }
      return [];
    }
    const rows = typeof route.rows === 'function' ? route.rows(params) : (route.rows ?? []);
    if (!this.opts.lenient) {
      this.executed.push({ sql: normalised, params });
    }
    return rows;
  }
}

// ── Fake R2 ────────────────────────────────────────────────────────────────

export interface StoredObject {
  body: Uint8Array;
  etag?: string;
}

export class FakeR2 {
  readonly objects = new Map<string, StoredObject>();
  /** Keys passed to `get()`, in order — lets a test assert a read never happened. */
  readonly reads: string[] = [];

  /** Sync so test setup can seed objects; the Worker awaits it like R2's. */
  put(
    key: string,
    body: Uint8Array | ArrayBuffer | ReadableStream,
    etagOrOpts: string | object = 'etag-1'
  ): { httpEtag: string } | Promise<{ httpEtag: string }> {
    const etag = typeof etagOrOpts === 'string' ? etagOrOpts : `etag-copy-${key}`;
    // A streamed body (a request passed straight through) is read before it is stored.
    if (body instanceof ReadableStream) {
      return new Response(body).arrayBuffer().then((buf) => this.put(key, buf, etagOrOpts) as { httpEtag: string });
    }
    this.objects.set(key, { body: body instanceof Uint8Array ? body : new Uint8Array(body), etag });
    return { httpEtag: etag };
  }

  async get(
    key: string,
    opts?: { range?: { offset?: number; length?: number }; onlyIf?: { etagMatches?: string } }
  ): Promise<unknown> {
    this.reads.push(key);
    const stored = this.objects.get(key);
    if (!stored) return null;
    const etag = stored.etag ?? 'etag-1';
    // Like R2: a failed precondition returns the metadata without a body.
    if (opts?.onlyIf?.etagMatches !== undefined && opts.onlyIf.etagMatches !== etag) {
      return { size: stored.body.byteLength, etag, httpEtag: etag };
    }
    // Like R2: a ranged get returns the slice but reports the full size.
    const start = opts?.range?.offset ?? 0;
    const end = opts?.range?.length !== undefined ? start + opts.range.length : undefined;
    const copy = stored.body.slice(start, end);
    return {
      size: stored.body.byteLength,
      etag,
      httpEtag: etag,
      body: new Response(copy).body,
      arrayBuffer: async () => copy.buffer.slice(copy.byteOffset, copy.byteOffset + copy.byteLength),
    };
  }

  /** Metadata only, like R2's head(): no body, and no entry in `reads`. */
  async head(key: string): Promise<unknown> {
    const stored = this.objects.get(key);
    if (!stored) return null;
    const etag = stored.etag ?? 'etag-1';
    return {
      key,
      size: stored.body.byteLength,
      etag,
      httpEtag: etag,
      httpMetadata: { contentType: 'application/octet-stream' },
      customMetadata: {},
    };
  }

  async delete(key: string): Promise<void> {
    this.objects.delete(key);
  }

  /** Prefix listing, like R2's `list()`: ascending keys, page-limited, with an
   *  opaque cursor for the next page. */
  async list(
    opts: { prefix?: string; cursor?: string; limit?: number } = {}
  ): Promise<{ objects: { key: string; size: number; etag: string }[]; truncated: boolean; cursor?: string }> {
    const all = [...this.objects.keys()]
      .filter((k) => !opts.prefix || k.startsWith(opts.prefix))
      .sort();
    const start = opts.cursor ? Number(opts.cursor) : 0;
    const limit = opts.limit ?? 1000;
    const page = all.slice(start, start + limit);
    const next = start + page.length;
    return {
      objects: page.map((key) => {
        const stored = this.objects.get(key)!;
        return { key, size: stored.body.byteLength, etag: stored.etag ?? 'etag-1' };
      }),
      truncated: next < all.length,
      cursor: next < all.length ? String(next) : undefined,
    };
  }
}

// ── Env ────────────────────────────────────────────────────────────────────

/** Must be ≥ 32 chars — `getJWTSecret` fails closed below that. */
export const TEST_JWT_SECRET = 'test-secret-must-be-at-least-32-characters-long';

export const TEST_ORIGIN = 'https://lowres.stream';

export interface TestEnvOptions {
  d1: FakeD1;
  bucket?: FakeR2;
  /** Fixed so presigned URLs and grant expiry are reproducible. */
  nowMs?: number;
  /** Omit to exercise the "R2 credentials not configured" fail-closed path. */
  r2Credentials?: { accessKeyId: string; secretAccessKey: string } | null;
  environment?: string;
}

/**
 * A D1 binding over a real `node:sqlite` database.
 *
 * For the few things a SQL router cannot prove — a view's WHERE clause, a
 * UNIQUE constraint, a cascade, a trigger — run `docs/schema.sql` into an
 * in-memory SQLite and hand this wrapper to `makeEnv`. It implements exactly
 * the surface the handlers use: `prepare().bind().first()/all()/run()` and
 * `batch()`.
 */
export function sqliteD1(db: any): FakeD1 {
  const tick = () => new Promise((r) => setTimeout(r, 0));
  const stmt = (q: string, params: unknown[] = []): any => ({
    bind: (...p: unknown[]) => stmt(q, p),
    first: async () => ((await tick()), db.prepare(q).get(...params) ?? null),
    all: async () => ((await tick()), { results: db.prepare(q).all(...params) }),
    run: async () => {
      await tick();
      if (/^\s*SELECT/i.test(q)) return { success: true, results: db.prepare(q).all(...params) };
      return { success: true, results: [], meta: { changes: Number(db.prepare(q).run(...params).changes) } };
    },
  });
  return {
    prepare: (q: string) => stmt(q),
    batch: async (ss: any[]) => Promise.all(ss.map((x) => x.run())),
  } as unknown as FakeD1;
}

export function makeEnv(opts: TestEnvOptions): Env {
  const creds =
    opts.r2Credentials === undefined
      ? { accessKeyId: 'AKIATEST', secretAccessKey: 'testsecret' }
      : opts.r2Credentials;
  return {
    ZMBC_BUCKET: opts.bucket as unknown as Env['ZMBC_BUCKET'],
    ZMBC_D1: opts.d1 as unknown as Env['ZMBC_D1'],
    JWT_SECRET: TEST_JWT_SECRET,
    R2_ACCESS_KEY_ID: creds?.accessKeyId ?? '',
    R2_SECRET_ACCESS_KEY: creds?.secretAccessKey ?? '',
    R2_REGION: 'auto',
    R2_ENDPOINT: 'https://zmbc-media.r2.cloudflarestorage.com',
    R2_PREFIX: 'lowres-stream/',
    R2_BUCKET_NAME: 'zmbc-media',
    // Always present so the dev fixed-window fallback in ratelimit.ts (whose
    // counter is module-scope and would leak between tests) is never used.
    RATE_LIMITER: { limit: async () => ({ success: true }) },
    LOGIN_LIMITER: { limit: async () => ({ success: true }) },
    UPLOAD_LIMITER: { limit: async () => ({ success: true }) },
    REGISTER_LIMITER: { limit: async () => ({ success: true }) },
    DEV_ORIGIN: 'http://localhost:5173',
    ALLOWED_ORIGINS: TEST_ORIGIN,
    ENVIRONMENT: opts.environment,
  } as unknown as Env;
}

// ── Request builders ───────────────────────────────────────────────────────

export const USER_A = 'user-alice';
export const USER_B = 'user-bob';

export interface AuthedRequestOptions {
  token?: string | null;
  origin?: string | null;
  body?: unknown;
  url?: string;
  referer?: string | null;
}

export function jsonRequest(path: string, opts: AuthedRequestOptions = {}): Request {
  const headers = new Headers({ 'Content-Type': 'application/json' });
  if (opts.token !== null) {
    headers.set('Authorization', `Bearer ${opts.token ?? 'unsigned'}`);
  }
  if (opts.origin) headers.set('Origin', opts.origin);
  if (opts.referer) headers.set('Referer', opts.referer);
  return new Request(`https://lowres.stream${path}`, {
    method: 'POST',
    headers,
    body: JSON.stringify(opts.body ?? {}),
  });
}

/** The per-user key namespace presign issues and upload-complete demands. */
export function keyFor(
  userId: string,
  stem = 'clip',
  hash = 'a1b2c3',
  extension: '.zmbc' | '.mkv' = '.zmbc'
): string {
  return `lowres-stream/u/${userId}/${hash}-${stem}${extension}`;
}

/** A row as `pending_uploads` stores it. */
export function pendingRow(over: Partial<Row> = {}): Row {
  return {
    user_id: USER_A,
    created_at: Math.floor(Date.now() / 1000) - 10,
    expires_at: Math.floor(Date.now() / 1000) + 300,
    consumed: 0,
    ...over,
  };
}

/** SQL the upload handler issues, for routing. */
export const SQL = {
  tombstoneCheck: /SELECT 1 FROM moderation_tombstones WHERE object_key = \?1/,
  pendingByKey: /SELECT user_id, expires_at, consumed FROM pending_uploads WHERE key = \?1/,
  pendingGrantForThumbgrid:
    /SELECT 1 FROM pending_uploads WHERE key = \?1 AND user_id = \?2 AND expires_at > \?3/,
  pendingInsert: /INSERT INTO pending_uploads/,
  keyTaken: /SELECT 1 FROM pending_uploads WHERE key = \?1 UNION ALL SELECT 1 FROM catalog/,
  pendingConsume: /UPDATE pending_uploads SET consumed = 1 WHERE key = \?1/,
  catalogOwner: /SELECT owner_id FROM catalog WHERE object_key = \?1/,
  /** The video a `replace_id` names, with the fields a replacement inherits. */
  catalogMetaById:
    /SELECT c\.object_key, c\.owner_id, c\.short_id, m\.uploader, m\.visibility/,
  catalogDuplicate: /SELECT object_key FROM catalog WHERE owner_id = \?1 AND etag = \?2/,
  catalogInsert: /INSERT INTO catalog /,
  catalogMetaInsert: /INSERT INTO catalog_meta/,
  catalogDelete: /DELETE FROM catalog WHERE object_key = \?1/,
  catalogMetaDelete: /DELETE FROM catalog_meta WHERE object_key = \?1/,
  shortIdCheck: /SELECT 1 FROM catalog WHERE short_id = \?1/,
  hourlyQuota: /INSERT INTO rate_limits .*'upload',/,
  dailyQuota: /INSERT INTO rate_limits .*'upload_daily',/,
  /** The read-only pre-flight (`checkUploadQuota`) — a SELECT, no upsert. */
  uploadQuotaRead: /SELECT action, count, window_start FROM rate_limits/,
} as const;

/** Rate-limit rows the presign path needs (both quotas report a low count). */
export const QUOTA_ROUTES: D1Route[] = [
  { match: SQL.dailyQuota, rows: [{ count: 1 }] },
  { match: SQL.hourlyQuota, rows: [{ count: 1 }] },
];
