/**
 * Types for `dev-seed-catalog.mjs` (same pattern as
 * `frontend/zmbc-web-platform/scripts/csp.d.mts`), so the vitest suite can
 * import the mirror helpers under `tsc --noEmit`.
 */

/** D1 database name the script writes to (`wrangler.toml` `database_name`). */
export declare const D1_DATABASE: string;

/** FNV-1a 32-bit over the UTF-8 bytes of `input`. */
export declare function fnv1a32(input: string): number;

/** Deterministic 8-char base62 `short_id` for an object key. */
export declare function shortIdFor(objectKey: string, taken?: Set<string> | null): string;

/** The upsert (+ optional prune) mirroring `manifest` into the local catalog. */
export declare function buildSeedSql(
  manifest: { entries?: unknown[]; catalogVersion?: number },
  opts?: { prune?: boolean; now?: number },
): string;
