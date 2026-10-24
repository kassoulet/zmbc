/**
 * Manifest format for the browse-and-watch player.
 *
 * A manifest is a JSON file listing available `.zmbc` captures. Each entry
 * can carry either a direct `.zmbc` URL or a relative path that will be
 * resolved against the manifest's own URL.
 *
 * ## Manifest schema (version 1)
 *
 * ```json
 * {
 *   "$schema": "./manifest.schema.json",
 *   "version": 1,
 *   "baseUrl": "https://media.example.com/",
 *   "entries": [
 *     {
 *       "url": "captures/demo.zmbc",
 *       "title": "Demo Title",
 *       "description": "Optional short description",
 *       "thumbnail": "captures/demo-thumb.png",
 *       "tags": ["demoscene", "dos"],
 *       "width": 320,
 *       "height": 200,
 *       "frameCount": 1234,
 *       "gopCount": 32,
 *       "framerateNum": 5012,
 *       "framerateDen": 100,
 *       "pixelFormat": 32,
 *       "compression": 0,
 *       "audioCodec": 1
 *     }
 *   ]
 * }
 * ```
 */

import { TIMEOUT_CATALOG } from "zmbc-web-player-shared/timeouts";
import { traceFetch } from "zmbc-web-player-shared/fetch-trace";
import { mediaBase, MANIFEST_PATH, join, apiBase } from "./media-base";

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
   *  `thumbnail_gop` by catalog-sync. */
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
   *  timestamp). Written by catalog-sync from the object's last-modified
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
 * catalog writers (zmbc-s3-presign, zmbc-encode-farm, catalog-sync) share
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
 * Find a catalog entry by its video id. With a Worker API, asks it for that
 * one id first (a deep link no longer waits for the whole catalog);
 * otherwise, or when the server has no such persisted id, scans the
 * (memoized) manifest, matching the persisted `id` or the deterministic
 * `entryId()` derivation so legacy entries without ids still resolve.
 *
 * @throws If the manifest cannot be fetched (same as `loadManifest`).
 */
export async function loadEntryById(
  id: string,
): Promise<ManifestEntry | undefined> {
  if (apiBase()) {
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

/** Whether a Worker API is available (explicit or same-origin). */
function hasApi(): boolean {
  return apiBase() !== undefined || true; // Same-origin API is always available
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
 * Load catalog from Worker API: ONE `?all=1` request (edge-cached and
 * ETag'd by the Worker). A response that fills the server's cap is followed
 * by limit/offset pages. Replaces the static manifest.json in production.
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
 * Resolve the URL a manifest call fetches when none is passed: the media
 * base (static host + object store), the server root for /player/
 * deployments, or the same-origin catalog key. Kept separate from
 * `loadManifest` so the memoization cache can key on the resolved URL and
 * every default-URL caller shares a single entry.
 */
function resolveManifestUrl(url?: string): string {
  if (url !== undefined) return url;
  const base = mediaBase();
  if (base) {
    // Media lives on another origin (static host + object store): the
    // manifest comes from there — at its object key under the media prefix
    // (the catalog's bucket object, lowres-stream/manifest.json) — never
    // from the bundled public/ copy.
    return join(base, MANIFEST_PATH);
  }
  // When served from a subdirectory (e.g., /player/), resolve manifest from
  // the server root so the farm's manifest endpoint is always found.
  // If we're at /player/something, use root; otherwise use relative.
  const isSubdir = window.location.pathname.startsWith("/player");
  return isSubdir ? `/${MANIFEST_PATH}` : `./${MANIFEST_PATH}`;
}

/**
 * Manifest fetches keyed by resolved URL — the in-flight promise is cached
 * so concurrent callers (watch.ts fires _loadSidecar and
 * _loadServerThumbgrid back-to-back at init, browse→watch navigation
 * follows) share ONE catalog fetch per page. Rejections delete their entry
 * so a transient network error retries on the next call (the browse offline
 * page's Retry button re-runs loadManifest).
 */
const _manifestCache = new Map<string, Promise<Manifest>>();

/** Drop the memoized fetches. Exported for tests. */
export function resetManifestCache(): void {
  _manifestCache.clear();
  _catalogStale = false;
}

/** Set by {@link invalidateCatalog}: the next Worker catalog fetch bypasses the
 *  browser and edge caches (both hold a listing for ~30 s). */
let _catalogStale = false;

/**
 * The catalog changed under this page (an upload was just catalogued): forget
 * the memoized listing and make the next load read through every cache, so
 * browse shows the new video immediately instead of after the cache expires.
 */
export function invalidateCatalog(): void {
  _manifestCache.clear();
  _catalogStale = true;
}

/**
 * Load a manifest JSON file.
 *
 * Memoized per resolved URL for the page lifetime: concurrent and sequential
 * callers on the same page all share the first fetch (or its result).
 *
 * Two catalog sources, picked by configuration (docs/DOWNSTREAM.md §2.2):
 *
 *   - `ZMBC_API_BASE_URL` set → the Worker catalog API (D1-backed).
 *   - unset → the static `manifest.json` object on the media base — the
 *     read-only site, and how local dev reads the RustFS catalog through the
 *     vite dev proxy. Not a fallback for an API error: a failure to read
 *     EITHER source surfaces as an error (browse's offline page), never as a
 *     silent switch to the other.
 *
 * @param url Manifest URL. Defaults to the media base (see `./media-base`) —
 *            i.e. `./lowres-stream/manifest.json` for same-origin
 *            deployments. Ignored when the API is configured (the catalog
 *            then comes from the API, which owns the entries).
 * @throws If the manifest cannot be fetched or its version is unsupported.
 */
export async function loadManifest(url?: string): Promise<Manifest> {
  const resolved = resolveManifestUrl(url);
  const cached = _manifestCache.get(resolved);
  if (cached) return cached;

  const pending = (apiBase()
    ? fetchWorkerCatalog()
    : fetchManifest(resolved)
  ).catch((err) => {
    // Failures must not stick — the next call retries. The browse offline
    // page's Retry button depends on this.
    _manifestCache.delete(resolved);
    throw err;
  });

  // Store the promise BEFORE awaiting so a second concurrent call shares
  // this in-flight fetch instead of starting its own.
  _manifestCache.set(resolved, pending);
  return pending;
}

/**
 * Fetch + parse + validate the static catalog object (`{prefix}manifest.json`
 * on the media base). Entries are resolved against the manifest's own URL, so
 * a manifest written by catalog-sync (relative `lowres-stream/*.zmbc` keys)
 * works whatever origin it is read from.
 */
async function fetchManifest(resolved: string): Promise<Manifest> {
  const resp = await fetch(resolved, { signal: AbortSignal.timeout(TIMEOUT_CATALOG) });
  traceFetch({ kind: "manifest", url: resolved, status: resp.status });
  if (!resp.ok) {
    throw new Error(`Failed to load manifest: HTTP ${resp.status}`);
  }

  const data = (await resp.json()) as Partial<Manifest>;

  if (data.version !== MANIFEST_VERSION) {
    throw new Error(
      `Unsupported manifest version: ${data.version}. Expected ${MANIFEST_VERSION}.`
    );
  }

  if (!Array.isArray(data.entries)) {
    throw new Error("Manifest is missing the 'entries' array.");
  }

  const manifestUrl = new URL(resolved, window.location.href).href;
  const base = data.baseUrl
    ? new URL(data.baseUrl, manifestUrl).href
    : manifestUrl;

  /** Strip the origin for same-origin URLs so hash parameters stay clean. */
  function toRelative(url: string): string {
    try {
      const parsed = new URL(url);
      if (parsed.origin === window.location.origin) {
        return parsed.pathname + parsed.search + parsed.hash;
      }
    } catch { /* keep as-is */ }
    return url;
  }

  const entries = data.entries.map((entry, idx) => {
    if (!entry || typeof entry.url !== "string" || typeof entry.title !== "string") {
      throw new Error(`Manifest entry ${idx} is missing required fields (url, title).`);
    }
    return {
      ...entry,
      url: toRelative(new URL(entry.url, base).href),
      thumbnail: entry.thumbnail ? toRelative(new URL(entry.thumbnail, base).href) : undefined,
    };
  });

  // Propagate title/description so browse.ts applyHeader() can override the
  // styled h1 logo / tagline when a fork supplies them (manifest.schema.json
  // documents them as "Optional title/description shown on the browse landing
  // page").
  return {
    version: MANIFEST_VERSION,
    baseUrl: base,
    entries,
    title: data.title,
    description: data.description,
  };
}
