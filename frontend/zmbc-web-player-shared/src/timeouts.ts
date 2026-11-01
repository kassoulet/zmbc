/**
 * Shared timeout constants for HTTP fetch calls across the web player.
 *
 * These were previously ad-hoc literals scattered across manifest.ts,
 * upload.ts, and studio.ts. Named constants make the intent clear and
 * allow a single edit to adjust all callers of a given timeout.
 *
 * Values are in milliseconds.
 */

/** Timeout for loading the catalog/manifest JSON from the media server (10s).
 *  The catalog is fetched once on the browse page; a slow server shouldn't
 *  block the UI for longer than this. */
export const TIMEOUT_CATALOG = 10_000;

/** Timeout for fetching a .meta.json sidecar alongside a .zmbc file (5s).
 *  These tiny JSON files (< 1 KiB) should load quickly even on slow
 *  connections — 5s is generous. */
export const TIMEOUT_META_SIDECAR = 5_000;

/** Timeout for a best-effort HEAD request to probe a file's Content-Length
 *  (3s). This is purely informational (used to display file size in the
 *  studio info card) — failing fast is better than blocking the UI. */
export const TIMEOUT_FILE_PROBE = 3_000;

/** Timeout for a presigned POST request to the S3 upload endpoint (15s).
 *  The server needs time to generate the presigned URL and fields; 15s
 *  covers server-side latency without letting the user wait indefinitely. */
export const TIMEOUT_S3_PRESIGNED = 15_000;

/** Timeout for `POST /api/upload-complete` (5 min).
 *
 *  Not a presign: the browser has already PUT the objects at their final keys
 *  and the Worker now validates them there — reading a large rendition's
 *  head, its sidecars and its retained source — before it can write the
 *  catalog row, so this call is seconds while the presign's is instant.
 *  Sharing the 15 s presign budget made a big upload look like an API that
 *  never answered — the browser aborted while the Worker was still working. */
export const TIMEOUT_UPLOAD_COMPLETE = 300_000;

/** Timeout for Pouët API queries (search + prod fetch — 15s). The Pouët
 *  API is an external service that can be slow or rate-limited, so the
 *  timeout is generous. */
export const TIMEOUT_POUET_API = 15_000;
