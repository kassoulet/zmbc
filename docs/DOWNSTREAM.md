# Downstream Onboarding — Stand Up Your Own ZMBC Video Platform

> **Audience:** Engineers who want to fork this repo and deploy their own
> `.zmbc` video archive, with their own branding, S3 buckets, and content.
>
> **Infra split (2026-08-01):** Roadmap references below to infra/platform
> work now live in a private companion repo
> (`lowres-platform`; milestones 0.1.0 / 0.2.0 / 0.3.0). § IDs kept
> verbatim; `ROADMAP.md` here holds stubs pointing at them.

This guide walks you through **forking this repo** → **configuring it for
your site** → **rebranding the UI** → **deploying it** to serve your own
collection of pixel-perfect video captures.

---

## 1. Fork & Clone

```bash
# 1. Fork the repo on GitHub (https://github.com/kassoulet/zmbc)
# 2. Clone your fork
git clone https://github.com/YOUR_USER/zmbc.git my-zmbc-site
cd my-zmbc-site

# 3. Install dependencies
cargo build --release --workspace    # Rust tools (~3 min first build)
cd frontend/zmbc-web-platform && npm install   # Web player (~30 s)
cd ../..
```

**Prerequisites:**

| Tool | Version | Notes |
|---|---|---|
| Rust | ≥ 1.97.0 (see `rust-toolchain.toml`) | `rustup install 1.97.0` |
| ffmpeg | ≥ 4.x with `zmbv` codec | `ffmpeg -codecs 2>/dev/null | grep -i zmbv` |
| Node.js | ≥ 18 (22 recommended) | For the Vite web player |
| npm | ≥ 8 (ships with Node ≥ 18) | `npm install` |
| wasm-pack | ≥ 0.12 | Build WASM decoder + encoder binaries |
| Docker/Podman | Any recent version | For production deploy |

---

### 1.1 Local Dev Quick Start

The fastest way to see the platform running is the local stack script,
which launches RustFS (S3-compatible storage), the encode farm, the
presign relay, and the web player in one command:

```bash
bash scripts/dev/up.sh
```

This starts:
- **RustFS** on `localhost:9000` (S3 API) and `localhost:9001` (console)
- **Encode farm** on `localhost:8000` (pipeline dashboard)
- **Presign relay** on `localhost:8001` (S3 upload endpoint)
- **Web player** on `localhost:5173` (Vite dev server with hot reload)

The script creates `lowres-media-dev` and `upload.lowres.stream` buckets
automatically, sets dummy credentials, and wires everything together.

Press `Ctrl+C` to stop everything; see the `scripts/dev/up.sh` header for env options.

## 2. Environment Variables

### 2.1 Core Variables

These are the minimum needed to run the platform. Copy
[`examples/self-host/staging/.env.example`](../examples/self-host/staging/.env.example) to `.env`:

```bash
cp examples/self-host/staging/.env.example .env
```

| Variable | Required | Default | What it does |
|---|---|---|---|
| `ZMBC_MEDIA_BASE_URL` | Static host only | — | Public base URL the browser reads media from, e.g. `https://media.my-site.example`. Leave unset behind a reverse proxy — paths then stay same-origin. See §5.3. |
| `MEDIA_BASE_URL` | Reverse proxy only | — | S3-compatible object store endpoint for nginx `proxy_pass`. Example: `https://s3.us-east-1.amazonaws.com` |
| `MEDIA_BUCKET` | Reverse proxy only | `media.lowres.stream` | S3 bucket for serving `.zmbc` files, thumbnails, and `catalog.json` |
| `S3_REGION` | Yes | `us-east-1` | S3 region for path-style addressing |
| `S3_ACCESS_KEY` | Yes | — | Write-capable S3 access key (farm uploads, presigned URL backend) |
| `S3_SECRET_KEY` | Yes | — | Paired secret key |
| `WEB_PORT` | No | `80` | Port for the nginx web player container |
| `UPLOAD_BUCKET` | No | `upload.lowres.stream` | Bucket for the upload portal's presigned POST flow |
| `NODE_VERSION` | No | `22` | Node.js version for the Docker build stage |

### 2.2 Web Player Deployment Config

| Variable / global | Purpose |
|---|---|
| `ZMBC_MEDIA_BASE_URL` | Public base URL the browser reads media from. Empty = same-origin (reverse proxy). |
| `ZMBC_CDN_BASE_URL` | Base for watch/studio links generated after an upload. Defaults to `ZMBC_MEDIA_BASE_URL`; set it only if links should point somewhere else. |
| `ZMBC_S3_UPLOAD_URL` | Presigned POST endpoint for the upload portal |
| `ZMBC_S3_UPLOAD_BUCKET` | Bucket name shown in the upload UI (cosmetic) |
| `ZMBC_TRANSCODE_DEFAULTS` | Optional JSON blob of default transcode settings, e.g. `{"compression":"zstd","zstdLevel":19,"gopSize":255}`. Pre-fills the `#/encode` and upload-portal transcode options; unset fields keep the built-in defaults. |
| `ZMBC_TRANSCODE_FORCED` | Optional JSON blob of forced transcode settings (same shape). When ANY forced field is set, the transcode settings UI is hidden and the forced values are always used. |
| `ZMBC_DISABLE_CRT` | Opt-OUT feature flag. Set to a truthy value (`1`/`true`/`yes`/`on`) to hide the CRT-effect selector in both players. Rendering is always nearest-neighbour; no CRT shader runs. Unset = CRT selector shown. |
| `ZMBC_DISABLE_UPLOAD` | Opt-OUT feature flag. Set to a truthy value to disable the upload portal: the `#/upload` route renders a "not available" notice, and the Upload nav link + empty-state CTA are hidden. Unset = upload portal enabled. |
| `ZMBC_DISABLE_STUDIO` | Opt-OUT feature flag. Set to a truthy value to disable the studio editor: the `#/studio` route renders a notice, and the Studio nav link, the card ✏️ edit button, and the watch-header Edit link are all hidden. Unset = studio enabled. |

These reach the browser two ways, resolved by the accessors in
`frontend/zmbc-web-platform/src/media-base.ts` (URLs),
`frontend/zmbc-web-platform/src/transcode-config.ts` (transcode settings) and
`frontend/zmbc-web-platform/src/features.ts` (feature flags):

**1. Build time (recommended)** — set the env var before `npm run build` and
Vite bakes it into the bundle:

```bash
ZMBC_MEDIA_BASE_URL=https://media.my-site.example \
ZMBC_S3_UPLOAD_URL=https://api.my-site.example/presign \
ZMBC_S3_UPLOAD_TOKEN=my-presign-token \
  npm run build
```

**2. Runtime** — assign the matching `window.*` global before the app script
runs, from a server-side templating step or a `config.js`. A runtime value
overrides the build-time one, so a single artifact can be promoted across
environments:

```html
<script>
  window.ZMBC_MEDIA_BASE_URL = "https://media.my-site.example";
  window.ZMBC_S3_UPLOAD_URL = "https://api.my-site.example/presign";
  window.ZMBC_S3_UPLOAD_BUCKET = "upload.my-site.example";
  window.ZMBC_S3_UPLOAD_TOKEN = "my-presign-token"; // must match the relay's PRESIGN_API_TOKEN
  window.ZMBC_TRANSCODE_DEFAULTS = { "compression": "zstd", "zstdLevel": 19, "gopSize": 255 };
  window.ZMBC_TRANSCODE_FORCED = { "compression": "zstd" }; // hides the transcode settings UI
  // Read-only deployment: hide the upload portal and studio editor.
  window.ZMBC_DISABLE_UPLOAD = "1";
  window.ZMBC_DISABLE_STUDIO = "1";
</script>
```

> **Read these through the accessors in `media-base.ts` / `transcode-config.ts` /
> `features.ts`, never as `window.ZMBC_FOO` directly.** Vite's `define` performs
> a text substitution: a direct read gets replaced with the build-time literal at
> compile time, so the runtime global is never consulted and mechanism 2
> silently does nothing. The accessors exist to check `window.*` first and fall
> back to the baked-in value.

For the Docker/nginx path, pass them through the `environment` block in
`examples/self-host/staging/compose.yaml` so they are present for the build stage:

```yaml
# compose.yaml
services:
  web:
    environment:
      ZMBC_MEDIA_BASE_URL: "${ZMBC_MEDIA_BASE_URL}"
      ZMBC_S3_UPLOAD_URL: "${ZMBC_S3_UPLOAD_URL}"
      ZMBC_S3_UPLOAD_BUCKET: "${ZMBC_S3_UPLOAD_BUCKET:-upload.my-site.example}"
```

### 2.3 Encode Farm Variables

The Python encode farm (`backend/zmbc-encode-farm/`) uses these:

| Variable | Default | What it does |
|---|---|---|
| `ZMBC_FARM_CONFIG` | `config.yaml` | Path to the farm YAML config |
| `ZMBC_FARM_DATA_DIR` | `./data` | Root data directory for incoming/output files |
| `ZMBC_FARM_MULTI_RES` | `true` | Enable multi-resolution per-GOP encoding |
| `ZMBC_FARM_FORCE_INTEGER_ZOOM` | `false` | Force integer zoom factors only |
| `ZMBC_FARM_ZSTD_LEVEL` | `19` | Zstd compression level |
| `ZMBC_FARM_EXTRACT_THUMBNAILS` | `true` | Extract thumbnails during encode |
| `ZMBC_FARM_THUMB_INTERVAL` | `1` | Thumbnail extraction interval in seconds |

### 2.4 Scripts & Test Variables

| Variable | Default | What it does |
|---|---|---|
| `ZMBC_KEEP_TMP` | (unset) | Set to `1` to preserve temp dirs for debugging |
| `ZMBC_PLAYER_SCREENSHOT` | (unset) | `N` = decode frame N as PNG; `1` = first frame |
| `ZMBC_PLAYER_HEADLESS_FRAMES` | (unset) | Decode N frames in headless mode (no GUI) |
| `RUSTFS_CONTAINER_NAME` | `zmbv-rustfs` | Container name for local RustFS S3 dev server |
| `RUSTFS_ACCESS_KEY` | `rustfsadmin` | Access key for local RustFS |
| `RUSTFS_SECRET_KEY` | `rustfsadmin` | Secret key for local RustFS |

---

## 3. Rebranding

The project has several hardcoded `lowres.stream` branding strings in the
web player UI. To brand the site for your own domain, change these:

### 3.0 Quick Rebrand via `VITE_SITE_TITLE` (Preferred)

All user-visible branding strings in the web player UI are now driven by
a single `VITE_SITE_TITLE` environment variable:

| What it controls | Where |
|---|---|
| Browser tab title | `index.html` `<title>` |
| About page footer | `about.ts` credit line |

**Set it once** in your `.env` file:

```bash
VITE_SITE_TITLE=my-site.example
```

Or pass it at build time:

```bash
VITE_SITE_TITLE=my-site.example npm run build
```

The default is `lowres.stream` if not set.

### 3.1 What's Still Hardcoded

These need manual editing — they're not covered by `VITE_SITE_TITLE`:

| File | Field | Example |
|---|---|---|
| `frontend/zmbc-web-platform/public/manifest.json` | PWA manifest `title`, `short_name` | `"lowres.stream Archive"` |
| `frontend/zmbc-web-platform/public/manifest.schema.json` | Schema `$id` URI | `"https://lowres.stream/..."` |
| `backend/zmbc-encode-farm/templates/index.html` | Farm dashboard link | `lowres.stream/studio` |
| `README.md` | Project description | Links to `lowres.stream` |
| `docs/ARCHITECTURE.md` | Deployment examples | `lowres.stream` hostnames |
| `VERSIONING.md`, `CHANGELOG.md` | Doc titles | `— lowres.stream` |
| `docs/TESTS.md`, `docs/DEPS.md` | Doc titles | `— lowres.stream` |
| `rustfmt.toml`, `deny.toml` | Config comments | `lowres.stream workspace` |
| `scripts/dev/up.sh` | Bucket defaults | `MEDIA_BUCKET`, `UPLOAD_BUCKET` |

### 3.2 Module Docstrings (Cosmetic)

These internal doc comments mention the domain but don't affect functionality:

- `frontend/zmbc-web-player-shared/src/theme.ts` — `Theme management for the lowres.stream web players`
- `frontend/zmbc-web-player-shared/src/shaders.ts` — `WebGL fragment shaders for the lowres.stream player`
- `frontend/zmbc-web-platform/src/simple-player.ts` — `ZMBC web player — state machine...`

### 3.3 Encode Farm Template (internal dashboard)

**File:** `backend/zmbc-encode-farm/templates/index.html`

```html
— Use the Studio (<a href="/player/#/studio">lowres.stream/studio</a>) to review
```

### 3.4 Repo-level Branding (optional)

These don't affect functionality but are worth updating for a clean fork.
See the table in [`examples/self-host/staging/.env.example`](../examples/self-host/staging/.env.example) for the
list of repo-level branding files.

---

## 4. S3 Setup

### 4.1 Bucket Architecture

The platform uses two S3 buckets:

```
upload.my-site.example    ← Upload portal targets this via presigned POST
media.my-site.example     ← Public serving: .zmbc files, thumbnails, catalog.json
```

A lightweight backend moves completed uploads from the upload bucket to the
media bucket (see in ROADMAP). For simple setups, you can use a single
bucket with separate prefixes.

### 4.2 CORS Configuration

Both buckets need CORS headers. Example for AWS S3:

```json
{
  "CORSRules": [
    {
      "AllowedOrigins": ["https://my-site.example"],
      "AllowedMethods": ["GET", "HEAD", "POST"],
      "AllowedHeaders": ["*"],
      "ExposeHeaders": ["Content-Range", "Content-Length", "Accept-Ranges"],
      "MaxAgeSeconds": 3600
    }
  ]
}
```

> ⚠️ **`ExposeHeaders` matters for seeking.** The player streams `.zmbc` files
> with Range requests. On a cross-origin bucket (the static-host topology in
> §5.3) the browser hides every response header from JavaScript unless it is
> listed here, so an incomplete list produces a site that loads and plays from
> the start but cannot seek — with no console error to explain why. All three
> of `Content-Range`, `Content-Length` and `Accept-Ranges` are required.
>
> This does not apply when the SPA is served behind a reverse proxy (§5.1/§5.2),
> because media is then same-origin and CORS is not involved at all.

### 4.3 Bucket Policy (Public Read)

The media bucket must allow public reads:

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

### 4.4 Upload Bucket Lifecycle

To clean up incomplete multipart uploads from browser crashes, add a
lifecycle rule:

```xml
<LifecycleConfiguration>
  <Rule>
    <ID>AbortIncompleteMultipartUploads</ID>
    <Status>Enabled</Status>
    <AbortIncompleteMultipartUpload>
      <DaysAfterInitiation>1</DaysAfterInitiation>
    </AbortIncompleteMultipartUpload>
  </Rule>
</LifecycleConfiguration>
```

### 4.5 Provider Notes

Any S3-compatible store works. What differs between them is the endpoint form
and how a bucket is made publicly readable — the §4.3 bucket-policy JSON is an
AWS mechanism and does not apply everywhere.

| Provider | Endpoint form | Public read |
|---|---|---|
| AWS S3 | `https://s3.{region}.amazonaws.com/{bucket}` | Bucket policy (§4.3) |
| Cloudflare R2 | `https://{account}.r2.cloudflarestorage.com/{bucket}` (S3 API, writes only) | Attach a **public custom domain** to the bucket, or enable the managed `r2.dev` subdomain. R2 has no per-object ACL and ignores §4.3. |
| MinIO | `https://{host}:9000/{bucket}` | Bucket policy (§4.3) |
| RustFS (local dev) | `http://localhost:9000/{bucket}` | Open by default |

Two URLs are in play for any provider, and they are not interchangeable:

- the **S3 API endpoint**, used by the farm and the presign relay to *write*
  (`S3_ENDPOINT_URL`, with access keys);
- the **public base URL**, used by the browser to *read*
  (`ZMBC_MEDIA_BASE_URL`, no credentials).

On AWS these can be the same host. On R2 they are always different: the
`r2.cloudflarestorage.com` endpoint is credentialed and is **not** the URL to
hand to the browser — use the bucket's custom domain there.

Whatever the provider, set CORS per §4.2 before pointing the SPA at it
cross-origin.

### 4.6 Local Dev S3 (RustFS)

For local development, `scripts/dev/up.sh` starts a RustFS S3-compatible
server with the correct bucket layout automatically:

```bash
bash scripts/dev/up.sh
```

This creates `lowres-media-dev` and `upload.lowres.stream` buckets on
`localhost:9000` with dummy credentials. Override the bucket names via
`MEDIA_BUCKET` and `UPLOAD_BUCKET` env vars to match your brand.

---

## 5. Deployment

There are two supported topologies. Both are first-class; pick based on whether
you want to run a server.

| | **Reverse proxy** (§5.1–5.2) | **Static host** (§5.3) |
|---|---|---|
| SPA served by | nginx / Caddy container | Cloudflare Pages, Vercel, Netlify, S3 website hosting… |
| Media reaches the browser | proxied through the same origin | directly from the object store, cross-origin |
| Media base URL | unset (paths stay relative) | `ZMBC_MEDIA_BASE_URL` → the bucket's public URL |
| Bucket CORS | not involved | **required**, including `ExposeHeaders` (§4.2) |
| You operate | a server, TLS certs, the proxy config | nothing |

The SPA itself is identical in both cases — the only difference is whether
`ZMBC_MEDIA_BASE_URL` is set. See `frontend/zmbc-web-platform/src/media-base.ts`.

### 5.1 Docker Compose (Production)

```bash
# 1. Build the web player
cd frontend/zmbc-web-platform && npm run build && cd ..

# 2. Copy and fill in your .env
cp examples/self-host/staging/.env.example .env
# edit .env with your MEDIA_BASE_URL, S3 credentials, etc.

# 3. Deploy
podman-compose -f examples/self-host/staging/compose.yaml up -d
# or: docker compose -f examples/self-host/staging/compose.yaml up -d
```

The compose file builds a multi-stage Docker image:
1. **Builder stage** — Node.js 22, builds Vite app
2. **Runtime stage** — nginx:alpine, serves the built app + proxies S3

### 5.2 nginx Configuration

The nginx config (`examples/self-host/staging/nginx.conf`) serves:

- **`/`** — the Vite SPA (browse grid, watch page, studio, upload portal)
- **`/{media-bucket}/`** — proxied to S3 for `.zmbc`, thumbnails, `catalog.json`
- **`/manifest.json`** — proxied to S3
- Standard headers: CORS, security headers, compression

Update the `proxy_pass` URLs to point to your S3 endpoint.

### 5.3 Static Host + Object Store (No Server)

The SPA is a plain static bundle and the player streams `.zmbc` files straight
from the object store with Range requests, so no proxy is needed. This is how
the upstream `lowres.stream` instance runs: **Cloudflare Pages** for the bundle,
**Cloudflare R2** for the media.

```bash
# 1. Point the SPA at the bucket's PUBLIC base URL (not the S3 API endpoint —
#    see §4.5). This is baked into the bundle at build time.
export ZMBC_MEDIA_BASE_URL=https://media.my-site.example

# 2. Optional: the upload portal (#/upload) needs a presign endpoint.
#    The relay's write routes are bearer-token gated (PRESIGN_API_TOKEN on
#    the service); the SPA sends the same value as ZMBC_S3_UPLOAD_TOKEN.
export ZMBC_S3_UPLOAD_URL=https://api.my-site.example/presign
export ZMBC_S3_UPLOAD_TOKEN=my-presign-token

# 3. Build
cd frontend/zmbc-web-platform
npm run build:wasm && npm run build:wasm-encoder
npm run build            # outputs to dist/

# 4. Publish dist/ anywhere
npx wrangler pages deploy dist --project-name=my-site   # Cloudflare Pages
# or: npx vercel deploy --prod dist
# or: npx netlify deploy --prod --dir dist
# or: aws s3 sync dist/ s3://my-site.example/
```

Prerequisites on the bucket:

- CORS allowing your site's origin, **with the `ExposeHeaders` list from
  §4.2** — omit it and seeking breaks silently.
- Public read, by whatever mechanism the provider offers (§4.5). On R2 that
  means attaching a custom domain to the bucket.

> ⚠️ **Set `ZMBC_MEDIA_BASE_URL`, or the site will look fine and serve the wrong
> content.** `frontend/zmbc-web-platform/public/manifest.json` is a placeholder
> that ships in `dist/`. With no media base configured the SPA falls back to
> same-origin paths, loads that placeholder from the static host, and shows an
> empty or stale catalog with no error. The deploy workflow in
> `.github/workflows/deploy-web-platform.yml` fails the build rather than let this
> ship.

Routing needs no configuration: the app uses hash routes
(`#/watch?url=…` or `#/watch?id=…` with the catalog's stable video id), so
there are no server-side rewrite rules to add. Security headers come from
`frontend/zmbc-web-platform/public/_headers` on hosts that read that file
(Pages, Netlify); configure the equivalent elsewhere.

#### Continuous deployment

`.github/workflows/deploy-web-platform.yml` builds the WASM decoder + encoder,
builds the bundle, and publishes it. It is skipped unless the repository
defines a `PAGES_PROJECT` variable, so forks never deploy by accident. The
workflow header lists the variables and secrets it expects. Only its final
step is host-specific — replace it to deploy somewhere other than Pages.

### 5.4 Manual Deploy (No Docker, Same-Origin)

To serve the bundle and the media from one origin without containers, leave
`ZMBC_MEDIA_BASE_URL` unset and put a proxy in front:

```bash
cd frontend/zmbc-web-platform
npm run build       # outputs to dist/
npx serve dist/ -l 8080
```

You then need something to answer `/manifest.json` and `/lowres-stream/*` with
Range support — a reverse proxy configured per
`examples/self-host/staging/nginx.conf`, or a CDN that forwards Range requests
(CloudFront, bunny.net, etc.).

### 5.5 Local Operator Service — catalog-sync

Optional local tooling for keeping the bucket's catalog healthy and the
operator informed. Shipped in the platform repo at
`lowres-platform/catalog-sync/` (Python FastAPI + the zmbc CLI tools), it:

- **Polls the public media bucket** and diffs against a local `state.json` in a
  shared folder (new / changed / removed videos).
- **Makes local thumbnails** — downloads each new video, runs
  `zmbc-inspect validate`, and renders a per-GOP AVIF thumbgrid (fixed
  8-col × 160×120 geometry, at most 64 cells — every GOP up to 64, else
  every Nth keyframe — no layout.json sidecar).
- **Optionally re-compresses** `.zmbc → .zmbc` (`zmbc-encoder encode
  --from-zmbc`, zstd 19 + Opus) above a size threshold, replacing the bucket
  object only when strictly smaller.
- **Sends a daily status digest** by SMTP (log-only fallback when
  unconfigured) with embedded thumbnails.
- **Serves a status page** at `/` and writes `data_dir/status.html` for
  static hosting.
- **Edits the catalog securely** — a token-protected `POST /api/videos/remove`
  deletes the video + sidecars from S3 and regenerates `manifest.json`; the
  backend owns the S3 credentials, the browser never touches them.

Run it with Docker (multi-stage image builds the zmbc tools + the service,
`docker-compose up -d --build`) or natively (`pip install -r requirements.txt`,
`python app.py`). Its README and source live in the `lowres-platform` repo
(a private companion repo, checked out as a sibling of this one).

---

## 6. Adding Content

### 6.1 Manual Upload via Upload Portal

1. Navigate to `#/upload` on your deployed site
2. Drag-and-drop `.zmbc` files
3. The portal parses the header for metadata display
4. After upload, auto-redirects to `#/studio?url=...` for metadata editing
5. Download the `.meta.json` sidecar alongside the `.zmbc` file

### 6.2 Batch Encoding with the Farm

The encode farm (`backend/zmbc-encode-farm/`) is a Python FastAPI app that watches
a directory for new AVI files and encodes them to `.zmbc`:

```bash
cd backend/zmbc-encode-farm
pip install -r requirements.txt
# Configure backend/zmbc-encode-farm/config.yaml
python app.py
```

Farm workflow:
1. AVI files land in `incoming/`
2. Metadata worker auto-discovers Pouët production candidates
3. Operator reviews candidates via the farm dashboard (port 8000)
4. Confirmed jobs start → MKV/ZMBC pipeline generates output files
5. Output: `.zmbc` + `.meta.json` + thumbnails in `outputs/lowres-stream/`
6. Operator uploads these via the upload portal (or a bulk upload script)

### 6.3 Direct S3 Upload (Scripted)

```bash
# Upload a .zmbc and its .meta.json
aws s3 cp demo.zmbc s3://media.my-site.example/demo.zmbc
aws s3 cp demo.meta.json s3://media.my-site.example/demo.meta.json
```

For `catalog.json` regeneration, you'll need to either:
- Re-run the farm's catalog writer
- Write a simple script that does `s3 ls` → `catalog.json`

### 6.4 Browser-Based Transcode (AVI → ZMBC)

End users with DOSBox AVI files can use the in-browser encoder at
`#/encode`. It runs the WASM encoder in a Web Worker, showing per-GOP
progress. The resulting `.zmbc` can be downloaded immediately or uploaded
via the upload portal.

---

## 7. Content Manifest (catalog.json)

The browse grid reads from `catalog.json` at the root of the media bucket.
The authoritative schema is defined in
[`frontend/zmbc-web-platform/public/manifest.schema.json`](../frontend/zmbc-web-platform/public/manifest.schema.json).

Example entry:

```json
[
  {
    "url": "https://media.my-site.example/demo.zmbc",
    "title": "My Demo",
    "thumbnail_url": "https://media.my-site.example/demo-thumb.png",
    "meta_url": "https://media.my-site.example/demo.meta.json",
    "width": 320,
    "height": 200,
    "frame_count": 1234,
    "fps": "50.12",
    "duration_sec": 24.6,
    "size_kb": 48500,
    "pouet_id": 12345
  }
]
```

Generate this from the farm's `_write_catalog_json()` or write your own
script using `s3 ls --recursive`.

> **Tip:** If your browse grid shows up empty, check that your
> `catalog.json` validates against `manifest.schema.json`. A common
> mistake is omitting the `"type": "object"` wrapper or using wrong
> field names.

---

## 8. Security Checklist

- [ ] **CORS** — Restrict `AllowedOrigins` to your domain, not `*`
- [ ] **Presigned URL TTL** — Short (5 min) for upload URLs
- [ ] **Upload size limit** — `content-length-range` in presigned policy
  (1–500 MB recommended)
- [ ] **Auth** — SceneID OAuth 2.0 for write operations; mock JWT
  token for local dev
- [ ] **Rate limiting** — Greets per-user per-video (1/10s), per-user global
  (60/h), per-video global (500/h)
- [ ] **MIME type restriction** — Only `application/octet-stream`,
  `image/avif`, `application/json` via upload portal

---

## 9. Troubleshooting

| Symptom | Likely Cause | Fix |
|---|---|---|
| Web player shows "Range-request streaming is not available" | S3/nginx missing `Accept-Ranges: bytes` header | Check CORS exposes `Content-Range`, `Content-Length` **and** `Accept-Ranges` (§4.2); verify nginx/cloudfront config |
| Playback starts but seeking does nothing, no console error | Cross-origin bucket CORS omits `ExposeHeaders` — the browser hides the Range response headers from JS | Add all three headers from §4.2 |
| Browse grid shows stale or placeholder content on a static host | `ZMBC_MEDIA_BASE_URL` unset, so the bundled `public/manifest.json` placeholder is served instead of the real catalog | Set it at build time (§5.3) |
| `window.ZMBC_*` set in a `<script>` has no effect | Reading the global directly instead of via `media-base.ts` — Vite's `define` folded the read to the build-time literal | Use the `media-base.ts` accessors (§2.2) |
| Upload fails with 403 | Presigned URL expired or S3 credentials wrong | Check `S3_ACCESS_KEY`/`S3_SECRET_KEY`; reduce clock skew |
| "No seek index found" | `.zmbc` file encoded with `--no-footer-index` | Re-encode without `--no-footer-index` (the seek index is on by default) |
| Browse grid empty | `catalog.json` missing or wrong URL | Verify `MEDIA_BASE_URL` + bucket has `catalog.json` |
| Encoder WASM fails to load | WASM binary not built | `cd crates/zmbc-encoder-wasm && wasm-pack build` |
| CORS error in console | S3 bucket CORS not configured | See §4.2 |
| Health check fails in Docker | `curl` not installed in container image | Ensure `Containerfile.web` installs curl (it does as of the latest revision) |

---

## 10. Feature Matrix

| Feature | Status | Configuration Needed |
|---|---|---|
| Browse grid | ✅ Works | `catalog.json` in media bucket |
| Watch page (streaming) | ✅ Works | S3 with Range support; cross-origin also needs the §4.2 `ExposeHeaders` |
| Static hosting (Pages/Vercel/Netlify/S3) | ✅ Works | `ZMBC_MEDIA_BASE_URL` + bucket CORS (§5.3) |
| In-browser encoder | ✅ Works | WASM binaries built |
| Upload portal | ✅ Works | Presigned POST endpoint, S3 bucket |
| Studio (metadata editor) | ✅ Works | Pouët API (public, no key needed) |
| Encode farm (batch) | ✅ Works | Python deps + ffmpeg |
| Desktop player | ✅ Works | Native binary |
| SceneID auth | 🔜 Planned | Backend API + OAuth client |
| Social features (greets, viewed, trending) | 🔜 Planned | Cloudflare D1 + the Worker API. Optional — the site works as a pure static player without it. |
| Server-side upload validation + thumbnails | 🔜 Planned | The same Worker (`workers-rs`, ). Available today as the `zmbc-inspect validate` / `thumbgrid` CLI. |
| AVIF thumbnails | 🔜 Planned | None (optional) |

---

## 11. Fork Hygiene

Before pushing your fork to a public repo, clean up files specific to the
upstream `lowres.stream` deployment:

```bash
# Remove demo content and test fixtures
git rm -r avi-zmbc/ 2>/dev/null || true
rm -rf crates/zmbc-core/tests/vectors/*.zmbc crates/zmbc-core/tests/vectors/*.rgba

# Remove benchmark history (specific to upstream runs)
git rm -r benchmark/ 2>/dev/null || true
```

Also ensure `.env` is in `.gitignore` (it should already be) — you don't
want S3 credentials in version control.

## 12. Upgrading

Because `.zmbc` is pre-1.0, the wire format may change. When pulling
upstream changes:

1. Check `CHANGELOG.md` for breaking format changes
2. Re-generate any `.zmbc` conformance vectors:
   ```bash
   cargo test -p zmbc-core -- conformance_vectors 2>&1 | grep "regenerating"
   ```
3. Rebuild WASM binaries:
   ```bash
   wasm-pack build crates/zmbc-decoder-wasm
   wasm-pack build crates/zmbc-encoder-wasm
   ```
4. Regenerate `catalog.json` if the manifest schema changed
5. Test with your existing `.zmbc` files

---

## 13. Getting Help

| Resource | Where |
|---|---|
| GitHub Issues | [github.com/kassoulet/zmbc/issues](https://github.com/kassoulet/zmbc/issues) |
| Architecture docs | [`docs/ARCHITECTURE.md`](ARCHITECTURE.md) |
| Format spec | [`docs/FORMAT.md`](FORMAT.md) |
| Roadmap | [`docs/ROADMAP.md`](ROADMAP.md) |
| Example deployment | [`lowres.stream`](https://lowres.stream) |
