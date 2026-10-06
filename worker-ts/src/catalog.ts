// GET /api/catalog — paginated public catalog list.
//
// Returns catalog entries from the `catalog_public` view with pagination.
// Query params:
// - `limit` (default 50, max 200)
// - `offset` (default 0)
// - `q` — search query (title, description, tags, groups, platforms, object_key)
// - `key` — exact object_key match (use this, not `q`, to look up one video)
// - `tag` — exact tag match
// - `platform` — exact platform match
// - `status` — comma-separated statuses (default: done,validated,thumbnailed,processing)
// - `featured` — "true" to filter featured only
// - (visibility is not a parameter: public only; unlisted only with `key`)

import { Env, jsonResponse, getClientIP, checkCatalogRateLimit } from './utils';

const DEFAULT_LIMIT = 50;
const MAX_LIMIT = 200;
// D1 caps LIKE/GLOB patterns at 50 bytes ("pattern too complex" past that).
const MAX_LIKE_PATTERN_BYTES = 50;

interface CatalogQuery {
  limit?: string;
  offset?: string;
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
  id?: string;
  title: string;
  description?: string;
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

/** Edge cache for the public catalog (S12): the response is the same for
 *  every visitor, so a hit costs no D1 read and no rate-limit token. Edits
 *  show up within CACHE_SECS. Absent outside the Workers runtime (tests). */
const CACHE_SECS = 60;

export async function getCatalog(req: Request, env: Env): Promise<Response> {
  const url = new URL(req.url);
  const cache = typeof caches !== 'undefined' ? (caches as unknown as { default: Cache }).default : undefined;
  const cacheKey = new Request(url.toString(), { method: 'GET' });
  const hit = await cache?.match(cacheKey);
  if (hit) return new Response(hit.body, hit); // mutable copy: CORS is added later

  const clientIP = getClientIP(req);
  if (!await checkCatalogRateLimit(clientIP, env)) {
    return jsonResponse(429, { error: 'rate limit exceeded', retry_after: 60 });
  }

  const params: CatalogQuery = Object.fromEntries(url.searchParams) as CatalogQuery;

  const limit = Math.min(Math.max(parseInt(params.limit || String(DEFAULT_LIMIT), 10), 1), MAX_LIMIT);
  const offset = Math.max(parseInt(params.offset || '0', 10), 0);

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

  // S10: listings show public videos only. "Unlisted" means reachable by
  // its exact key, never listed — so it is returned only for `?key=`. The
  // client-supplied `visibility` param is no longer honoured.
  whereParts.push(params.key ? "(visibility IS NULL OR visibility IN ('public', 'unlisted'))"
                             : "(visibility IS NULL OR visibility = 'public')");

  const whereClause = whereParts.length > 0 ? ` WHERE ${whereParts.join(' AND ')}` : '';

  // Count, page and version in ONE round trip (S12); MAX(catalog_version)
  // is served by idx_catalog_meta_version (migration 0003).
  const countStmt = db.prepare(`SELECT COUNT(*) as total FROM catalog_public${whereClause}`);
  const [countRes, entriesRows, versionRes] = await db.batch([
    bindValues.length > 0 ? countStmt.bind(...bindValues) : countStmt,
    db
      .prepare(`SELECT * FROM catalog_public${whereClause} ORDER BY last_modified DESC LIMIT ? OFFSET ?`)
      .bind(...bindValues, limit, offset),
    db.prepare('SELECT MAX(catalog_version) as catalog_version FROM catalog_meta'),
  ]) as [D1Result<{ total: number }>, D1Result<Record<string, unknown>>, D1Result<{ catalog_version: number }>];
  const total = countRes.results?.[0]?.total || 0;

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
    id: row.id ? String(row.id) : undefined,
    title: String(row.title || ''),
    description: row.description ? String(row.description) : undefined,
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
    thumbnail_gop: row.thumbnail_gop ? Number(row.thumbnail_gop) : undefined,
    thumbnail_keyframe: row.thumbnail_keyframe ? Number(row.thumbnail_keyframe) : undefined,
    thumbnail: row.thumbnail ? String(row.thumbnail) : undefined,
  }));

  const catalogVersion = versionRes.results?.[0]?.catalog_version || 1;

  const response: CatalogResponse = {
    entries,
    total,
    limit,
    offset,
    catalog_version: catalogVersion,
  };

  const res = new Response(JSON.stringify(response), {
    status: 200,
    headers: { 'Content-Type': 'application/json', 'Cache-Control': `public, max-age=${CACHE_SECS}` },
  });
  if (cache) await cache.put(cacheKey, res.clone());
  return res;
}