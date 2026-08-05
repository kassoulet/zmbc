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
import { mediaBase } from "./media-base";

/** Current manifest wire version. */
export const MANIFEST_VERSION = 1;

export interface ManifestEntry {
  /** Direct URL (or relative path) to the .zmbc file. */
  url: string;
  /** Display title. */
  title: string;
  /** Optional short description. */
  description?: string;
  /** Optional thumbnail URL. */
  thumbnail?: string;
  /** Optional tags for filtering/grouping. */
  tags?: string[];
  /** Optional metadata (used to render card badges). */
  width?: number;
  height?: number;
  frameCount?: number;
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
  /** Popularity score (Pouët vote average, 0-10). */
  popularity?: number;
  /** If true, this entry appears in the featured hero section at the top
   *  of the browse page. Featured entries get larger cards with a
   *  horizontal-scroll hero layout. */
  featured?: boolean;
  /** Visibility: "public" (default, shown to all), "private" (hidden), or
   *  "unlisted" (accessible via URL, not listed in browse). */
  visibility?: "public" | "private" | "unlisted";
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
 * Resolve the URL a manifest call fetches when none is passed: the media
 * base (static host + object store), the server root for /player/
 * deployments, or `./manifest.json` for same-origin. Kept separate from
 * `loadManifest` so the memoization cache can key on the resolved URL and
 * every default-URL caller shares a single entry.
 */
function resolveManifestUrl(url?: string): string {
  if (url !== undefined) return url;
  const base = mediaBase();
  if (base) {
    // Media lives on another origin (static host + object store): the
    // manifest comes from there, never from the bundled public/ copy.
    return `${base}/manifest.json`;
  }
  // When served from a subdirectory (e.g., /player/), resolve manifest from
  // the server root so the farm's /manifest.json endpoint is always found.
  const fromRoot = new URL("/manifest.json", window.location.origin);
  // If we're at /player/something, use root; otherwise use relative.
  const isSubdir = window.location.pathname.startsWith("/player");
  return isSubdir ? fromRoot.href : "./manifest.json";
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
}

/**
 * Load a manifest JSON file.
 *
 * Memoized per resolved URL for the page lifetime: concurrent and sequential
 * callers on the same page all share the first fetch (or its result).
 *
 * @param url Manifest URL. Defaults to the media base (see `./media-base`) —
 *            i.e. `./manifest.json` for same-origin deployments.
 * @throws If the manifest cannot be fetched or its version is unsupported.
 */
export async function loadManifest(url?: string): Promise<Manifest> {
  const resolved = resolveManifestUrl(url);
  const cached = _manifestCache.get(resolved);
  if (cached) return cached;

  const pending = fetchManifest(resolved);
  // Store the promise BEFORE awaiting so a second concurrent call shares
  // this in-flight fetch instead of starting its own.
  _manifestCache.set(resolved, pending);
  return pending;
}

/** Fetch + parse + validate a manifest, evicting the cache entry on failure
 *  so the next call retries. */
async function fetchManifest(resolved: string): Promise<Manifest> {
  try {
    const resp = await fetch(resolved, { signal: AbortSignal.timeout(TIMEOUT_CATALOG) });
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
    // page"). Previously these were dropped here, making the override impossible.
    const manifest: Manifest = {
      version: MANIFEST_VERSION,
      baseUrl: base,
      entries,
      title: data.title,
      description: data.description,
    };
    return manifest;
  } catch (err) {
    // Failures must not stick — the next call retries (browse's offline
    // page Retry button depends on this).
    _manifestCache.delete(resolved);
    throw err;
  }
}
