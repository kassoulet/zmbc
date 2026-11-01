import fs from    "fs";
import { buildCsp, cspFromEnv } from "./scripts/csp.mjs";
import path from "path";
import { execSync } from "child_process";
import { fileURLToPath } from "url";
import { defineConfig, searchForWorkspaceRoot, type Plugin } from "vite";

// ── Default site title ──────────────────────────────────────────────────
// Set a default for VITE_SITE_TITLE so HTML env var replacement (%VITE_SITE_TITLE%)
// works even without a .env file. Downstream operators override via .env or
// env var. Must be set on process.env for Vite's HTML plugin, AND via define
// for TypeScript import.meta.env resolution.
const SITE_TITLE_DEFAULT = "lowres.stream";
process.env.VITE_SITE_TITLE = process.env.VITE_SITE_TITLE || SITE_TITLE_DEFAULT;
const MEDIA_BUCKET = process.env.MEDIA_BUCKET || "media.lowres.stream";
const OBJECT_KEY_PREFIX = process.env.OBJECT_KEY_PREFIX || "lowres-stream/";

const __dirname = fileURLToPath(new URL(".", import.meta.url));

// ── Virtual module: component versions ─────────────────────────────────
// Scans Cargo.toml, package.json, and WASM binaries at build time so the
// About page table stays in sync without manual updates.

const VERSION_MODULE_ID = "virtual:zmbc-versions";
const RESOLVED_VERSION_MODULE = "\0" + VERSION_MODULE_ID;

function readVersion(filePath: string): string {
  try {
    const content = fs.readFileSync(filePath, "utf-8");
    const match = content.match(/^version\s*=\s*"([^"]+)"/m);
    if (match) return match[1];
    // Try JSON format (package.json)
    const pkg = JSON.parse(content);
    return pkg.version || "?";
  } catch {
    return "?";
  }
}

function fileSizeKB(filePath: string): string | null {
  try {
    const st = fs.statSync(filePath);
    if (!st.isFile()) return null;
    const kb = st.size / 1024;
    if (kb < 1) return `${Math.round(st.size)} B`;
    if (kb < 1024) return `${kb < 10 ? kb.toFixed(1) : Math.round(kb)} KB`;
    return `${(kb / 1024).toFixed(1)} MB`;
  } catch {
    return null;
  }
}

/**
 * Current git commit hash (short form) of the checked-out tree, or "" when
 * not available (e.g. building from a source tarball without .git). Baked in
 * at build time so the About page can show which commit the deployed bundle
 * was built from.
 */
function gitCommitHash(): string {
  try {
    const hash = execSync("git rev-parse --short HEAD", {
      cwd: path.resolve(__dirname, "..", ".."),
      stdio: ["ignore", "pipe", "ignore"],
      encoding: "utf-8",
    }).trim();
    return hash || "";
  } catch {
    return "";
  }
}

/**
 * HTTPS URL of the git remote's repository (e.g. https://github.com/org/repo),
 * or "" when it cannot be determined. Used to link the About-page commit hash
 * to its commit page; derived from git so forks build a link to their own
 * repo. Returns "" for non-github remotes or missing remotes.
 */
function gitRepoUrl(): string {
  try {
    const remote = execSync("git config --get remote.origin.url", {
      cwd: path.resolve(__dirname, "..", ".."),
      stdio: ["ignore", "pipe", "ignore"],
      encoding: "utf-8",
    }).trim();
    if (!remote) return "";
    // scp-like syntax: git@github.com:org/repo.git
    const scp = remote.match(/^git@([^:]+):(.+?)(?:\.git)?$/);
    if (scp) return `https://${scp[1]}/${scp[2]}`;
    // https syntax: https://github.com/org/repo.git
    const https = remote.match(/^https?:\/\/([^/]+)\/(.+?)(?:\.git)?$/);
    if (https) return `https://${https[1]}/${https[2]}`;
    return "";
  } catch {
    return "";
  }
}

function versionsPlugin(): Plugin {
  return {
    name: "zmbc-versions",
    resolveId(id) {
      if (id === VERSION_MODULE_ID) return RESOLVED_VERSION_MODULE;
    },
    load(id) {
      if (id !== RESOLVED_VERSION_MODULE) return;

      const ROOT = path.resolve(__dirname, "..", "..");

      // Read versions of the WASM components only.
      const decWasmVer = readVersion(path.join(ROOT, "crates", "zmbc-decoder-wasm", "Cargo.toml"));
      const encWasmVer = readVersion(path.join(ROOT, "crates", "zmbc-encoder-wasm", "Cargo.toml"));

      // WASM binary sizes
      const decWasmSize = fileSizeKB(path.join(__dirname, "pkg", "zmbc_decoder_wasm_bg.wasm"));
      const decJsSize = fileSizeKB(path.join(__dirname, "pkg", "zmbc_decoder_wasm.js"));
      const encWasmSize = fileSizeKB(path.join(__dirname, "pkg-encoder", "zmbc_encoder_wasm_bg.wasm"));
      const encJsSize = fileSizeKB(path.join(__dirname, "pkg-encoder", "zmbc_encoder_wasm.js"));

      // Build component rows — only the WASM components shipped in the
      // bundle (the decoder and encoder). The desktop player, CLI encoder and
      // other workspace crates are not part of this app; their versions are
      // tracked by the repo git hash below.
      const rows = [
        { name: "zmbc-decoder-wasm", version: decWasmVer, size: decWasmSize ?? "—" },
        { name: "zmbc-encoder-wasm", version: encWasmVer, size: encWasmSize ?? "—" },
      ];

      // Build note string for WASM binaries
      const notes = [];
      if (decWasmSize && decJsSize) {
        notes.push(`WASM decoder: ${decWasmSize} binary + ${decJsSize} JS glue`);
      } else if (decWasmSize) {
        notes.push(`WASM decoder: ${decWasmSize}`);
      }
      if (encWasmSize && encJsSize) {
        notes.push(`Encoder: ${encWasmSize} binary + ${encJsSize} JS glue`);
      } else if (encWasmSize) {
        notes.push(`Encoder: ${encWasmSize}`);
      }
      const versionNotes = notes.length > 0 ? notes.join(" · ") : "";
      const gitCommit = gitCommitHash();
      // Read version from package.json
      const pkgVersion = readVersion(path.join(__dirname, "package.json"));
      // Commit page URL, empty when the commit or repo can't be resolved.
      const gitCommitUrl =
        gitCommit && gitRepoUrl() ? `${gitRepoUrl()}/commit/${gitCommit}` : "";

      return `
export const components = ${JSON.stringify(rows)};
export const versionNotes = ${JSON.stringify(versionNotes)};
export const gitCommit = ${JSON.stringify(gitCommit)};
export const gitCommitUrl = ${JSON.stringify(gitCommitUrl)};
export const appVersion = ${JSON.stringify(pkgVersion)};
`;
    },
  };
}

// ── Dev-only: mirror the production runtime-injection contract ─────────
// Vite ≥8 does NOT apply `define` to the dev client environment
// (vite:define's transform skips `consumer === "client"`), so the
// `__ZMBC_*__` identifiers below stay literal in dev and media-base.ts
// falls through to `window.ZMBC_*`. That mirrors the production contract
// exactly — runtime injection (a `<script>` block / config.js at serve
// time) checked FIRST by the accessors — so emit those window globals
// from the env vars present when the dev server starts. Only vars that
// are actually set are injected (ZMBC_MEDIA_BASE_URL stays unset in dev:
// media is same-origin through the proxy below).
/**
 * Inject a `<meta http-equiv="Content-Security-Policy">`
 * into index.html at build time. The policy string comes from
 * scripts/csp.mjs (single source of truth, shared with `_headers` and the
 * nginx config); deployment-specific media/API origins come in through
 * ZMBC_CSP_EXTRA_SOURCES. A meta CSP applies to documents served from hosts
 * that cannot set headers; where a real header is also sent the header wins
 * (browsers enforce the stricter intersection... actually the meta is
 * ignored when a header exists, so keep the two in sync — see _headers).
 */
function cspMetaTag(): Plugin {
  return {
    name: "zmbc-csp-meta",
    transformIndexHtml: {
      order: "pre",
      handler(html) {
        const policy = cspFromEnv();
        const QUOTE_REPLACEMENT = "&quot;";
        const escaped = policy.replace(/"/g, QUOTE_REPLACEMENT);
        const tag = `<meta http-equiv="Content-Security-Policy" content="${escaped}">`;
        return html.replace("<head>", "<head>\n    " + tag);
      },
    },
  };
}

/** Generate _headers file for Cloudflare Pages / Netlify with the same CSP. */
function generateHeadersFile(): Plugin {
  let outDir = "";
  return {
    name: "zmbc-headers-file",
    apply: "build",
    configResolved(config) {
      // Honour `--outDir` / `build.outDir` instead of assuming `dist`.
      outDir = path.resolve(config.root, config.build.outDir);
    },
    closeBundle() {
      const policy = cspFromEnv();
      const headers = `# Response headers for static hosts that read a \`_headers\` file
# (Cloudflare Pages, Netlify). Other hosts ignore this file — configure the
# equivalent there, or serve the SPA behind the reverse proxy in
# \`examples/self-host/prod/nginx.conf\`, which already sets these.
#
# Keep this in sync with the \`add_header\` block in that nginx config.

/*
  Strict-Transport-Security: max-age=63072000; includeSubDomains; preload
  # SAMEORIGIN (not DENY): the ZMBC landing page (GitHub Pages site, ZMBC_LANDING
  # mode) embeds the web player + encoder as same-origin iframes — DENY would
  # block them on hosts that honour _headers (Cloudflare Pages, Netlify).
  X-Frame-Options: SAMEORIGIN
  X-Content-Type-Options: nosniff
  Referrer-Policy: strict-origin-when-cross-origin
  Permissions-Policy: camera=(), microphone=(), geolocation=()
  # The policy is generated by
  # frontend/zmbc-web-platform/scripts/csp.mjs (build-time inline-script
  # hashing; ZMBC_CSP_EXTRA_SOURCES adds media/API origins). Deployments
  # serving from hosts that honour this file must keep this literal in sync
  # with the meta tag the build injects and with the nginx add_header. The
  # build injects the meta into index.html everywhere, so where this header is
  # honoured BOTH policies are enforced (a resource must pass each) — they are
  # the same string, so neither loosens or tightens the other. One policy,
  # two delivery mechanisms. Cloudflare JS detections stay CSP-blocked by
  # design — see scripts/csp.mjs.
  Content-Security-Policy: ${policy}

# Vite emits content-hashed filenames under /assets, so they can be cached
# indefinitely. Everything else (index.html, the manifest placeholder) must be
# revalidated or a deploy would not be visible until caches expire.
/assets/*
  Cache-Control: public, max-age=31536000, immutable

# .zmbc payloads are write-once, and the player fetches them as many small
# HTTP Range requests — without an explicit lifetime every seek back into an
# already-played GOP is a fresh origin round-trip. Covers any .zmbc shipped in
# the build output (e.g. public/data/demo.zmbc). Test fixtures are pruned from
# the deploy artifact (see .github/workflows/deploy-web-platform.yml).
#
# NOTE: media for a real deployment is served from the media bucket/CDN, NOT by
# this host, so this rule does not reach it. Set the equivalent there — as S3
# object metadata (\`--cache-control\` at upload) or a CDN cache rule. The nginx
# deploy path sets it in the \`map \$uri \$media_cache_control\` block in
# examples/self-host/{prod,staging}/nginx.conf; keep the three in sync.
/*.zmbc
  Cache-Control: public, max-age=31536000, immutable

`;
      fs.writeFileSync(path.join(outDir, "_headers"), headers);
    },
  };
}

function devWindowInjection(): Plugin {
  // Dev equivalent of buildWindowInjection(): Vite ≥8 does not apply `define`
  // to the dev client, so the `__ZMBC_*__` identifiers stay literal and
  // src/media-base.ts reads these `window.ZMBC_*` globals instead. Only vars
  // that are actually set are injected.
  //
  // ZMBC_API_BASE_URL is optional: unset, the API is same-origin (the proxy
  // below forwards /api to the Worker); set (e.g. http://localhost:8787 for a
  // local `wrangler dev`), the SPA talks to that origin instead. Either way the
  // Worker's database is the catalog (see `loadManifest` in src/manifest.ts).
  //
  // ZMBC_S3_UPLOAD_TOKEN is the one key here that a BUILT bundle must never
  // carry (a shared secret served to the public is exactly what the relay's
  // token was removed for), so it is injected in dev only — which is all the
  // local stack needs: the dev server posts to the local relay, whose
  // PRESIGN_API_TOKEN is the same dev value `up.sh` exports. The production
  // build's `buildWindowInjection` deliberately leaves it out.
  const assigns: string[] = [];
  for (const key of [
    "ZMBC_S3_UPLOAD_URL",
    "ZMBC_S3_UPLOAD_TOKEN",
    "ZMBC_MEDIA_BASE_URL",
    "ZMBC_CDN_BASE_URL",
    "ZMBC_API_BASE_URL",
    "ZMBC_TURNSTILE_SITE_KEY",
    "ZMBC_AV1_ENCODE",
    "ZMBC_AV1_THRESHOLD_BPS",
  ] as const) {
    const value = process.env[key];
    if (value) assigns.push(`window.${key} = ${JSON.stringify(value)};`);
  }
  // Same-origin API in dev: the Vite proxy below forwards /api to the local
  // Worker, so the session cookie is first-party even when the page is opened
  // through a different host alias than PUBLIC_HOST (e.g. localhost instead
  // of the LAN name). An explicit ZMBC_API_BASE_URL still wins.
  if (process.env.ZMBC_API_PROXY_TARGET && !process.env.ZMBC_API_BASE_URL) {
    assigns.push(`window.ZMBC_API_BASE_URL = window.location.origin;`);
  }
  if (assigns.length === 0) return { name: "zmbc-dev-config" };
  return {
    name: "zmbc-dev-config",
    apply: "serve",
    transformIndexHtml: {
      order: "pre",
      handler() {
        return [
          {
            tag: "script",
            children: assigns.join("\n"),
            injectTo: "head-prepend",
          },
        ];
      },
    },
  };
}

function buildWindowInjection(): Plugin {
  const assigns: string[] = [];
  for (const key of [
    "ZMBC_S3_UPLOAD_URL",
    "ZMBC_MEDIA_BASE_URL",
    "ZMBC_CDN_BASE_URL",
    "ZMBC_API_BASE_URL",
    "ZMBC_TURNSTILE_SITE_KEY",
  ] as const) {
    const value = process.env[key];
    if (value) assigns.push(`window.${key} = ${JSON.stringify(value)};`);
  }
  // No explicit API base means same-origin `/api` (docs/DOWNSTREAM.md §5.2) —
  // a Pages Function, a reverse proxy, or `vite preview` in the local stack.
  // The dev server always did this (`devWindowInjection`); a build emitted
  // nothing, so the built app had no API base at all and sign-in threw "API
  // base not configured". Resolved at load time, so it follows whichever host
  // alias the page was opened through and the session cookie stays
  // first-party.
  if (!process.env.ZMBC_API_BASE_URL) {
    assigns.push("window.ZMBC_API_BASE_URL = window.location.origin;");
  }
  if (assigns.length === 0) return { name: "zmbc-build-config" };
  // External file, not an inline <script>: the CSP pins inline scripts by
  // SHA-256 of index.html's source, so a build-injected inline script is blocked.
  return {
    name: "zmbc-build-config",
    apply: "build",
    generateBundle() {
      this.emitFile({ type: "asset", fileName: "zmbc-config.js", source: assigns.join("\n") + "\n" });
    },
    transformIndexHtml: {
      order: "pre",
      handler() {
        // Absolute under the root base: a relative `./zmbc-config.js` from a
        // nested route fetched `/admin/zmbc-config.js`, which the SPA fallback
        // answers with index.html.
        return [{ tag: "script", attrs: { src: `${BASE}zmbc-config.js` }, injectTo: "head-prepend" }];
      },
    },
  };
}

/** True for the same values `src/features.ts` accepts ("1"/"true"/"yes"/"on"). */
const truthy = (raw: string | undefined): boolean =>
  ["1", "true", "yes", "on"].includes((raw || "").trim().toLowerCase());

/**
 * Where the built app is served from.
 *
 * The deployable SPA is served from its domain root, so its asset URLs must be
 * absolute: with a relative base, `index.html` answered for a two-segment route
 * (`/admin/video?key=…`) resolves `assets/…` *under that route*, the static
 * host answers those with its SPA fallback (`/* → index.html`), and the module
 * script is refused as `text/html` — the app never boots and the page is
 * blank while every single-segment route works.
 *
 * The GitHub Pages landing site is the exception: it is served from a subpath
 * (`/zmbc/`), and it used to get a relative base (`./`). That kept its assets
 * working but left the router with no prefix to work with — `routeBase()`
 * reads "" from a relative base — so every link the page rendered (`/player`,
 * `/encode`) escaped to the domain root and any route but the served document
 * fell through to the gallery. The landing build now derives its prefix from
 * the Pages repository and uses it like any other subpath deployment.
 * `ZMBC_BASE` overrides both.
 */
const BASE = process.env.ZMBC_BASE || (truthy(process.env.ZMBC_LANDING) ? pagesSiteBase() : "/");

/**
 * The subpath this build is deployed to on GitHub Pages.
 *
 * A Pages project site lives at `https://<owner>.github.io/<repo>/`, so the
 * repository name IS the mount path: `/zmbc/` here. `GITHUB_REPOSITORY`
 * (`owner/repo`) is set in Actions; a landing build run locally falls back to
 * the git remote, and a `<owner>.github.io` user site is served from the root.
 */
function pagesSiteBase(): string {
  const fromEnv = (process.env.GITHUB_REPOSITORY || "").split("/")[1] || "";
  const fromRemote = gitRepoUrl().split("/").filter(Boolean).pop() || "";
  const repo = fromEnv || fromRemote;
  if (!repo || repo.toLowerCase().endsWith(".github.io")) return "/";
  return `/${repo}/`;
}

function guardMediaBaseUrl(): Plugin {
  return {
    name: "zmbc-guard-media-base",
    apply: "build",
    configResolved() {
      const isCI = process.env.CI === "true" || process.env.GITHUB_ACTIONS === "true";
      if (!process.env.ZMBC_MEDIA_BASE_URL && isCI) {
        throw new Error(
          "ZMBC_MEDIA_BASE_URL is not set. A static-host deploy has no reverse proxy, " +
          "so the SPA cannot reach the media bucket and would fall back to the placeholder " +
          "manifest bundled in public/. Set the environment variable to the public base URL " +
          "of your media bucket (see docs/DOWNSTREAM.md §5)."
        );
      }
    },
  };
}

// ── Hostnames and proxy rules, shared by `serve` and `preview` ─────────
//
// `vite preview` serves the BUILT bundle, which is how the local stack runs
// the app (up.sh): nothing is watched, so the page only changes when the
// launcher restarts. The built page needs exactly the same origins as the dev
// server — `/api` proxied to the local Worker (same-origin, so the session
// cookie stays first-party) and the media bucket paths — otherwise uploads
// and playback would work in `npm run dev` and 404 under up.sh.
const ALLOWED_HOSTS = (process.env.ZMBC_DEV_ALLOWED_HOSTS ?? "")
  .split(",")
  .map((h) => h.trim())
  .filter(Boolean);

const LOCAL_PROXY = {
  // The Worker API is same-origin. up.sh exports the target; a standalone
  // `npm run dev` talks to wrangler's default port. Keeping the API on the
  // page's origin makes the session cookie first-party (SameSite=Strict)
  // whichever host alias the page was opened through.
  "/api": {
    target: process.env.ZMBC_API_PROXY_TARGET || "http://localhost:8787",
    changeOrigin: true,
  },
  // Media (.zmbc, .mkv, thumbnails) is served by the object store the dev
  // stack runs (RustFS) — the same bucket uploads land in, as in
  // production where it comes from R2. Path-style, like the /data rule
  // below: the bucket name goes in front of the object key. The prefix is
  // configurable via OBJECT_KEY_PREFIX (default "lowres-stream/").
  [`/${OBJECT_KEY_PREFIX.replace(/\/$/, "")}`]: {
    target: process.env.ZMBC_MEDIA_PROXY_TARGET || "http://localhost:9000",
    changeOrigin: true,
    rewrite: (path: string) => `/${MEDIA_BUCKET}${path}`,
  },
  "/data": {
    target: "http://localhost:9000",
    changeOrigin: true,
    rewrite: (path: string) => path.replace(/^\/data/, `/${MEDIA_BUCKET}/data`),
  },
};

export default defineConfig({
  define: {
    "import.meta.env.VITE_SITE_TITLE":
      JSON.stringify(process.env.VITE_SITE_TITLE),
    // Build-time deployment config, read through src/media-base.ts.
    //
    // These are deliberately NOT defined as `window.ZMBC_*`: `define` is a
    // text substitution, so defining the window expression would replace
    // every read of it with a literal and make runtime injection (a
    // `<script>` block or config.js at serve time) a silent no-op. The
    // accessors in media-base.ts check `window.*` first, then fall back to
    // these.
    //
    // NOTE: vite ≥8 does not apply `define` to the dev client — see
    // devWindowInjection() above for the dev equivalent.
    //
    // ZMBC_MEDIA_BASE_URL is the base for reading media. Empty = same-origin
    // (reverse proxy, or the dev-server proxy configured below). Set it when
    // deploying to a static host with no proxy hop, e.g.
    // ZMBC_MEDIA_BASE_URL=https://media.example.org.
    __ZMBC_S3_UPLOAD_URL__:
      JSON.stringify(process.env.ZMBC_S3_UPLOAD_URL || ""),
    __ZMBC_S3_UPLOAD_BUCKET__:
      JSON.stringify(process.env.ZMBC_S3_UPLOAD_BUCKET || ""),
    __ZMBC_CDN_BASE_URL__:
      JSON.stringify(process.env.ZMBC_CDN_BASE_URL || ""),
    __ZMBC_API_BASE_URL__:
      JSON.stringify(process.env.ZMBC_API_BASE_URL || ""),
    __ZMBC_MEDIA_BASE_URL__:
      JSON.stringify(process.env.ZMBC_MEDIA_BASE_URL || ""),
    // Cloudflare Turnstile site key for the register form; also turns
    // on the challenges.cloudflare.com CSP allowance (scripts/csp.mjs).
    __ZMBC_TURNSTILE_SITE_KEY__:
      JSON.stringify(process.env.ZMBC_TURNSTILE_SITE_KEY || ""),
    // Browser AV1 encoding for the upload portal, read through
    // src/media-base.ts (av1EncodeEnabled). On unless set to a falsey value;
    // the source-bitrate threshold below decides which captures use it.
    __ZMBC_AV1_ENCODE__:
      JSON.stringify(process.env.ZMBC_AV1_ENCODE || ""),
    // Source-video bitrate at/above which an upload is encoded as AV1, read
    // through src/media-base.ts (av1ThresholdBps). Unset = 2 Mbps.
    __ZMBC_AV1_THRESHOLD_BPS__:
      JSON.stringify(process.env.ZMBC_AV1_THRESHOLD_BPS || ""),
    // Debug logging, read through src/debug.ts (dbg). A built bundle drops
    // the `[encode-worker]`/`[upload]`/`[av1]` trace unless this is truthy
    // ("1"/"true"/"yes"/"on"), which is what a transcode that stalls needs.
    // It is a `define` rather than a `window` global so the encode Web Worker
    // gets it too — a worker has no localStorage to opt in with. Production
    // builds leave it unset; runtime opt-in still works (localStorage
    // `zmbc-debug`).
    __ZMBC_DEBUG__:
      JSON.stringify(process.env.ZMBC_DEBUG || ""),
    // Default/forced transcode settings, read through src/transcode-config.ts.
    // Each is an optional JSON string, e.g.
    //   ZMBC_TRANSCODE_DEFAULTS='{"compression":"zstd","zstdLevel":19,"gopSize":255}'
    //   ZMBC_TRANSCODE_FORCED='{"compression":"zstd","zstdLevel":19}'
    // When any forced setting is present the transcode settings UI is hidden.
    __ZMBC_TRANSCODE_DEFAULTS__:
      JSON.stringify(process.env.ZMBC_TRANSCODE_DEFAULTS || ""),
    __ZMBC_TRANSCODE_FORCED__:
      JSON.stringify(process.env.ZMBC_TRANSCODE_FORCED || ""),
    // Studio install editor identity (JSON), read through src/auth.ts
    // (configuredStudioEditor). Set ONLY in the studio deployment
    // (deploy/studio ZMBC_STUDIO_EDITOR): auto-logs the studio in as that
    // SceneID user and stamps edited_by on saved .meta.json sidecars.
    // Empty everywhere else = existing sign-in flow, no attribution.
    __ZMBC_STUDIO_EDITOR__:
      JSON.stringify(process.env.ZMBC_STUDIO_EDITOR || ""),
    // Feature flags, read through src/features.ts. Each is an opt-OUT:
    // set the env var to a truthy value ("1"/"true"/"yes"/"on") to
    // disable the feature; unset keeps it enabled. Runtime overrides via
    // window.ZMBC_DISABLE_* (see features.ts).
    __ZMBC_DISABLE_CRT__:
      JSON.stringify(process.env.ZMBC_DISABLE_CRT || ""),
    __ZMBC_DISABLE_UPLOAD__:
      JSON.stringify(process.env.ZMBC_DISABLE_UPLOAD || ""),
    __ZMBC_DISABLE_STUDIO__:
      JSON.stringify(process.env.ZMBC_DISABLE_STUDIO || ""),
    // Landing mode (opt-IN): set to a truthy value to make the default `#/`
    // route render the ZMBC presentation page instead of the browse gallery
    // (GitHub Pages site). Read through src/features.ts isLandingMode().
    __ZMBC_LANDING__:
      JSON.stringify(process.env.ZMBC_LANDING || ""),
    // The mount path, read through src/router.ts (routeBase): a build served
    // from a subpath needs its prefix stripped before a route can match, and
    // its links need it put back. Runtime `window.ZMBC_BASE` wins, so one
    // bundle can be mounted at either root or subpath.
    __ZMBC_BASE__:
      JSON.stringify(BASE),
  },
  plugins: [versionsPlugin(), cspMetaTag(), generateHeadersFile(), devWindowInjection(), buildWindowInjection(), guardMediaBaseUrl()],
  // Root-absolute except for the landing build — see `BASE` above.
  base: BASE,
  build: {
    target: "es2022",
  },
  optimizeDeps: {
    exclude: ["zmbc-decoder-wasm", "zmbc-encoder-wasm", "zmbc-web-player-shared"],
  },
  server: {
    // The shared player package is a sibling directory. Its worker entry
    // (`av1-wasm-decoder.worker.ts`) is fetched by URL straight from the
    // browser, not through the module graph, so Vite would 403 it.
    fs: {
      allow: [searchForWorkspaceRoot(process.cwd()), path.resolve(__dirname, "..", "zmbc-web-player-shared")],
    },
    // Hostnames the dev server answers to, beyond localhost and any IP
    // address (Vite always allows those). Set this to reach the stack by a
    // LAN/mDNS name; comma-separated. Example: ZMBC_DEV_ALLOWED_HOSTS=zen.local
    allowedHosts: ALLOWED_HOSTS,
    // Use polling instead of native file watching to avoid ENOSPC
    // (inotify watcher limit) on systems with many watched files.
    watch: {
      usePolling: true,
      interval: 1000,
    },
    proxy: LOCAL_PROXY,
  },
  preview: {
    // The built app, as the local stack serves it: no watcher, no HMR, and the
    // same origins the dev server proxies so /api and the media bucket keep
    // working.
    allowedHosts: ALLOWED_HOSTS,
    proxy: LOCAL_PROXY,
  },
  resolve: {
    alias: {
      "zmbc-decoder-wasm": path.resolve(
        __dirname,
        "pkg",
        "zmbc_decoder_wasm.js",
      ),
      "zmbc-encoder-wasm": path.resolve(
        __dirname,
        "pkg-encoder",
        "zmbc_encoder_wasm.js",
      ),
      "zmbc-web-player-shared": path.resolve(
        __dirname,
        "..",
        "zmbc-web-player-shared",
        "src",
      ),
    },
  },
  test: {
    // Exclude Playwright E2E tests from vitest.
    exclude: ["**/*.spec.ts", "node_modules/**"],
  },
});
