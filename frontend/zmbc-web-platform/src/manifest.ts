/**
 * The catalog the browse-and-watch player reads.
 *
 * The catalog is the database: `GET /api/catalog` (the Worker's D1 `catalog` +
 * `catalog_meta` tables). Nothing reads a `manifest.json` object any more, so
 * a video is listed the moment its row is written (upload-complete) and never
 * waits for a file to be regenerated. `loadManifest()` maps those rows to
 * `ManifestEntry` objects (the shape browse/watch/studio consume).
 */

import { TIMEOUT_CATALOG } from "zmbc-web-player-shared/timeouts";
import { traceFetch } from "zmbc-web-player-shared/fetch-trace";
import { mediaBase, join, apiBase } from "./media-base";

/** Current manifest wire version. */
export const MANIFEST_VERSION = 1;

export interface ManifestEntry {
  /** Direct URL (or relative path) to the .zmbc file. */
  url: string;
  /** Stable unique video id: `"<title-slug>-<4-hex-hash>"`. Assigned once
   *  by the catalog writers and preserved across regenerations, so links
   *  (`#/watch?id=...`) survive file renames. When absent (legacy or
   *  locally-built manifests) `entryId()` derives a deterministic id. */
  id?: string;
  /** Display title. */
  title: string;
  /** Optional short description. */
  description?: string;
  /** Optional free-form notes shown on the watch page (may span lines). */
  notes?: string;
  /** Optional thumbnail URL. */
  thumbnail?: string;
  /** Thumbgrid cell selection: the GOP whose keyframe the browse card shows
   *  by default. Merged into the manifest from the `.meta.json` sidecar's
   *  `thumbnail_gop` by the catalog writer. */
  thumbnailGop?: number;
  /** Legacy frame selection (resolved to its containing thumbgrid cell).
   *  Merged from the sidecar's `thumbnail_keyframe`. */
  thumbnailKeyframe?: number;
  /** Optional tags for filtering/grouping. */
  tags?: string[];
  /** Optional metadata (used to render card badges). */
  width?: number;
  height?: number;
  frameCount?: number;
  /** Number of GOPs in the file — equals the number of cells in the
   *  fixed 8-column thumbgrid (the grid's `thumbnail`), so browse cards
   *  and the watch scrubber can size/place cells without a layout.json
   *  sidecar. From the `.zmbc` header's `gop_count`. */
  gopCount?: number;
  framerateNum?: number;
  framerateDen?: number;
  pixelFormat?: number;
  compression?: number;
  audioCodec?: number;
  /** Demoscene group / production team (primary group, for compatibility). */
  group?: string;
  /** All Demoscene groups credited on the production. */
  groups?: string[];
  /** Pouët production ID, when this capture is linked to a production. */
  pouet_id?: number;
  /** Target platform (e.g. "MS-DOS", "Amiga", "C64"). Legacy single
   *  value kept for backward compatibility — prefer `platforms`. */
  platform?: string;
  /** All target platforms the production runs on (e.g. ["MS-DOS", "Amiga"]).
   *  A production can run on multiple machines; the single `platform` field
   *  only carried the first one. */
  platforms?: string[];
  /** Production type (e.g. "demo", "64k", "intro"). */
  type?: string;
  /** Release date from Pouët. */
  releaseDate?: string;
  /** Release party where the production was first shown. */
  releaseParty?: string;
  /** Competition name (if released at a party compo). */
  compo?: string;
  /** Ranking in the competition. */
  ranked?: number;
  /** Competition-result status when the production did not place
   *  numerically (pouët codes 97/98/99): "disqualified", "n/a", or
   *  "not shown". Mutually exclusive with `ranked`. */
  rankStatus?: "disqualified" | "n/a" | "not shown";
  /** Popularity score (Pouët vote average, 0-10). */
  popularity?: number;
  /** If true, this entry appears in the featured hero section at the top
   *  of the browse page. Featured entries get larger cards with a
   *  horizontal-scroll hero layout. */
  featured?: boolean;
  /** Visibility: "public" (default, shown to all), "private" (hidden), or
   *  "unlisted" (accessible via URL, not listed in browse). */
  visibility?: "public" | "private" | "unlisted";
  /** Display name of the user who uploaded / owns the video — the identity
   *  "private" visibility gates on. Stamped by the studio editor on save and
   *  by the upload page when signed in; shown on the watch page. */
  uploader?: string;
  /** When the `.zmbc` was uploaded to the bucket (S3 LastModified, ISO
   *  timestamp). Written by the catalog writer from the object's last-modified
   *  time; the watch page shows it as the upload date. */
  uploadedAt?: string;
  /** Container/media kind of the object: `"zmbc"` (the lossless ZMBV
   *  container; absent means the same) or `"av1_mkv"` (an AV1 + Opus
   *  Matroska rendition). Mirrors the
   *  catalog's `media_type` column (D1 migration 0009). */
  mediaType?: "zmbc" | "av1_mkv";
}

export interface Manifest {
  /** Manifest format version. Must be 1. */
  version: number;
  /** Optional title shown on the browse landing page. */
  title?: string;
  /** Optional description shown on the browse landing page. */
  description?: string;
  /** Optional base URL for resolving relative entry URLs. */
  baseUrl?: string;
  /** Available captures. */
  entries: ManifestEntry[];
  /** Catalog content version for change detection. */
  catalogVersion?: number;
}

/**
 * All platform names for an entry, preferring the multi-value `platforms`
 * array and falling back to the legacy single `platform` field. Manifest
 * entries written before `platforms` existed only carry `platform`.
 */
export function entryPlatforms(entry: ManifestEntry): string[] {
  if (entry.platforms && entry.platforms.length > 0) return entry.platforms;
  return entry.platform ? [entry.platform] : [];
}

/**
 * All credited group names for an entry, preferring the multi-value
 * `groups` array and falling back to the legacy single `group` field.
 * Manifest entries written before `groups` existed only carry `group`.
 */
export function entryGroups(entry: ManifestEntry): string[] {
  const groups = (entry.groups ?? [])
    .filter((g): g is string => typeof g === "string" && g.trim().length > 0)
    .map((g) => g.trim());
  if (groups.length > 0) return groups;
  return entry.group && entry.group.trim().length > 0 ? [entry.group.trim()] : [];
}

/**
 * Deterministic URL slug for a video title: lowercase, runs of non
 * alphanumerics collapsed to `-`, trimmed, capped at 48 chars. The Python
 * catalog writers (zmbc-s3-presign, zmbc-encode-farm, an external catalog poller) share
 * this exact algorithm so the browser fallback produces the same id the
 * backends assign.
 */
export function titleSlug(title: string, maxLen = 48): string {
  const slug = title
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "");
  return slug.slice(0, maxLen).replace(/-+$/g, "") || "video";
}

/** FNV-1a 32-bit over the UTF-8 bytes; low 16 bits as 4 lowercase hex. */
function fnv1a16(input: string): string {
  let h = 0x811c9dc5;
  for (const byte of new TextEncoder().encode(input)) {
    h ^= byte;
    h = Math.imul(h, 0x01000193) >>> 0;
  }
  return (h & 0xffff).toString(16).padStart(4, "0");
}

/**
 * Stable id for an entry: the persisted `id` when the catalog carries one,
 * otherwise a deterministic derivation `"<slug>-<4hex>"` from the title
 * and url. Deterministic means legacy manifests (and locally-built ones
 * like the landing demo) still produce stable, shareable ids.
 */
export function entryId(entry: ManifestEntry): string {
  if (entry.id && entry.id.trim().length > 0) return entry.id;
  return `${titleSlug(entry.title)}-${fnv1a16(entry.url)}`;
}

/**
 * Find a catalog entry by its video id. Asks the API for that one id first (a
 * deep link no longer waits for the whole catalog); when the server has no
 * such persisted id, scans the (memoized) catalog, matching the persisted `id`
 * or the deterministic `entryId()` derivation so legacy entries without ids
 * still resolve.
 *
 * @throws If the manifest cannot be fetched (same as `loadManifest`).
 */
export async function loadEntryById(
  id: string,
): Promise<ManifestEntry | undefined> {
  {
    try {
      const url = `${resolveApiBase()}/api/catalog?id=${encodeURIComponent(id)}&limit=1`;
      const resp = await fetch(url, { signal: AbortSignal.timeout(TIMEOUT_CATALOG) });
      traceFetch({ kind: "catalog", url, status: resp.status });
      if (resp.ok) {
        const hit = ((await resp.json()) as WorkerCatalogResponse).entries?.[0];
        // `id` check: a Worker predating `?id=` ignores it and lists.
        if (hit?.id === id) return toManifestEntry(hit, mediaBase() || window.location.origin);
      }
    } catch {
      // Fall back to the full catalog below.
    }
  }
  const manifest = await loadManifest();
  return manifest.entries.find((e) => entryId(e) === id);
}

/**
 * Worker API catalog response format.
 */
interface WorkerCatalogResponse {
  entries: WorkerCatalogEntry[];
  total: number;
  limit: number;
  offset: number;
  catalog_version: number;
}

interface WorkerCatalogEntry {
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
  /** `'zmbc'` | `'av1_mkv'` — the Worker's `catalog.media_type` (migration 0009). */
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
  /** The catalog READ returns `type`; only the write endpoints take `type_`. */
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

/**
 * Resolve the Worker API base URL.
 * Returns "" for same-origin API (Pages Function proxy).
 */
function resolveApiBase(): string {
  const base = apiBase();
  return base || "";
}

/** A Worker catalog row as a manifest entry; object keys are bucket-relative,
 *  resolved against `base` (the media base). */
function toManifestEntry(entry: WorkerCatalogEntry, base: string): ManifestEntry {
  return {
    url: join(base, entry.object_key),
    id: entry.id,
    title: entry.title,
    description: entry.description,
    notes: entry.notes,
    thumbnail: entry.thumbnail ? join(base, entry.thumbnail) : undefined,
    thumbnailGop: entry.thumbnail_gop,
    thumbnailKeyframe: entry.thumbnail_keyframe,
    tags: entry.tags,
    width: entry.object_key.includes(".zmbc") ? undefined : undefined, // Will be loaded from video if needed
    height: undefined,
    frameCount: entry.frame_count,
    gopCount: entry.gop_count,
    pouet_id: entry.pouet_id,
    platform: entry.platform,
    platforms: entry.platforms,
    type: entry.type,
    releaseDate: entry.release_date,
    releaseParty: entry.release_party,
    compo: entry.compo,
    ranked: entry.ranked,
    rankStatus: entry.rank_status as "disqualified" | "n/a" | "not shown" | undefined,
    popularity: entry.popularity,
    featured: entry.featured,
    visibility: entry.visibility as "public" | "private" | "unlisted",
    uploader: entry.uploader,
    uploadedAt: entry.last_modified,
    mediaType: entry.media_type as ManifestEntry["mediaType"],
  };
}

/** Page cap for `fetchWorkerCatalog` (200 entries/page → 20 000 entries). */
const MAX_CATALOG_PAGES = 100;

/**
 * Load the catalog from the API: ONE `?all=1` request (edge-cached and
 * ETag'd by the Worker). A response that fills the server's cap is followed
 * by limit/offset pages.
 */
async function fetchWorkerCatalog(): Promise<Manifest> {
  const apiBase = resolveApiBase();
  const catalogUrl = `${apiBase}/api/catalog`;
  
  const allEntries: ManifestEntry[] = [];
  let offset = 0;
  const limit = 200;
  let total = 0;
  let pages = 0;
  let catalogVersion = 1;
  // Object keys are bucket-relative: resolve them against the media base
  // like fetchManifest does, or a same-origin SPA fallback (HTML) is fetched.
  const base = mediaBase() || window.location.origin;
  
  // `fresh` is not part of the Worker's cache key: it makes the Worker skip
  // its edge-cache read (and refresh the entry), while the unique value gives
  // the browser's HTTP cache a URL it has never seen.
  let url = `${catalogUrl}?all=1${_catalogStale ? `&fresh=${Date.now()}` : ""}`;
  _catalogStale = false;
  do {
    const resp = await fetch(url, { signal: AbortSignal.timeout(TIMEOUT_CATALOG) });
    traceFetch({ kind: "catalog", url, status: resp.status });
    if (!resp.ok) {
      throw new Error(`Failed to load catalog: HTTP ${resp.status}`);
    }
    
    const data = (await resp.json()) as WorkerCatalogResponse;
    total = data.total;
    catalogVersion = data.catalog_version;
    
    for (const entry of data.entries) {
      // Only include public/unlisted entries
      if (entry.visibility !== "public" && entry.visibility !== "unlisted") {
        continue;
      }
      allEntries.push(toManifestEntry(entry, base));
    }
    
    // Advance by what the server actually returned and stop on an empty or
    // short page or at the page cap: `total` is untrusted, a page-loop must
    // terminate. A short `?all=1` response is the whole catalog.
    offset += data.entries.length;
    pages++;
    if (data.entries.length === 0 || !(data.entries.length >= data.limit) || pages >= MAX_CATALOG_PAGES) break;
    url = `${catalogUrl}?limit=${limit}&offset=${offset}`;
    // `?all=1` reports total = its own length: always page past a full one.
  } while (offset < total || pages === 1);
  
  return {
    version: MANIFEST_VERSION,
    baseUrl: base,
    entries: allEntries,
    catalogVersion,
  };
}

/**
 * The in-flight / settled catalog fetch, shared so concurrent callers
 * (watch.ts fires _loadSidecar and _loadServerThumbgrid back-to-back at init,
 * browse→watch navigation follows) cost ONE catalog request per page. A
 * rejection clears it so a transient network error retries on the next call
 * (the browse offline page's Retry button re-runs loadManifest).
 */
let _catalog: Promise<Manifest> | null = null;

/** Drop the memoized fetch. Exported for tests. */
export function resetManifestCache(): void {
  _catalog = null;
  _catalogStale = false;
}

/** Set by {@link invalidateCatalog}: the next catalog fetch bypasses the
 *  browser and edge caches (both hold a listing for ~30 s). */
let _catalogStale = false;

/**
 * The catalog changed under this page (an upload was just catalogued): forget
 * the memoized listing and make the next load read through every cache, so
 * browse shows the new video immediately instead of after the cache expires.
 */
export function invalidateCatalog(): void {
  _catalog = null;
  _catalogStale = true;
}

/**
 * Load the catalog from the database-backed API (memoized for the page's
 * lifetime until {@link invalidateCatalog}).
 *
 * @throws If the catalog cannot be fetched.
 */
export async function loadManifest(): Promise<Manifest> {
  if (_catalog) return _catalog;
  const pending = fetchWorkerCatalog().catch((err) => {
    // Failures must not stick — the next call retries.
    if (_catalog === pending) _catalog = null;
    throw err;
  });
  _catalog = pending;
  return pending;
}
