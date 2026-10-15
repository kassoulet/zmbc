/**
 * Deployment configuration — feature flags (CRT effect, upload portal,
 * studio editor).
 *
 * Each flag is an opt-OUT: the feature is ON by default and a deployment
 * disables it by setting the matching variable to a truthy value ("1",
 * "true", "yes", "on"). This keeps existing deployments and the dev
 * server unchanged while letting operators ship read-only or restricted
 * builds.
 *
 * Supported flags:
 *
 *   ZMBC_DISABLE_CRT     — hide the CRT-effect selector in every player
 *                          (watch page + simple player). Rendering is
 *                          always nearest-neighbour; no CRT shader runs.
 *   ZMBC_DISABLE_UPLOAD  — hide the upload portal: the `#/upload` route
 *                          renders a "not available" notice, the Upload
 *                          nav link and empty-state CTA are hidden.
 *   ZMBC_DISABLE_STUDIO  — hide the studio editor: the `#/studio` route
 *                          renders a notice, the Studio nav link, the
 *                          card ✏️ edit button and the watch-header Edit
 *                          link are all hidden.
 *   ZMBC_DISABLE_WORKER_UPLOAD — send uploads through the presigned-POST
 *                          relay (`ZMBC_S3_UPLOAD_URL`) instead of the
 *                          Worker's presign-upload/upload-complete pair.
 *                          Meaningful only where both are configured: the
 *                          Worker path is the production one, while the
 *                          relay is the self-hosted/local store an
 *                          operator controls directly. Needed by local dev
 *                          stacks, where the Worker has no R2 credentials
 *                          and writes to a local binding instead of the
 *                          media store the player reads.
 *
 *   ZMBC_LANDING          — opt-IN landing mode: the default `#/` route
 *                          renders the ZMBC presentation page (hero +
 *                          embedded web player + in-browser encoder)
 *                          instead of the browse gallery. Opt-in at build
 *                          time via the `ZMBC_LANDING` env var (see
 *                          `vite.config.ts`). No gallery or playlist is
 *                          shown in this mode.
 *
 * ## How configuration reaches the browser
 *
 * Identical to `media-base.ts`:
 *
 *   1. **Runtime** — `window.ZMBC_DISABLE_*`, set by a `<script>` block or
 *      a `config.js` injected at serve time. Wins when present, so one
 *      build artifact can be promoted across environments.
 *   2. **Build time** — the matching `ZMBC_DISABLE_*` env var, baked in by
 *      Vite's `define` (see `vite.config.ts`).
 *
 * These must be read through the accessors below. Reading
 * `window.ZMBC_DISABLE_CRT` directly does *not* work: Vite's `define`
 * text-substitutes that exact expression with the build-time literal, so
 * the runtime value is never consulted and mechanism 1 silently does
 * nothing.
 */

declare global {
  interface Window {
    ZMBC_DISABLE_CRT?: string;
    ZMBC_DISABLE_UPLOAD?: string;
    ZMBC_DISABLE_STUDIO?: string;
    ZMBC_DISABLE_WORKER_UPLOAD?: string;
    ZMBC_LANDING?: string;
  }
}

// Build-time values injected by Vite's `define`. Declared, never imported —
// they are replaced with string literals during the build. The `typeof`
// guards keep the module usable in plain test environments where the
// substitution has not run.
declare const __ZMBC_DISABLE_CRT__: string;
declare const __ZMBC_DISABLE_UPLOAD__: string;
declare const __ZMBC_DISABLE_STUDIO__: string;
declare const __ZMBC_DISABLE_WORKER_UPLOAD__: string;
declare const __ZMBC_LANDING__: string;

/** Runtime `window` value if set, otherwise the build-time default. */
function setting(runtime: string | undefined, buildTime: string): string {
  return runtime || buildTime || "";
}

/** True for "1" / "true" / "yes" / "on" (case-insensitive, trimmed). */
function isTruthy(raw: string): boolean {
  return ["1", "true", "yes", "on"].includes(raw.trim().toLowerCase());
}

/** Whether the CRT-effect selector is enabled in the players. */
export function isCrtEnabled(): boolean {
  const buildTime =
    typeof __ZMBC_DISABLE_CRT__ === "string" ? __ZMBC_DISABLE_CRT__ : "";
  return !isTruthy(setting(window.ZMBC_DISABLE_CRT, buildTime));
}

/** Whether the upload portal (`#/upload`) is enabled. */
export function isUploadEnabled(): boolean {
  const buildTime =
    typeof __ZMBC_DISABLE_UPLOAD__ === "string" ? __ZMBC_DISABLE_UPLOAD__ : "";
  return !isTruthy(setting(window.ZMBC_DISABLE_UPLOAD, buildTime));
}

/** Whether the studio editor (`#/studio`) is enabled. */
export function isStudioEnabled(): boolean {
  const buildTime =
    typeof __ZMBC_DISABLE_STUDIO__ === "string" ? __ZMBC_DISABLE_STUDIO__ : "";
  return !isTruthy(setting(window.ZMBC_DISABLE_STUDIO, buildTime));
}

/** Whether the upload portal sends to the Worker API. False routes uploads
 *  through the presigned-POST relay instead (`ZMBC_S3_UPLOAD_URL`), which is
 *  what a local dev stack needs: the Worker's presign-upload has no R2
 *  credentials locally and `upload-complete` reads a local binding, not the
 *  media store the player streams from. */
export function isWorkerUploadEnabled(): boolean {
  const buildTime =
    typeof __ZMBC_DISABLE_WORKER_UPLOAD__ === "string" ? __ZMBC_DISABLE_WORKER_UPLOAD__ : "";
  return !isTruthy(setting(window.ZMBC_DISABLE_WORKER_UPLOAD, buildTime));
}

/** Whether the ZMBC landing mode is active (GitHub Pages presentation
 *  site). Opt-IN: the default `#/` route renders the landing page instead
 *  of the browse gallery. */
export function isLandingMode(): boolean {
  const buildTime =
    typeof __ZMBC_LANDING__ === "string" ? __ZMBC_LANDING__ : "";
  return isTruthy(setting(window.ZMBC_LANDING, buildTime));
}
