// GET /api/catalog — public catalog list.
//
// Returns catalog entries from the `catalog_public` view.
// Query params:
// - `all` — "1": the whole listing (up to ALL_CAP rows) in ONE request with
//   no COUNT; `limit`/`offset` are ignored and `total` = entries.length
// - `limit` (default 50, max 200)
// - `offset` (default 0)
// - `id` — exact stable video id (`#/watch?id=`); public only, like listings
// - `q` — search query (title, description, tags, groups, platforms, object_key)
// - `key` — exact object_key match (use this, not `q`, to look up one video);
//   the one shape that also answers with a private video, and only to its
//   uploader or an admin (a request with a session reads `catalog_owner`)
// - `tag` — exact tag match
// - `platform` — exact platform match
// - `status` — comma-separated statuses (default: done,validated,thumbnailed,processing)
// - `featured` — "true" to filter featured only
// - (visibility is not a parameter: public only; unlisted only with `key`)

import { Env, jsonResponse, getClientIP, checkCatalogRateLimit } from './utils';
import { authenticate, isAdminSession } from './auth';

const DEFAULT_LIMIT = 50;
const MAX_LIMIT = 200;
// `?all=1` row cap. A full response (entries.length === ALL_CAP) means
// there may be more: the client pages the rest with limit/offset.
const ALL_CAP = 5000;
// D1 caps LIKE/GLOB patterns at 50 bytes ("pattern too complex" past that).
const MAX_LIKE_PATTERN_BYTES = 50;

interface CatalogQuery {
  limit?: string;
  offset?: string;
  all?: string;
  id?: string;
  q?: string;
  key?: string;
  tag?: string;
  platform?: string;
  status?: string;
  featured?: string;
  visibility?: string;
}

interface CatalogEntry {
  object_key: string;
  status: string;
  size: number;
  etag?: string;
  last_modified?: string;
  first_seen?: string;
  removed_at?: string;
  frame_count?: number;
  gop_count?: number;
  moderated: boolean;
  catalog_version: number;
  media_type?: string;
  id?: string;
  title: string;
  description?: string;
  notes?: string;
  tags?: string[];
  group_name?: string;
  groups?: string[];
  pouet_id?: number;
  platform?: string;
  platforms?: string[];
  type?: string;
  release_date?: string;
  release_party?: string;
  compo?: string;
  ranked?: number;
  rank_status?: string;
  popularity?: number;
  featured: boolean;
  visibility: string;
  uploader?: string;
  thumbnail_gop?: number;
  thumbnail_keyframe?: number;
  thumbnail?: string;
}

interface CatalogResponse {
  entries: CatalogEntry[];
  total: number;
  limit: number;
  offset: number;
  catalog_version: number;
}

function parseJSONArray(s: string | null): string[] | undefined {
  if (!s || s === '') return undefined;
  try {
    return JSON.parse(s);
  } catch {
    return undefined;
  }
}

function parseOptionalNumber(s: string | null): number | undefined {
  if (!s || s === '') return undefined;
  const n = Number(s);
  return isNaN(n) ? undefined : n;
}

/** Edge cache for the public catalog: the response never depends
 *  on the caller — the body is the same for everyone, and a hit costs no D1
 *  read and no rate-limit token. The one caller-dependent decision is the
 *  admin exemption from that limiter, which is why it is checked after the
 *  cache lookup and never changes the cached bytes. Edits show up within CACHE_SECS at the
 *  edge plus CACHE_SECS in the browser. Absent outside the Workers runtime. */
const CACHE_SECS = 30;
const CACHE_CONTROL = `public, max-age=${CACHE_SECS}, stale-while-revalidate=${CACHE_SECS}`;
const CACHE_PARAMS = ['all', 'featured', 'id', 'key', 'limit', 'offset', 'platform', 'q', 'status', 'tag'];

/** Cache key: only the parameters the handler reads, in a fixed order, so
 *  junk or reordered query strings share one entry instead of each costing
 *  a D1 read. */
function cacheKeyUrl(url: URL): string {
  const key = new URL(url.origin + url.pathname);
  for (const p of CACHE_PARAMS) {
    const v = url.searchParams.get(p);
    if (v !== null) key.searchParams.set(p, v);
  }
  return key.toString();
}

/** ETag = digest of the body: exact for every change (the per-row
 *  catalog_version MAX misses edits to non-max rows, inserts and deletes). */
async function bodyEtag(body: string): Promise<string> {
  const d = new Uint8Array(await crypto.subtle.digest('SHA-256', new TextEncoder().encode(body)));
  return `"${Array.from(d.subarray(0, 16), (b) => b.toString(16).padStart(2, '0')).join('')}"`;
}

/** 304 when the client already holds `etag`, else `res` as-is. */
function conditional(req: Request, etag: string | null, res: Response): Response {
  const inm = req.headers.get('If-None-Match');
  if (etag && inm && inm.split(',').some((t) => t.trim().replace(/^W\//, '') === etag)) {
    return new Response(null, { status: 304, headers: { ETag: etag, 'Cache-Control': CACHE_CONTROL } });
  }
  return res;
}

/** The cache keys a catalogue edit invalidates. `caches.default` has no
 *  prefix delete, so these are the exact shapes the SPA reads: the browse
 *  listing and the two single-video lookups (watch page, studio prefill). */
function catalogCacheKeys(origin: string, ids: { id?: string; key?: string }): Request[] {
  const keys = [new Request(new URL('/api/catalog?all=1', origin).toString(), { method: 'GET' })];
  for (const [param, value] of [['id', ids.id], ['key', ids.key]] as const) {
    if (!value) continue;
    const url = new URL('/api/catalog', origin);
    url.searchParams.set(param, value);
    url.searchParams.set('limit', '1');
    keys.push(new Request(url.toString(), { method: 'GET' }));
  }
  return keys;
}

/** Drop the cached reads an edit invalidates, so the next page load shows it
 *  rather than waiting out CACHE_SECS. Best-effort, and a no-op outside the
 *  Workers runtime (vitest has no `caches`). */
export async function purgeCatalogCache(
  origin: string,
  ids: { id?: string; key?: string },
): Promise<void> {
  const cache = typeof caches !== 'undefined' ? (caches as unknown as { default: Cache }).default : undefined;
  if (!cache) return;
  await Promise.all(catalogCacheKeys(origin, ids).map((k) => cache.delete(k).catch(() => false)));
}

export async function getCatalog(req: Request, env: Env): Promise<Response> {
  const url = new URL(req.url);
  const cache = typeof caches !== 'undefined' ? (caches as unknown as { default: Cache }).default : undefined;
  const cacheKey = new Request(cacheKeyUrl(url), { method: 'GET' });
  // `?key=` is the one caller-dependent answer this route gives: the uploader
  // and an admin may read a video `catalog_public` leaves out (a private one),
  // which is what the studio's prefill needs. The session is read only for that
  // shape, so listings and `?id=` stay anonymous and pay nothing.
  const session = url.searchParams.get('key') ? await authenticate(env, req) : null;
  // A session bypasses the shared edge cache in BOTH directions: a cached body
  // must be the same for every caller, and a body carrying a private row must
  // never be written under a URL anyone can ask for.
  //
  // `?fresh=` (sent by a page that just changed the catalog, e.g. an upload)
  // skips the read but not the write, so the recomputed listing replaces the
  // stale edge entry. It is not in CACHE_PARAMS, so it cannot fork the cache,
  // and a miss still passes the rate limit below.
  const hit = session || url.searchParams.has('fresh') ? undefined : await cache?.match(cacheKey);
  // Mutable copy: CORS is added later.
  if (hit) return conditional(req, hit.headers.get('ETag'), new Response(hit.body, hit));

  const clientIP = getClientIP(req);
  // An admin session is exempt (auth.ts `isAdminSession`): the operator must
  // not be throttled while working. Checked first so an admin spends no
  // counter, and only after the cache lookup above, so the extra session
  // read happens on a miss — where this limiter already runs — and never on
  // the anonymous traffic that has no token to look up. A `?key=` request has
  // already resolved its session above; only ask again when it did not.
  const admin = session ? session.isAdmin : await isAdminSession(env, req);
  if (!admin && !await checkCatalogRateLimit(clientIP, env)) {
    return jsonResponse(429, { error: 'rate limit exceeded', retry_after: 60 });
  }

  // Same values the cache key holds (first of a repeated param): reading the
  // last one would store `?id=A&id=B`'s answer under `?id=A` (cache poisoning).
  const params: CatalogQuery = Object.fromEntries(
    CACHE_PARAMS.flatMap((p) => { const v = url.searchParams.get(p); return v === null ? [] : [[p, v]]; }),
  );

  // Validate numeric query params — parseInt returns NaN for 'abc',
  // which would bind as NaN and break the query.
  const rawLimit = params.limit || String(DEFAULT_LIMIT);
  const rawOffset = params.offset || '0';
  const parsedLimit = parseInt(rawLimit, 10);
  const parsedOffset = parseInt(rawOffset, 10);
  if (!Number.isInteger(parsedLimit) || !Number.isInteger(parsedOffset)) {
    return jsonResponse(400, { error: 'limit and offset must be integers' });
  }
  const limit = Math.min(Math.max(parsedLimit, 1), MAX_LIMIT);
  const offset = Math.max(parsedOffset, 0);

  const db = env.ZMBC_D1;

  // Build WHERE clause
  const whereParts: string[] = [];
  const bindValues: (string | number)[] = [];

  if (params.q) {
    const escaped = params.q.replace(/\\/g, '\\\\').replace(/%/g, '\\%').replace(/_/g, '\\_');
    const like = `%${escaped}%`;
    if (new TextEncoder().encode(like).length > MAX_LIKE_PATTERN_BYTES) {
      return jsonResponse(400, { error: 'search query too long' });
    }
    whereParts.push(
      `(title LIKE ? ESCAPE '\\' OR description LIKE ? ESCAPE '\\' \
       OR tags LIKE ? ESCAPE '\\' OR groups LIKE ? ESCAPE '\\' \
       OR platforms LIKE ? ESCAPE '\\' OR object_key LIKE ? ESCAPE '\\')`
    );
    for (let i = 0; i < 6; i++) bindValues.push(like);
  }

  if (params.key) {
    whereParts.push('object_key = ?');
    bindValues.push(params.key);
  }

  // Served by idx_catalog_meta_id (migration 0005): 4 rows read, not a scan.
  if (params.id) {
    whereParts.push('id = ?');
    bindValues.push(params.id);
  }

  if (params.tag) {
    whereParts.push(`(json_valid(tags) AND EXISTS (SELECT 1 FROM json_each(tags) WHERE json_each.value = ?))`);
    bindValues.push(params.tag);
  }

  if (params.platform) {
    whereParts.push(`((json_valid(platforms) AND EXISTS (SELECT 1 FROM json_each(platforms) WHERE json_each.value = ?)) OR platform = ?)`);
    bindValues.push(params.platform);
    bindValues.push(params.platform);
  }

  const statuses = (params.status || 'done,validated,thumbnailed,processing')
    .split(',')
    .map(s => s.trim())
    .filter(s => s);
  if (statuses.length > 0) {
    const placeholders = statuses.map(() => '?').join(',');
    whereParts.push(`status IN (${placeholders})`);
    bindValues.push(...statuses);
  } else {
    whereParts.push("status IN ('done','validated','thumbnailed','processing')");
  }

  if (params.featured === 'true') {
    whereParts.push('featured = 1');
  }

  // Listings show public videos only. "Unlisted" means reachable by
  // its exact key, never listed — so it is returned only for `?key=`. The
  // client-supplied `visibility` param is no longer honoured.
  //
  // A keyed request that carries a session reads `catalog_owner`, which keeps
  // the private rows `catalog_public` drops — so this clause is the gate that
  // view relies on: the three public shapes stay visible to everyone, and a
  // row is additionally visible only to its own uploader or an admin.
  const ownerLookup = Boolean(params.key && session);
  if (ownerLookup) {
    whereParts.push(
      "(visibility IS NULL OR visibility IN ('public', 'unlisted') OR uploader = ? OR ? = 1)"
    );
    bindValues.push(session!.sub, session!.isAdmin ? 1 : 0);
  } else {
    whereParts.push(params.key ? "(visibility IS NULL OR visibility IN ('public', 'unlisted'))"
                               : "(visibility IS NULL OR visibility = 'public')");
  }

  const whereClause = whereParts.length > 0 ? ` WHERE ${whereParts.join(' AND ')}` : '';

  // ONE round trip; MAX(catalog_version) is served by
  // idx_catalog_meta_version (migration 0003). `all` skips the COUNT and the
  // OFFSET: a browse load is one query instead of three per 200 rows.
  const all = params.all === '1';
  const view = ownerLookup ? 'catalog_owner' : 'catalog_public';
  const pageStmt = db
    .prepare(`SELECT * FROM ${view}${whereClause} ORDER BY last_modified DESC LIMIT ? OFFSET ?`)
    .bind(...bindValues, all ? ALL_CAP : limit, all ? 0 : offset);
  const versionStmt = db.prepare('SELECT MAX(catalog_version) as catalog_version FROM catalog_meta');
  const countStmt = db.prepare(`SELECT COUNT(*) as total FROM ${view}${whereClause}`);
  const results = await db.batch(
    all ? [pageStmt, versionStmt] : [pageStmt, versionStmt, bindValues.length > 0 ? countStmt.bind(...bindValues) : countStmt]
  );
  const [entriesRows, versionRes, countRes] = results as [
    D1Result<Record<string, unknown>>, D1Result<{ catalog_version: number }>, D1Result<{ total: number }>?,
  ];

  const entries: CatalogEntry[] = (entriesRows.results || []).map(row => ({
    object_key: String(row.object_key || ''),
    status: String(row.status || 'unknown'),
    size: Number(row.size || 0),
    etag: row.etag ? String(row.etag) : undefined,
    last_modified: row.last_modified ? String(row.last_modified) : undefined,
    first_seen: row.first_seen ? String(row.first_seen) : undefined,
    removed_at: row.removed_at ? String(row.removed_at) : undefined,
    frame_count: row.frame_count ? Number(row.frame_count) : undefined,
    gop_count: row.gop_count ? Number(row.gop_count) : undefined,
    moderated: Boolean(row.moderated),
    catalog_version: Number(row.catalog_version || 1),
    media_type: row.media_type ? String(row.media_type) : undefined,
    id: row.id ? String(row.id) : undefined,
    title: String(row.title || ''),
    description: row.description ? String(row.description) : undefined,
    notes: row.notes ? String(row.notes) : undefined,
    tags: parseJSONArray(row.tags as string | null),
    group_name: row.group_name ? String(row.group_name) : undefined,
    groups: parseJSONArray(row.groups as string | null),
    pouet_id: parseOptionalNumber(row.pouet_id as string | null),
    platform: row.platform ? String(row.platform) : undefined,
    platforms: parseJSONArray(row.platforms as string | null),
    type: row.type ? String(row.type) : undefined,
    release_date: row.release_date ? String(row.release_date) : undefined,
    release_party: row.release_party ? String(row.release_party) : undefined,
    compo: row.compo ? String(row.compo) : undefined,
    ranked: parseOptionalNumber(row.ranked as string | null),
    rank_status: row.rank_status ? String(row.rank_status) : undefined,
    popularity: parseOptionalNumber(row.popularity as string | null),
    featured: Boolean(row.featured),
    visibility: String(row.visibility || 'public'),
    uploader: row.uploader ? String(row.uploader) : undefined,
    // `!= null`, not truthiness: GOP 0 is a real choice, and the picker
    // reading its own save back must not see it as "unset".
    thumbnail_gop: row.thumbnail_gop != null ? Number(row.thumbnail_gop) : undefined,
    thumbnail_keyframe: row.thumbnail_keyframe != null ? Number(row.thumbnail_keyframe) : undefined,
    thumbnail: row.thumbnail ? String(row.thumbnail) : undefined,
  }));

  const catalogVersion = versionRes.results?.[0]?.catalog_version || 1;

  const response: CatalogResponse = {
    entries,
    total: all ? entries.length : countRes?.results?.[0]?.total || 0,
    limit: all ? ALL_CAP : limit,
    offset: all ? 0 : offset,
    catalog_version: catalogVersion,
  };

  const body = JSON.stringify(response);
  const etag = await bodyEtag(body);
  if (ownerLookup) {
    // Caller-dependent: never stored, never revalidated, never shared.
    return new Response(body, {
      status: 200,
      headers: { 'Content-Type': 'application/json', 'Cache-Control': 'private, no-store', ETag: etag },
    });
  }
  const res = new Response(body, {
    status: 200,
    headers: { 'Content-Type': 'application/json', 'Cache-Control': CACHE_CONTROL, ETag: etag },
  });
  if (cache) await cache.put(cacheKey, res.clone());
  return conditional(req, etag, res);
}