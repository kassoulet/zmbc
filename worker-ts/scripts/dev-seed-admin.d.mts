/**
 * Types for `dev-seed-admin.mjs` (same pattern as
 * `frontend/zmbc-web-platform/scripts/csp.d.mts`), so the vitest suite can
 * import the seed helpers under `tsc --noEmit`.
 */

/** D1 database name the script writes to (`wrangler.toml` `database_name`). */
export declare const D1_DATABASE: string;

/** PBKDF2 iteration count written into the seed hash. */
export declare const PBKDF2_ITERATIONS: number;

/** Defaults for the seeded account, overridable through DEV_ADMIN_* env vars. */
export declare const DEV_ADMIN_DEFAULTS: {
  email: string;
  password: string;
  name: string;
};

/** PBKDF2-SHA-256 hash in the Worker's stored `$pbkdf2-sha256$…` format. */
export declare function hashPasswordNode(password: string, iterations?: number, salt?: Uint8Array): string;

/** FNV-1a 32-bit over the UTF-8 bytes of `input`. */
export declare function fnv1a32(input: string): number;

/** Stable `u<8 hex>` user handle derived from an email address. */
export declare function devUserId(email: string): string;

/** The `INSERT … ON CONFLICT(email) DO UPDATE` statement that seeds the admin. */
export declare function seedSql(opts: {
  email: string;
  name: string;
  passwordHash: string;
  userId: string;
  now?: number;
}): string;
