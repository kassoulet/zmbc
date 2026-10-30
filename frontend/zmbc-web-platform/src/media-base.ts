/**
 * Deployment configuration — media base URL and upload endpoint.
 *
 * The SPA can be served two ways, and both must keep working:
 *
 *   1. **Behind a reverse proxy** (nginx, Caddy, the Vite dev server) that
 *      forwards `/lowres-stream/*` to the object store.
 *      Media is same-origin, the media base is empty, and every path stays
 *      relative. This is the default.
 *
 *   2. **On a static host** (Cloudflare Pages, Vercel, Netlify, S3 website
 *      hosting…) with no proxy hop. Media then lives on a different origin —
 *      an object store's public custom domain — and must be addressed
 *      absolutely. Set `ZMBC_MEDIA_BASE_URL` to that origin.
 *
 * Cross-origin serving additionally requires the bucket to allow the SPA's
 * origin in CORS and to expose `Content-Range`, `Content-Length` and
 * `Accept-Ranges`, otherwise Range-based seeking breaks. See
 * `docs/DOWNSTREAM.md` §4.2.
 *
 * ## How configuration reaches the browser
 *
 * Two mechanisms, checked in this order:
 *
 *   1. **Runtime** — `window.ZMBC_*`, set by a `<script>` block or a
 *      `config.js` injected at serve time. Wins when present, so one build
 *      artifact can be promoted across environments.
 *   2. **Build time** — the matching `ZMBC_*` env var, baked in by Vite's
 *      `define` (see `vite.config.ts`).
 *
 * These must be read through the accessors below. Reading
 * `window.ZMBC_FOO` directly does *not* work: Vite's `define` text-substitutes
 * that exact expression with the build-time literal, so the runtime value is
 * never consulted and mechanism 1 silently does nothing.
 */

declare global {
  interface Window {
    ZMBC_S3_UPLOAD_URL?: string;
    ZMBC_S3_UPLOAD_BUCKET?: string;
    ZMBC_S3_UPLOAD_TOKEN?: string;
    ZMBC_CDN_BASE_URL?: string;
    ZMBC_MEDIA_BASE_URL?: string;
    ZMBC_API_BASE_URL?: string;
    ZMBC_SCENEID_CLIENT_ID?: string;
    ZMBC_SCENEID_REDIRECT_URI?: string;
    ZMBC_SCENEID_AUTH_URL?: string;
    ZMBC_SCENEID_TOKEN_URL?: string;
    ZMBC_SCENEID_USERINFO_URL?: string;
    ZMBC_SCENEID_SCOPES?: string;
    ZMBC_TURNSTILE_SITE_KEY?: string;
    ZMBC_AV1_BUDGET_BYTES?: string | number;
    ZMBC_AV1_ENCODE?: string;
    ZMBC_AV1_THRESHOLD_BPS?: string | number;
  }
}

// Build-time values injected by Vite's `define`. Declared, never imported —
// they are replaced with string literals during the build. The `typeof`
// guards keep the module usable in plain test environments where the
// substitution has not run.
declare const __ZMBC_MEDIA_BASE_URL__: string;
declare const __ZMBC_CDN_BASE_URL__: string;
declare const __ZMBC_S3_UPLOAD_URL__: string;
declare const __ZMBC_S3_UPLOAD_BUCKET__: string;
declare const __ZMBC_API_BASE_URL__: string;
declare const __ZMBC_TURNSTILE_SITE_KEY__: string;
declare const __ZMBC_AV1_ENCODE__: string;
declare const __ZMBC_AV1_THRESHOLD_BPS__: string;

/** Runtime `window` value if set, otherwise the build-time default. */
function setting(runtime: string | undefined, buildTime: string): string {
  return runtime || buildTime || "";
}

/** Strip trailing slashes so joins never produce a double slash. */
function normalise(base: string): string {
  return base.replace(/\/+$/, "");
}

/** True for URLs that already carry their own origin or scheme. */
function isAbsolute(path: string): boolean {
  return /^(?:[a-z][a-z0-9+.-]*:)?\/\//i.test(path) || path.startsWith("data:");
}

/** Join a base and a path, tolerating a leading slash on either side. */
export function join(base: string, path: string): string {
  if (isAbsolute(path)) return path;
  if (!base) return path;
  return `${base}/${path.replace(/^\/+/, "")}`;
}

/**
 * Base URL for reading media, without a trailing slash.
 *
 * @returns The configured base, or `""` when media is same-origin.
 */
export function mediaBase(): string {
  const buildTime =
    typeof __ZMBC_MEDIA_BASE_URL__ === "string" ? __ZMBC_MEDIA_BASE_URL__ : "";
  return normalise(setting(window.ZMBC_MEDIA_BASE_URL, buildTime));
}

/** Bucket object key of a media URL: its path from the `lowres-stream/`
 *  prefix on, so per-user keys (`lowres-stream/u/<user>/…`) survive. */
export function objectKeyFromUrl(url: string): string {
  const path = decodeURIComponent(new URL(url, location.href).pathname);
  const i = path.indexOf("lowres-stream/");
  return i >= 0 ? path.slice(i) : `lowres-stream/${path.split("/").pop()}`;
}

/**
 * Base URL for links handed to the user after an upload, without a trailing
 * slash. Falls back to {@link mediaBase} so a deployment that serves and links
 * from the same origin only has to configure one variable.
 */
export function linkBase(): string {
  const buildTime =
    typeof __ZMBC_CDN_BASE_URL__ === "string" ? __ZMBC_CDN_BASE_URL__ : "";
  return normalise(setting(window.ZMBC_CDN_BASE_URL, buildTime)) || mediaBase();
}

/**
 * Presigned-POST endpoint for the upload portal.
 *
 * @returns The configured endpoint, or `""` when uploads are not configured.
 */
export function uploadEndpoint(): string {
  const buildTime =
    typeof __ZMBC_S3_UPLOAD_URL__ === "string" ? __ZMBC_S3_UPLOAD_URL__ : "";
  return setting(window.ZMBC_S3_UPLOAD_URL, buildTime);
}

/** Bucket name shown in the upload UI. Cosmetic only. */
export function uploadBucket(): string {
  const buildTime =
    typeof __ZMBC_S3_UPLOAD_BUCKET__ === "string" ? __ZMBC_S3_UPLOAD_BUCKET__ : "";
  return setting(window.ZMBC_S3_UPLOAD_BUCKET, buildTime);
}

/**
 * Bearer token of the presigned-POST relay (`backend/zmbc-s3-presign`),
 * whose write routes require `Authorization: Bearer <PRESIGN_API_TOKEN>`.
 *
 * **Runtime-only, deliberately.** There is no build-time counterpart: a
 * built bundle is served to the public, and a shared secret in it is the
 * one thing the relay's token cannot survive (the token used to be baked in
 * and was removed). A deployment that talks to the relay directly injects
 * `window.ZMBC_S3_UPLOAD_TOKEN` at serve time instead — the local dev stack
 * does it from the dev server's environment (see `devWindowInjection` in
 * `vite.config.ts`), and a self-hosted studio deployment can put the same
 * line in its own `zmbc-config.js`.
 *
 * @returns The token, or `""` when the deployment does not use the relay.
 */
/**
 * Default served-byte budget for a `.zmbc`.
 *
 * Past this the upload page stops treating the lossless file as the delivery
 * copy and produces the AV1 + Opus rendition instead.
 * The value is a product decision — "how large may a served file be?" — so it
 * is configuration, not a codec constant: override it at serve time with
 * `ZMBC_AV1_BUDGET_BYTES`. 200 MiB sits well under the 1 GiB upload cap and
 * above every capture the catalog serves today (the largest is ~52 MB).
 */
export const DEFAULT_AV1_BUDGET_BYTES = 200 * 1024 * 1024;

/** The configured `.zmbc` size budget, in bytes. */
export function av1BudgetBytes(): number {
  const raw = window.ZMBC_AV1_BUDGET_BYTES;
  const parsed = typeof raw === "number" ? raw : Number.parseInt(String(raw ?? ""), 10);
  return Number.isFinite(parsed) && parsed > 0 ? parsed : DEFAULT_AV1_BUDGET_BYTES;
}

/** True for "1" / "true" / "yes" / "on" (case-insensitive, trimmed). */
function isTruthy(raw: string): boolean {
  return ["1", "true", "yes", "on"].includes(raw.trim().toLowerCase());
}

/**
 * Default source-video bitrate above which an upload is encoded as AV1.
 *
 * At and above this the capture carries enough detail that a lossless
 * `.zmbc` stops being worth its served size, so the upload portal encodes
 * the AV1 + Opus rendition instead. Override per deployment with
 * `ZMBC_AV1_THRESHOLD_BPS` — it is a delivery decision, not a codec
 * constant, and a catalog of palette-heavy 8-bit captures may well want a
 * higher threshold than one of 32bpp demos.
 */
export const DEFAULT_AV1_THRESHOLD_BPS = 2_000_000;

/** The configured AV1 selection threshold, in bits per second. */
export function av1ThresholdBps(): number {
  const buildTime =
    typeof __ZMBC_AV1_THRESHOLD_BPS__ === "string" ? __ZMBC_AV1_THRESHOLD_BPS__ : "";
  const runtime = window.ZMBC_AV1_THRESHOLD_BPS;
  const raw = String(runtime ?? "") || buildTime;
  const parsed = Number.parseInt(raw, 10);
  return Number.isFinite(parsed) && parsed > 0 ? parsed : DEFAULT_AV1_THRESHOLD_BPS;
}

/**
 * Whether the upload portal may produce the browser-encoded AV1 + Opus
 * Matroska rendition.
 *
 * **On by default.** A capture whose source video bitrate is at or above
 * {@link av1ThresholdBps} is encoded as AV1 + Opus instead of a lossless
 * `.zmbc`, and a `.zmbc` that still comes out over the served-size budget
 * ({@link av1BudgetBytes}) is replaced by one. A deployment that would rather
 * ship nothing but lossless `.zmbc` turns it off by setting `ZMBC_AV1_ENCODE`
 * to a falsey value (`0`/`false`/`no`/`off`) at serve time
 * (`window.ZMBC_AV1_ENCODE`) or at build time (the env var, see
 * `vite.config.ts`); `upload.ts` then skips the bitrate rule and the encode
 * worker's over-budget switch with it.
 *
 * Whether this browser can actually encode AV1 is a separate question the
 * page asks on its own (`av1EncodeSupported`): no server-side encoder exists,
 * so an unsupported browser refuses the transcode instead of silently
 * producing the `.zmbc` it did not promise.
 */
export function av1EncodeEnabled(): boolean {
  const buildTime =
    typeof __ZMBC_AV1_ENCODE__ === "string" ? __ZMBC_AV1_ENCODE__ : "";
  const raw = setting(window.ZMBC_AV1_ENCODE, buildTime).trim();
  // Unset is the default: the bitrate rule applies. Only an explicit value
  // decides otherwise — "0" off, "1" on.
  return raw === "" ? true : isTruthy(raw);
}

export function s3UploadToken(): string {
  return (window.ZMBC_S3_UPLOAD_TOKEN || "").trim();
}

/**
 * Base URL for the Worker API (catalog, presign, upload-complete).
 * 
 * @returns The configured base, or `""` when not configured (local dev).
 */
export function apiBase(): string {
  const buildTime =
    typeof __ZMBC_API_BASE_URL__ === "string" ? __ZMBC_API_BASE_URL__ : "";
  return normalise(setting(window.ZMBC_API_BASE_URL, buildTime));
}

/**
 * Cloudflare Turnstile site key for the register form. Must match the
 * Worker's `TURNSTILE_SECRET`; set it at BUILD time so scripts/csp.mjs
 * allows challenges.cloudflare.com.
 *
 * @returns The site key, or `""` when no captcha is configured (local dev).
 */
export function turnstileSiteKey(): string {
  const buildTime =
    typeof __ZMBC_TURNSTILE_SITE_KEY__ === "string" ? __ZMBC_TURNSTILE_SITE_KEY__ : "";
  return setting(window.ZMBC_TURNSTILE_SITE_KEY, buildTime);
}

/**
 * Resolve a media path against {@link mediaBase}.
 *
 * With no base configured the path is returned unchanged, so same-origin
 * deployments behave exactly as they did before this indirection existed.
 * Already-absolute paths are passed through untouched.
 *
 * @param path Root-relative media path, e.g. `/lowres-stream/demo.zmbc`.
 */
export function resolveMediaUrl(path: string): string {
  return join(mediaBase(), path);
}

/** Resolve a post-upload link path against {@link linkBase}. */
export function resolveLinkUrl(path: string): string {
  return join(linkBase(), path);
}