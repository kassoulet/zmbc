# Fork & Deploy Guide

> **Audience:** engineers who want to fork this repo and run their own `.zmbc`
> video archive with their own branding, storage and content.

The supported deployment is **Cloudflare**, the same stack the upstream
[lowres.stream](https://lowres.stream) site runs on:

| Piece | Cloudflare product | Deployed by |
|---|---|---|
| Media (`.zmbc`, thumbgrids, manifest) | **R2** bucket with a public custom domain | you upload; the Worker writes user uploads |
| API (catalog, auth, upload presign/validation, admin) | **Worker** (`worker-ts/`) + **D1** | `wrangler deploy` (§5.2) |
| Web player (static SPA) | **Pages** | `wrangler pages deploy` (§5.3) |

Nothing in the player is Cloudflare-specific: any S3-compatible store and any
static host work for media and the SPA. A self-hosted nginx + containers setup
is provided as a **community example** in
[`examples/self-host/`](../examples/self-host/README.md) (not built or tested
by CI). The upstream site's operator tooling (catalog maintenance, digests,
backups) is not part of this repo, and neither is any deployment: the repo
ships templates, and you keep your filled-in configuration, secrets and deploy
pipeline in a repository of your own (§5).

---

## 1. Fork & Clone

```bash
git clone https://github.com/YOUR_USER/zmbc.git my-zmbc-site
cd my-zmbc-site
cargo build --release --workspace

cd frontend/zmbc-web-platform
npm run build:wasm && npm run build:wasm-encoder   # before npm install: pkg/ dirs are file: deps
npm install
```

Prerequisites (Rust toolchain, wasm-pack, Node, ffmpeg for non-DOSBox
sources, Linux `-dev` packages): see [`DEPS.md`](DEPS.md).
`scripts/dev/setup.sh` checks and installs them on Debian/Ubuntu.

### 1.1 Local Dev Quick Start

```bash
bash scripts/dev/up.sh
```

Starts a local stack with dummy credentials:

- **RustFS** (S3-compatible store) on `localhost:9000`, console on `:9001`
- **Encode farm** on `localhost:8000`
- **Presign relay** on `localhost:8001`
- **Web player** (Vite, hot reload) on `localhost:5173`

It rebuilds the WASM packages first, creates the media and upload buckets
(override with `MEDIA_BUCKET` / `UPLOAD_BUCKET`), and stops everything on
`Ctrl+C`. See the script header for options.

To run the Worker locally against the dev SPA:

```bash
cd worker-ts
node scripts/dev-seed-admin.mjs                     # local D1: migrations + an admin account
npx wrangler dev --var ENVIRONMENT:development      # then, on :8787
```

`ENVIRONMENT=development` adds the `localhost:5173` origins to the Worker's
CORS/origin allowlist; they are never valid otherwise. Point the SPA at it
with `ZMBC_API_BASE_URL=http://localhost:8787` (set it before `npm run dev` —
`vite.config.ts` injects it as a runtime `window.ZMBC_*` global).

`dev-seed-admin.mjs` applies the migrations to the local SQLite database
`wrangler dev` uses and upserts one `admin = 1` account (`dev@lowres.test` /
`devpassword` by default, overridable with `DEV_ADMIN_*` env vars), so a fresh
local API has somebody to log in as — the alternative is a hand-run
`wrangler d1 execute --remote` against production. It writes nothing outside
`worker-ts/.wrangler/` and `worker-ts/.dev.vars` (both gitignored; the latter
only if missing, with a random dev-only `JWT_SECRET`).

The database is the catalog: the SPA always reads `GET /api/catalog` (the
Worker's D1) and never a `manifest.json`. Uploads go through the Worker too
(`POST /api/presign-upload` → PUT → `/api/upload-complete`, which writes the
catalog row), so an uploaded video is listed in browse as soon as it is
accepted.

Objects live in the bucket in both cases. Production signs the browser's PUT
against Cloudflare R2 through the bound bucket; local development points the
same code at an S3-compatible server (`worker-ts/src/s3.ts`) — the dev stack's
RustFS — so `presign-upload`, `upload-complete`, admin deletes and the report
sweep all read and write that bucket. Give `wrangler dev`
`ENVIRONMENT=development` plus `R2_ENDPOINT`, `R2_BUCKET_NAME`,
`R2_ACCESS_KEY_ID` and `R2_SECRET_ACCESS_KEY`;
without them uploads answer `503`, since there is no local store to fall back
on. The dev server proxies `/lowres-stream/*` to that bucket for playback.

---

## 2. Configuration

### 2.1 What a deployment must configure

The Wrangler files are **templates**: every value marked `EXAMPLE` names a
resource of your own account. Keep your filled-in copies in your deployment
repository (they name your resources) and lay them over the checkout at deploy
time (§5):

| File | What to change |
|---|---|
| `worker-ts/wrangler.toml` | Worker `name`; `[[r2_buckets]] bucket_name`; `[[d1_databases]] database_name` + `database_id`; `[vars]` `R2_ENDPOINT` (your account's `https://<account>.r2.cloudflarestorage.com`), `R2_BUCKET_NAME`, `R2_PUBLIC_URL`, and `ALLOWED_ORIGINS` — your site's origin(s), comma-separated. Cookie auth and CORS are refused for any other origin; unset refuses them all |
| `worker-ts/src/report.ts` | Digest sender name/domain (or set `DIGEST_FROM`) |
| `worker-ts/backfill/wrangler.toml` | The same D1 and R2 values, if you run the backfill Worker |
| Your build environment | The R2 S3 endpoint in `ZMBC_CSP_EXTRA_SOURCES` (browser upload PUTs go there) |
| `frontend/zmbc-web-platform/wrangler.toml` | Only if you run the Pages Functions copy of the API (`functions/`, e.g. for staging): same shape as the Worker's — project `name`, `[[d1_databases]]` + `[[r2_buckets]]`, `[vars]` incl. `ALLOWED_ORIGINS`, `compatibility_date`. Gitignored here; its R2 secrets are set with `wrangler pages secret put` |

The object-key prefix `lowres-stream/` is shared by the SPA
(`MANIFEST_PATH` in `src/media-base.ts`) and the Worker (`R2_PREFIX`); leave
it unless you change both.

### 2.2 Web Player Deployment Config

| Variable / global | Purpose |
|---|---|
| `ZMBC_MEDIA_BASE_URL` | Public base URL the browser reads media from (§5.1). Empty = same-origin (reverse-proxy setups only). |
| `ZMBC_API_BASE_URL` | Base URL of the Worker API. Origin of the D1-backed catalog, accounts, uploads and admin. Unset = same-origin `/api` (the dev server proxies it; on Pages, a Pages Function). |
| `ZMBC_CDN_BASE_URL` | Base for watch/studio links generated after an upload. Defaults to `ZMBC_MEDIA_BASE_URL`. |
| `ZMBC_TURNSTILE_SITE_KEY` | Cloudflare Turnstile site key for the register form; pairs with the Worker secret `TURNSTILE_SECRET`. Unset = no captcha. |
| `ZMBC_CSP_EXTRA_SOURCES` | Build-time only. Space-separated extra origins for the CSP `img-src`/`media-src`/`connect-src` (the configured base URLs are added automatically). |
| `VITE_SITE_TITLE` | Build-time only. Site name (§3). |
| `ZMBC_S3_UPLOAD_URL`, `ZMBC_S3_UPLOAD_BUCKET` | Self-hosted presign relay only (`backend/zmbc-s3-presign`); not used with the Worker. |
| `ZMBC_S3_UPLOAD_TOKEN` | **Runtime only** — the relay's write routes require `Authorization: Bearer <PRESIGN_API_TOKEN>`, which the portal sends from this global, and only to the relay's own origin. Never set it for a public build: a token baked into a published bundle is a public secret, so there is no build-time counterpart for it. |
| `ZMBC_TRANSCODE_DEFAULTS` | Optional JSON of default transcode settings, e.g. `{"compression":"zstd","zstdLevel":19,"gopSize":255,"audioCodec":"opus","opusBitrate":128}`. Pre-fills `#/encode` and the upload portal. Unset, `#/encode` uses zstd level 19 with FLAC audio, and the upload portal uses zstd level 6 with Opus audio at **128 kbps**. |
| `ZMBC_TRANSCODE_FORCED` | Optional JSON of forced transcode settings (same shape). When any field is set, the transcode settings UI is hidden and the forced values are always used. |
| `ZMBC_DISABLE_CRT` | Truthy (`1`/`true`/`yes`/`on`) hides the CRT-effect selector. |
| `ZMBC_DISABLE_UPLOAD` | Truthy disables the upload portal (`#/upload` shows a notice; nav link and CTA hidden). |
| `ZMBC_DISABLE_STUDIO` | Truthy disables the studio editor (`#/studio` shows a notice; edit links hidden). |
| `ZMBC_AV1_ENCODE` | Lets the upload portal encode the **AV1 + Opus Matroska** rendition in the browser (the input-bitrate rule and the over-budget switch). **On unless explicitly falsey** (`0`/`false`/`no`/`off`); turned off, every upload ships as a lossless `.zmbc` transcoded at zstd level 6 with Opus at 128 kbps. |
| `ZMBC_AV1_THRESHOLD_BPS` | Source video bitrate at/above which an upload is encoded as AV1 + Opus instead of a lossless `.zmbc`. Default `2000000` (2 Mbps); raise it for a catalog of palette captures, lower it to transcode more. |
| `ZMBC_DEBUG` | **Build-time only** — truthy (`1`/`true`/`yes`/`on`) keeps the `dbg()` trace (`[upload]`, `[encode-worker]`, `[av1]`: per-GOP progress, worker count and timing) in a built bundle. It has to be the build flag rather than a runtime global: the encode runs in a Web Worker, which has no `localStorage` to opt in with. Unset = silent, except for the page-side `localStorage["zmbc-debug"] = "1"` opt-in. |

These reach the browser two ways, resolved by the accessors in
`frontend/zmbc-web-platform/src/media-base.ts` (URLs),
`src/transcode-config.ts` (transcode settings) and `src/features.ts`
(feature flags):

**1. Build time (what a deploy pipeline does)** — set the env var before
`npm run build` and Vite bakes it into the bundle:

```bash
ZMBC_MEDIA_BASE_URL=https://media.my-site.example \
ZMBC_API_BASE_URL=https://api.my-site.example \
  npm run build
```

**2. Runtime** — assign the matching `window.*` global before the app script
runs, from a server-side templating step or a `config.js`. A runtime value
overrides the build-time one, so one artifact can be promoted across
environments:

```html
<script>
  window.ZMBC_MEDIA_BASE_URL = "https://media.my-site.example";
  window.ZMBC_API_BASE_URL = "https://api.my-site.example";
  window.ZMBC_TRANSCODE_DEFAULTS = { "compression": "zstd", "zstdLevel": 19, "gopSize": 255 };
  window.ZMBC_TRANSCODE_FORCED = { "compression": "zstd" }; // hides the transcode settings UI
  // Read-only deployment: hide the upload portal and studio editor.
  window.ZMBC_DISABLE_UPLOAD = "1";
  window.ZMBC_DISABLE_STUDIO = "1";
  // Self-hosted presign-relay deployment: must match the relay's
  // PRESIGN_API_TOKEN, or every upload is `401 missing bearer token`.
  window.ZMBC_S3_UPLOAD_TOKEN = "…";
</script>
```

> **Read these through the accessors, never as `window.ZMBC_FOO` directly.**
> Vite's `define` text-substitutes that exact expression with the build-time
> literal, so a direct read never consults the runtime global and mechanism 2
> silently does nothing.

### 2.3 Encode Farm Variables

The optional Python encode farm (`backend/zmbc-encode-farm/`, batch AVI →
`.zmbc` with a review dashboard) reads:

| Variable | Default | What it does |
|---|---|---|
| `ZMBC_FARM_CONFIG` | `config.yaml` | Path to the farm YAML config |
| `ZMBC_FARM_DATA_DIR` | `./data` | Root data directory for incoming/output files |
| `ZMBC_FARM_MULTI_RES` | `true` | Multi-resolution per-GOP encoding |
| `ZMBC_FARM_FORCE_INTEGER_ZOOM` | `false` | Force integer zoom factors only |
| `ZMBC_FARM_ZSTD_LEVEL` | `19` | Zstd compression level |
| `ZMBC_FARM_EXTRACT_THUMBNAILS` | `true` | Extract thumbnails during encode |
| `ZMBC_FARM_THUMB_INTERVAL` | `1` | Thumbnail interval in seconds |

### 2.4 Scripts & Test Variables

| Variable | Default | What it does |
|---|---|---|
| `ZMBC_KEEP_TMP` | (unset) | `1` preserves temp dirs for debugging |
| `ZMBC_PLAYER_SCREENSHOT` | (unset) | Desktop player: `N` = decode frame N as PNG; `1` = first frame |
| `ZMBC_PLAYER_HEADLESS_FRAMES` | (unset) | Desktop player: decode N frames headless |
| `RUSTFS_CONTAINER_NAME` | `zmbv-rustfs` | Local RustFS container name (`up.sh`) |
| `RUSTFS_ACCESS_KEY` / `RUSTFS_SECRET_KEY` | `rustfsadmin` | Local RustFS credentials |

---

## 3. Rebranding

Set `VITE_SITE_TITLE` at build time (an environment variable of your
build). It drives the browser tab title and the About page credit line;
the default is `lowres.stream`.

```bash
VITE_SITE_TITLE=my-site.example npm run build
```

Still hardcoded — edit by hand:

| File | Field |
|---|---|
| `backend/zmbc-encode-farm/templates/index.html` | Farm dashboard studio link |
| `scripts/dev/up.sh` | Default bucket names |
| `README.md`, `CHANGELOG.md` | Project description and titles |
| `frontend/zmbc-web-player-shared/src/theme.ts`, `shaders.ts` | Doc comments only (cosmetic) |

Plus the deployment identifiers in §2.1.

---

## 4. Object Storage

### 4.1 Bucket Layout

One public media bucket. Everything lives under the `lowres-stream/` key
prefix (§2.1):

```
lowres-stream/<name>.zmbc            ← videos, plus sidecars/thumbgrids
lowres-stream/u/<user>/…             ← uploads accepted by the Worker
```

With the Worker, browser uploads are presigned PUTs straight to R2 at the final
key the object is served from; `upload-complete` validates the container
server-side (nothing the browser uploads is trusted) before cataloguing it in
D1, and deletes the object if it cannot be catalogued. No byte of an upload
passes through the Worker.

A video's sidecars sit beside it, sharing its stem:

```
<name>-thumbgrid.avif   ← per-GOP contact sheet (the browse/watch thumbnail)
<name>.thumb.avif       ← 320×240 browse-card poster
<name>.report.json      ← encoding report, written by the upload page
<name>.meta.json        ← descriptive metadata (studio)
```

The **encoding report** records what the upload page had to work with (source
file(s), probe results), the codecs and compression settings it encoded with,
and one entry per GOP — offset, size, frames, duration, bitrate and share of
the file — plus a summary. It is client-written documentation only: the Worker
publishes it when present (capped at 4 MiB) and never reads it back for
catalog fields, so a missing report costs nothing.

### 4.2 CORS Configuration

A cross-origin bucket needs CORS. AWS-style JSON (R2 accepts the same rule
shape in its dashboard / `wrangler r2 bucket cors`):

```json
{
  "CORSRules": [
    {
      "AllowedOrigins": ["https://my-site.example"],
      "AllowedMethods": ["GET", "HEAD", "PUT"],
      "AllowedHeaders": ["*"],
      "ExposeHeaders": ["Content-Range", "Content-Length", "Accept-Ranges"],
      "MaxAgeSeconds": 3600
    }
  ]
}
```

`PUT` is only needed for Worker-presigned uploads (add `POST` instead if you
use the self-hosted presign relay).

> **`ExposeHeaders` matters for seeking.** The player streams `.zmbc` files
> with Range requests. Cross-origin, the browser hides every response header
> from JavaScript unless it is listed here, so an incomplete list produces a
> site that loads and plays from the start but cannot seek — with no console
> error. All three of `Content-Range`, `Content-Length` and `Accept-Ranges`
> are required. A server that ignores `Range` and answers `200` with the whole
> file is refused by the player.
>
> This does not apply when media is proxied same-origin (the self-host
> example), because CORS is then not involved.

### 4.3 Public Read

The media bucket must be publicly readable. On R2: attach a **custom domain**
to the bucket (or enable the managed `r2.dev` subdomain for testing). On AWS
S3 and MinIO, use a bucket policy:

```json
{
  "Version": "2012-10-17",
  "Statement": [
    {
      "Sid": "PublicReadGetObject",
      "Effect": "Allow",
      "Principal": "*",
      "Action": "s3:GetObject",
      "Resource": "arn:aws:s3:::media.my-site.example/*"
    }
  ]
}
```

`worker-ts/scripts/cf-media-hardening.sh` adds response-header rules on the
media host (`nosniff`, a sandboxing CSP) so a stray object can never act as a
page on your domain, and `cf-media-cache-rule.sh` sets edge caching; both take
your zone/bucket via environment variables (see their headers).

### 4.4 Upload Lifecycle

Add a lifecycle rule that aborts incomplete multipart uploads after a day, so
abandoned browser uploads do not accumulate.

### 4.5 Provider Notes

Any S3-compatible store works for media. What differs is the endpoint form and
how a bucket is made public:

| Provider | S3 API endpoint (writes) | Public read |
|---|---|---|
| Cloudflare R2 | `https://{account}.r2.cloudflarestorage.com/{bucket}` | Public custom domain or `r2.dev`; no bucket policy / per-object ACL |
| AWS S3 | `https://s3.{region}.amazonaws.com/{bucket}` | Bucket policy (§4.3) |
| MinIO | `https://{host}:9000/{bucket}` | Bucket policy (§4.3) |
| RustFS (local dev) | `http://localhost:9000/{bucket}` | Open by default |

Two URLs are in play, and they are not interchangeable:

- the **S3 API endpoint**, used with credentials to *write* (the Worker's
  presigned PUTs, `S3_ENDPOINT_URL` for the Python services);
- the **public base URL**, used by the browser to *read*
  (`ZMBC_MEDIA_BASE_URL`, no credentials).

On R2 they are always different: the `r2.cloudflarestorage.com` endpoint is
credentialed and is **not** the URL to give the browser.

### 4.6 Local Dev S3 (RustFS)

`scripts/dev/up.sh` (§1.1) starts RustFS with the right bucket layout on
`localhost:9000`.

---

## 5. Deployment

The SPA must be told where media lives: build it with **`ZMBC_MEDIA_BASE_URL`
set to the public base URL of your media bucket** — the R2 custom domain
from §4.3, e.g. `https://media.my-site.example`, *not* the S3 API endpoint
(§4.5). On a static host there is no proxy to fall back on, so a deploy must
refuse to publish when it is unset: the bundled placeholder
`public/manifest.json` would otherwise shadow the real catalog.

This repository ships **no deploy workflows**. A deployment names your
account's resources and holds your secrets, so it lives in a (private)
repository of your own, which:

1. checks this repository out at the workspace root,
2. copies its filled-in `wrangler.toml` files over the templates (§2.1),
3. runs the steps in §5.2 and §5.3 with its own Cloudflare token.

To deploy on every push here, set the secrets `DOWNSTREAM_REPO`
(`owner/name`) and `DOWNSTREAM_DISPATCH_TOKEN` (a fine-grained token with
Contents: read & write on that repository) on your fork:
`.github/workflows/notify-downstream.yml` then sends a `zmbc-push`
`repository_dispatch` carrying `{ref, sha, before}`, so your workflow can
deploy only what `git diff before..sha` touched. Without the secrets it does
nothing.

### 5.1 Media bucket (R2)

```bash
npx wrangler r2 bucket create my-site-media
```

Then attach a custom domain (§4.3), set CORS for your site's origin (§4.2),
and put the domain's URL in your build's `ZMBC_MEDIA_BASE_URL`.
Upload content per §6.

### 5.2 API Worker (`worker-ts/`)

One-time setup:

```bash
cd worker-ts
npx wrangler d1 create my-site-metadata      # copy database_id into wrangler.toml
npx wrangler secret put JWT_SECRET           # ≥ 32 chars; the Worker fails closed without it
npx wrangler secret put TURNSTILE_SECRET     # optional: register captcha
npx wrangler secret put DIGEST_TO            # optional: daily report recipient
```

Fill in your copy of `wrangler.toml` per §2.1, and add a custom domain for
the Worker (e.g. `api.my-site.example`). `workers_dev = false` keeps the
custom domain the only ingress.

A deploy runs, in this order:

```bash
cd worker-ts
npm ci && npm run typecheck && npx vitest run
# Must list RATE_LIMITER: wrangler < 4.36.0 drops [[ratelimits]] silently.
npx wrangler deploy --dry-run --outdir dist
# Before the code: new code reads new columns.
npx wrangler d1 migrations apply my-site-metadata --remote
npx wrangler deploy
```

Migrations (`worker-ts/migrations/`) start from `0000_baseline.sql`, so a
fresh database is built by migrations alone.

The deploy token needs Workers Scripts:Edit, D1:Edit and R2 read.

Run **one** API Worker per D1 database. Two Workers with different auth or
delete rules on the same data is a security bug.

To make yourself admin after registering through the site:

```bash
npx wrangler d1 execute my-site-metadata --remote \
  --command "UPDATE users SET admin = 1 WHERE name = 'you'"
```

The admin role is read from D1 on every request, never from the JWT.

### 5.3 Web Player on Cloudflare Pages

A deploy builds the WASM decoder and encoder, builds the bundle with the
variables below, removes test fixtures from `dist/`, and publishes it to a
Pages project (`npx wrangler pages project create my-site`):

| Build variable | |
|---|---|
| `ZMBC_MEDIA_BASE_URL` | Public media URL (§5, §5.1). **Required** |
| `ZMBC_API_BASE_URL` | Worker URL (§5.2). Unset = read-only site |
| `VITE_SITE_TITLE`, `ZMBC_CDN_BASE_URL`, `ZMBC_TURNSTILE_SITE_KEY`, `ZMBC_CSP_EXTRA_SOURCES` | Optional (§2.2) |

The deploy token needs "Cloudflare Pages: Edit".

Refuse to publish without `ZMBC_MEDIA_BASE_URL` (§5). The steps:

```bash
cd frontend/zmbc-web-platform
npm run build:wasm && npm run build:wasm-encoder && npm ci
ZMBC_MEDIA_BASE_URL=https://media.my-site.example \
ZMBC_API_BASE_URL=https://api.my-site.example \
  npm run build
rm -rf dist/fixtures dist/test-fixtures
npx wrangler pages deploy dist --project-name=my-site
```

Routing needs no configuration: the app uses hash routes (`#/watch?id=…`), so
there are no rewrite rules. Security headers come from
`frontend/zmbc-web-platform/public/_headers` (read by Pages and Netlify);
the CSP is generated at build time (`scripts/csp.mjs`).

**Other static hosts.** `dist/` is a plain static bundle; only the final
publish step is Cloudflare-specific. Vercel, Netlify or S3
website hosting work the same way, with CORS (§4.2) and public read (§4.3) on
the bucket.

### 5.4 Self-hosting (community example)

[`examples/self-host/`](../examples/self-host/README.md) serves the same SPA
from nginx in containers, proxying media from your own S3-compatible bucket so
it stays same-origin (leave `ZMBC_MEDIA_BASE_URL` unset), with optional
upload/encode services from `backend/`. It is not built or tested by CI.

---

## 6. Adding Content

- **Upload portal** (`#/upload`, with the Worker): signed-in users upload
  `.zmbc` files, or DOSBox `.avi` captures that are encoded in the browser
  first — zstd level 6 with Opus audio at 128 kbps by default, chosen so the
  encode is quick; `ZMBC_TRANSCODE_DEFAULTS`/`ZMBC_TRANSCODE_FORCED` change it.
  The Worker validates and catalogs them; admins manage the catalog at
  `#/admin`.
- **In-browser encoder** (`#/encode`): AVI → `.zmbc` in a Web Worker; download
  the result or upload it. Defaults to zstd level 19 with FLAC audio; the
  Opus switch encodes at 128 kbps.
- **CLI + direct upload**: encode with `zmbc-encoder encode` (see
  [`CLI.md`](CLI.md)), generate a thumbgrid with `zmbc-inspect thumbgrid`, and
  copy the files into the bucket under `lowres-stream/`:

  ```bash
  npx wrangler r2 object put my-site-media/lowres-stream/demo.zmbc --file demo.zmbc --remote
  ```

  The Worker's catalog (D1) is what lists them: upload through the site, or
  insert the `catalog` / `catalog_meta` rows yourself.
- **Encode farm** (`backend/zmbc-encode-farm/`): optional batch pipeline with
  Pouët metadata lookup; see its README.

---

## 7. Catalog

The catalog is the Worker's database (D1 `catalog` + `catalog_meta`, schema in
`docs/schema.sql`), served by `GET /api/catalog` and read by browse, watch and
the admin panel. There is no static manifest file: a video is listed when its
row is written (`upload-complete`, or the admin tooling), and removed when the
row is.

---

## 8. Security Checklist

- [ ] `ALLOWED_ORIGINS` lists only your origins (§2.1).
- [ ] `JWT_SECRET` set (≥ 32 chars); `workers_dev = false`; one Worker per D1.
- [ ] Your deploy's `wrangler deploy --dry-run` shows all `[[ratelimits]]` bindings.
- [ ] `TURNSTILE_SECRET` + `ZMBC_TURNSTILE_SITE_KEY` if registration is open.
- [ ] Bucket CORS restricted to your origin, not `*` (§4.2).
- [ ] Media host hardened (`cf-media-hardening.sh`, §4.3).
- [ ] No credentials in the repo: `.env` is gitignored; Worker secrets via
      `wrangler secret put`; deploy tokens and your filled-in Wrangler files
      in your deployment repository, not in a fork of this one.
- [ ] Read-only site? Build with `ZMBC_DISABLE_UPLOAD=1 ZMBC_DISABLE_STUDIO=1`.

---

## 9. Troubleshooting

| Symptom | Likely cause | Fix |
|---|---|---|
| Plays from the start but seeking does nothing, no console error | Bucket CORS lacks `ExposeHeaders` | Add all three headers from §4.2 |
| "Range-request streaming is not available" | Server ignores `Range` or hides its headers | §4.2; check any proxy/CDN forwards `Range` |
| Browse grid empty | No `catalog` rows in D1, or `ZMBC_MEDIA_BASE_URL` wrong so thumbnails/videos 404 | §4, §5 |
| "Catalog offline" | API unreachable, or refused by CORS/CSP (origin not in `ALLOWED_ORIGINS` / `ZMBC_CSP_EXTRA_SOURCES`) | §2.1; the SPA reads the catalog from `ZMBC_API_BASE_URL` (same-origin `/api` when unset) |
| `window.ZMBC_*` in a `<script>` has no effect | Code read the global directly instead of through the accessors | §2.2 |
| Login works but writes return 403 | Request origin not allowlisted | §2.1 |
| Every cross-origin request refused after upgrading | `ALLOWED_ORIGINS` unset (the allowlist moved from `auth.ts` to config) | §2.1 |
| Upload PUT blocked by CSP | R2 S3 endpoint not in `ZMBC_CSP_EXTRA_SOURCES` | §2.1 |
| Upload transcode stalls with nothing in the console | The served bundle has no debug trace (built without `ZMBC_DEBUG`, and the worker cannot read `localStorage`) | Rebuild with `ZMBC_DEBUG=1` (§2.2) |

---

## 10. Upgrading

`.zmbc` is pre-1.0 and the wire format may still change. When pulling
upstream:

1. Read `CHANGELOG.md` for breaking format changes; re-encode affected files
   (`zmbc-encoder encode --from-zmbc` re-packs an existing `.zmbc`).
2. Rebuild the WASM packages (`npm run build:wasm && npm run
   build:wasm-encoder`) — `npm run dev` alone does not.
3. New D1 migrations apply automatically on the next Worker deploy.
4. Test with your existing files.

## 11. Getting Help

| Resource | Where |
|---|---|
| Issues | [github.com/kassoulet/zmbc/issues](https://github.com/kassoulet/zmbc/issues) |
| Architecture | [`ARCHITECTURE.md`](ARCHITECTURE.md) |
| Format spec | [`FORMAT.md`](FORMAT.md) |
| Live example | [lowres.stream](https://lowres.stream) |
