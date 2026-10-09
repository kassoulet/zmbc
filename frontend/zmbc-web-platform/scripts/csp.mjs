/**
 * Content-Security-Policy construction (F3, OPUS.md 2026-09-28).
 *
 * One source of truth, consumed by three places:
 *  1. `vite.config.ts` — a build plugin injects a `<meta
 *     http-equiv="Content-Security-Policy">` into index.html (works on
 *     hosts that cannot set response headers);
 *  2. `public/_headers` — the literal policy for Cloudflare Pages / Netlify;
 *  3. `examples/self-host/prod/nginx.conf` — the `add_header` for the nginx
 *     deploy path.
 *
 * The policy is deliberately **origin-agnostic**: the SPA talks to whatever
 * media/API/CDN bases the deployment configures at build time, and pinning
 * those origins in three more places would guarantee drift. `default-src
 * 'self'` keeps same-origin media/manifest/Worker-API working everywhere; a
 * deployment that reads media from another origin adds the origin to
 * `img-src`/`media-src`/`connect-src` via `ZMBC_CSP_EXTRA_SOURCES` (a
 * space-separated list of origins) at build time — the meta tag picks it up
 * automatically. Fixed allowances the SPA needs today:
 *  - `wasm-unsafe-eval`: the wasm decoder/encoder instantiate from bytes
 *    (this is NOT `unsafe-eval` — JS eval() stays forbidden);
 *  - the one legacy inline theme script in index.html is pinned by its
 *    SHA-256 script hash (recomputed at build time — the build FAILS if
 *    index.html gains an unhashed inline script);
 *  - `fonts.googleapis.com` / `fonts.gstatic.com` for the display font;
 *  - `blob:` for canvas/AVIF frame handling in the encode path.
 * Pouët production links are plain navigations to a new tab — CSP does not
 * restrict those. API searches hit `api.pouet.net`, which is allowed in
 * connect-src.
 *
 * Cloudflare-injected scripts (F-E, OPUS.md; checked live 2026-10-08):
 *  - Web Analytics automatic injection is an EXTERNAL `<script src=
 *    "https://static.cloudflareinsights.com/beacon.min.js">` reporting to
 *    same-origin `/cdn-cgi/rum` — covered by the script-src origin and
 *    connect-src 'self' (Cloudflare's documented CSP for auto-injection).
 *  - JavaScript Detections (always on under Bot Fight Mode) injects an INLINE
 *    loader carrying a per-request ray id, so no hash can pin it; it then
 *    loads `/cdn-cgi/challenge-platform/scripts/jsd/main.js` ('self').
 *    Cloudflare only supports a CSP *header* nonce (it parses the response
 *    header and stamps the nonce on its snippet; meta-tag nonces are
 *    unsupported). This static SPA has no per-response code to mint a nonce,
 *    a fixed nonce is 'unsafe-inline' in disguise, and the build-injected
 *    meta policy (also enforced) would still block the snippet. DECISION:
 *    script-src stays free of 'unsafe-inline' and nonces; JS detections are
 *    treated as OFF (the snippet is CSP-blocked, one console violation per
 *    page load, no effect on the app). To silence it, turn off Bot Fight
 *    Mode (dashboard: Security → Settings → Bot traffic → "Bot fight mode";
 *    under Super Bot Fight Mode the separate "JS detections" toggle).
 *    Enabling JS detections for real means serving index.html through a
 *    Worker that mints a per-request nonce in the CSP header and drops the
 *    meta policy.
 *  - Challenge / interstitial pages are separate Cloudflare-served responses
 *    with their own headers; this policy does not apply to them. Turnstile is
 *    handled by the `turnstile` option below.
 */

import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { dirname, join } from "node:path";

/** SHA-256 hashes of every inline `<script>` body in index.html, quoted for
 *  CSP. Recomputed on each call so a build fails loudly when index.html
 *  gains an inline script the hash list does not cover. */
export function inlineScriptHashes() {
  const root = join(dirname(fileURLToPath(import.meta.url)), "..");
  const html = readFileSync(join(root, "index.html"), "utf8");
  const hashes = [];
  const re = /<script>([\s\S]*?)<\/script>/g;
  let m;
  while ((m = re.exec(html)) !== null) {
    const sha = createHash("sha256").update(m[1], "utf8").digest("base64");
    hashes.push(`'sha256-${sha}'`);
  }
  return hashes;
}

/** Base-URL settings whose origins the SPA fetches from — allowed
 *  automatically so a configured API/media origin can never be CSP-blocked. */
const BASE_URL_VARS = [
  "ZMBC_MEDIA_BASE_URL",
  "ZMBC_CDN_BASE_URL",
  "ZMBC_API_BASE_URL",
  "ZMBC_S3_UPLOAD_URL",
];

/** Extra origins from the environment: ZMBC_CSP_EXTRA_SOURCES (space
 *  separated) plus the origin of every configured base URL, deduplicated. */
export function extraSourcesFromEnv(env = process.env) {
  const raw = (env && env.ZMBC_CSP_EXTRA_SOURCES) || "";
  const sources = raw.split(/\s+/).filter(Boolean);
  for (const name of BASE_URL_VARS) {
    try {
      sources.push(new URL(env[name]).origin);
    } catch {} // unset, empty or relative → same-origin, nothing to add
  }
  return [...new Set(sources)];
}

/** Cloudflare Turnstile (S4 register captcha): its script and its iframe. */
const TURNSTILE = "https://challenges.cloudflare.com";

/**
 * The policy directive string. `extraSources` carries deployment-specific
 * media/API origins into `img-src`, `media-src` and `connect-src`;
 * `turnstile` (a site key is configured) allows the Turnstile script and
 * frame — off by default, so the static `_headers`/nginx literals stay as is.
 */
export function buildCsp(extraSources = [], { turnstile = false } = {}) {
  const extra = extraSources
    .flatMap((s) => s.trim().split(/\s+/))
    .filter(Boolean)
    .join(" ");
  const img = ["'self'", "data:", "blob:", extra].filter(Boolean).join(" ");
  const media = ["'self'", "blob:", extra].filter(Boolean).join(" ");
  const connect = ["'self'", "blob:", "wasm:", "https://api.pouet.net", extra].filter(Boolean).join(" ");
  return [
    "default-src 'self'",
    // `wasm-unsafe-eval` allows WebAssembly.instantiate from bytes only —
    // JS eval()/new Function() remain forbidden.
    // Inline scripts are pinned by SHA-256 hashes (index.html theme script);
    // never 'unsafe-inline' or a nonce (see the Cloudflare note above).
    // static.cloudflareinsights.com: the Web Analytics beacon (external).
    `script-src 'self' 'wasm-unsafe-eval' https://static.cloudflareinsights.com ${inlineScriptHashes().join(" ")}${turnstile ? ` ${TURNSTILE}` : ""}`,
    // Vite's theme handling and the framework's own inline style attributes
    // need 'unsafe-inline'; remote stylesheets stay pinned to Google Fonts.
    "style-src 'self' 'unsafe-inline' https://fonts.googleapis.com",
    "font-src 'self' https://fonts.gstatic.com",
    `img-src ${img}`,
    `media-src ${media}`,
    `connect-src ${connect}`,
    "object-src 'none'",
    "base-uri 'none'",
    "form-action 'self'",
    "frame-ancestors 'self'",
    ...(turnstile ? [`frame-src 'self' ${TURNSTILE}`] : []),
  ].join("; ");
}

/** The complete policy using origins from the process environment. */
export function cspFromEnv(env = process.env) {
  return buildCsp(extraSourcesFromEnv(env), { turnstile: Boolean(env && env.ZMBC_TURNSTILE_SITE_KEY) });
}
