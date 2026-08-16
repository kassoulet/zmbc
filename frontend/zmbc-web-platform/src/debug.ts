/**
 * Debug logging for the upload flow.
 *
 * No-ops in production builds unless the user opts in by setting
 * `localStorage["zmbc-debug"] = "1"` before the page loads. Always active
 * under `vite dev` and in vitest (`import.meta.env.DEV`).
 *
 * Keep this module free of `window`/`document` references: it is imported by
 * the encode Web Worker (encode-worker.ts), where those globals don't exist.
 */
const DEBUG =
  import.meta.env.DEV ||
  (typeof localStorage !== "undefined" &&
    localStorage.getItem("zmbc-debug") === "1");

export function dbg(...args: unknown[]): void {
  if (DEBUG) console.log(...args);
}
