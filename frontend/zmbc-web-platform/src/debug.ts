/**
 * Debug logging for the upload flow.
 *
 * No-ops in production builds unless the build was told to keep them
 * (`ZMBC_DEBUG=1` at build time, see vite.config.ts) or the user opts in by
 * setting `localStorage["zmbc-debug"] = "1"` before the page loads. Always
 * active under `vite dev` and in vitest (`import.meta.env.DEV`).
 *
 * Keep this module free of `window`/`document` references: it is imported by
 * the encode Web Worker (encode-worker.ts), where those globals don't exist.
 * For the same reason the build-time flag is a `define`, not a `window` read:
 * a worker has no `localStorage` to opt in with.
 */
declare const __ZMBC_DEBUG__: string | undefined;

// `typeof` guard: the identifier is only substituted in a build, so this is
// also safe in `vite dev` (where define is a no-op) and in vitest.
const BUILD_DEBUG =
  typeof __ZMBC_DEBUG__ === "string" &&
  ["1", "true", "yes", "on"].includes(__ZMBC_DEBUG__.trim().toLowerCase());

const DEBUG =
  import.meta.env.DEV ||
  BUILD_DEBUG ||
  (typeof localStorage !== "undefined" &&
    localStorage.getItem("zmbc-debug") === "1");

export function dbg(...args: unknown[]): void {
  if (DEBUG) console.log(...args);
}
