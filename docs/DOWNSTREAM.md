# Downstream Onboarding — Stand Up Your Own ZMBC Video Platform

> **Audience:** Engineers who want to fork this repo and deploy their own
> `.zmbc` video archive, with their own branding, S3 buckets, and content.

This guide walks you through **forking this repo** → **configuring it for
your site** → **rebranding the UI** → **deploying it** to serve your own
collection of pixel-perfect video captures.

---

## 1. Fork & Clone

```bash
# 1. Fork the repo on GitHub (https://github.com/kassoulet/zmbv)
# 2. Clone your fork
git clone https://github.com/YOUR_USER/zmbv.git my-zmbc-site
cd my-zmbc-site

# 3. Install dependencies
cargo build --release --workspace    # Rust tools (~3 min first build)
cd frontend/zmbc-web-player && npm install   # Web player (~30 s)
cd ..
```

**Prerequisites:**

| Tool | Version | Notes |
|---|---|---|
| Rust | ≥ 1.97.0 (see `rust-toolchain.toml`) | `rustup install 1.97.0` |
| ffmpeg | ≥ 4.x with `zmbv` codec | `ffmpeg -codecs 2>/dev grep -i zmbv` |
| Node.js | ≥ 18 (22 recommended) | For the Vite web player |
| npm | ≥ 8 (ships with Node ≥ 18) | `npm install` |
| wasm-pack | ≥ 0.12 | Build WASM decoder + encoder binaries |
| Docker/Podman | Any recent version | For production deploy |

---

### 1.1 Local Dev Quick Start

The fastest way to see the platform running is the local dev script,
which launches RustFS (S3-compatible storage), the encode farm, and the
web player in one command:

```bash
cd backend/deploy/dev
./up.sh
```

This starts:
- **RustFS** on `localhost:9000` (S3 API) and `localhost:9001` (console)
- **Encode farm** on `localhost:8000` (pipeline dashboard)
- **Web player** on `localhost:5173` (Vite dev server with hot reload)

The script creates `media.lowres.stream` and `upload.lowres.stream` buckets
automatically, sets dummy credentials, and wires everything together.

See [`backend/deploy/dev/README.md`](../backend/deploy/dev/README.md) for detailed
options and `./down.sh` to tear everything down.

## 2. Environment Variables

### 2.1 Core Variables

These are the minimum needed to run the platform. Copy
[`backend/deploy/staging/.env.example`](../backend/deploy/staging/.env.example) to `.env`:

```bash
cp backend/deploy/staging/.env.example .env
```

| Variable | Required | Default | What it does |
|---|---|---|---|
| `MEDIA_BASE_URL` | ⚠️ Yes | — | S3-compatible object store endpoint. Example: `https://s3.us-east-1.amazonaws.com` |
| `MEDIA_BUCKET` | ⚠️ Yes | `media.lowres.stream` | S3 bucket for serving `.zmbc` files, thumbnails, and `catalog.json` |
| `S3_REGION` | Yes | `us-east-1` | S3 region for path-style addressing |
| `S3_ACCESS_KEY` | Yes | — | Write-capable S3 access key (farm uploads, presigned URL backend) |
| `S3_SECRET_KEY` | Yes | — | Paired secret key |
| `WEB_PORT` | No | `80` | Port for the nginx web player container |
| `UPLOAD_BUCKET` | No | `upload.lowres.stream` | Bucket for the upload portal's presigned POST flow |
| `NODE_VERSION` | No | `22` | Node.js version for the Docker build stage |

### 2.2 Web Player Globals (VM-level)

The web player reads these from `window.*` globals. They must be injected
into the SPA at serve time. The nginx config (`backend/deploy/staging/nginx.conf`) uses
`envsubst` to template a small inline script into the HTML — add these to
the `environment` block in `backend/deploy/staging/compose.yaml`:

```yaml
# compose.yaml
services:
  web:
    environment:
      ZMBC_S3_UPLOAD_URL: "${ZMBC_S3_UPLOAD_URL}"
      ZMBC_CDN_BASE_URL: "${ZMBC_CDN_BASE_URL:-https://s3.amazonaws.com/media.my-site.example}"
      ZMBC_S3_UPLOAD_BUCKET: "${ZMBC_S3_UPLOAD_BUCKET:-upload.my-site.example}"
```

Then in your `.env`:
```bash
ZMBC_S3_UPLOAD_URL=https://s3.amazonaws.com/upload.my-site.example
ZMBC_CDN_BASE_URL=https://s3.amazonaws.com/media.my-site.example
ZMBC_S3_UPLOAD_BUCKET=upload.my-site.example
```

For manual/non-Docker deploys, inject them via a server-side templating
step or a `config.js` file:

```html
<script>
  window.ZMBC_S3_UPLOAD_URL = "https://s3.amazonaws.com/upload.my-site.example";
  window.ZMBC_CDN_BASE_URL = "https://s3.amazonaws.com/media.my-site.example";
  window.ZMBC_S3_UPLOAD_BUCKET = "upload.my-site.example";
</script>
```

| Global | Purpose |
|---|---|
| `window.ZMBC_S3_UPLOAD_URL` | Presigned POST endpoint for the upload portal |
| `window.ZMBC_S3_UPLOAD_BUCKET` | Bucket name shown in the upload UI |
| `window.ZMBC_CDN_BASE_URL` | CDN base URL for watch/studio links after upload |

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
| Page header subtitle | `watch.ts`, `upload.ts`, `studio.ts` logo-sub |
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
| `frontend/zmbc-web-player/public/manifest.json` | PWA manifest `title`, `short_name` | `"lowres.stream Archive"` |
| `frontend/zmbc-web-player/public/manifest.schema.json` | Schema `$id` URI | `"https://lowres.stream/..."` |
| `backend/zmbc-encode-farm/templates/index.html` | Farm dashboard link | `lowres.stream/studio` |
| `README.md` | Project description | Links to `lowres.stream` |
| `docs/ARCHITECTURE.md` | Deployment examples | `lowres.stream` hostnames |
| `VERSIONING.md`, `CHANGELOG.md` | Doc titles | `— lowres.stream` |
| `docs/TESTS.md`, `docs/DEPS.md` | Doc titles | `— lowres.stream` |
| `rustfmt.toml`, `deny.toml` | Config comments | `lowres.stream workspace` |
| `backend/deploy/dev/up.sh` | Bucket defaults | `MEDIA_BUCKET`, `UPLOAD_BUCKET` |

### 3.2 Module Docstrings (Cosmetic)

These internal doc comments mention the domain but don't affect functionality:

- `frontend/zmbc-web-player-shared/src/theme.ts` — `Theme management for the lowres.stream web players`
- `frontend/zmbc-web-player-shared/src/shaders.ts` — `WebGL fragment shaders for the lowres.stream player`
- `frontend/zmbc-web-player/src/simple-player.ts` — `ZMBC web player — state machine...`

### 3.3 Encode Farm Template (internal dashboard)

**File:** `backend/zmbc-encode-farm/templates/index.html`

```html
— Use the Studio (<a href="/player/#/studio">lowres.stream/studio</a>) to review
```

### 3.4 Repo-level Branding (optional)

These don't affect functionality but are worth updating for a clean fork.
See the table in [`backend/deploy/staging/.env.example`](../backend/deploy/staging/.env.example) for the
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
      "ExposeHeaders": ["Content-Range"],
      "MaxAgeSeconds": 3600
    }
  ]
}
```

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

### 4.5 Local Dev S3 (RustFS)

For local development, `backend/deploy/dev/up.sh` starts a RustFS S3-compatible
server with the correct bucket layout automatically:

```bash
cd backend/deploy/dev && ./up.sh
```

This creates `media.lowres.stream` and `upload.lowres.stream` buckets on
`localhost:9000` with dummy credentials. Override the bucket names via
`MEDIA_BUCKET` and `UPLOAD_BUCKET` env vars to match your brand.

---

## 5. Deployment

### 5.1 Docker Compose (Production)

```bash
# 1. Build the web player
cd frontend/zmbc-web-player && npm run build && cd ..

# 2. Copy and fill in your .env
cp backend/deploy/staging/.env.example .env
# edit .env with your MEDIA_BASE_URL, S3 credentials, etc.

# 3. Deploy
podman-compose -f backend/deploy/staging/compose.yaml up -d
# or: docker compose -f backend/deploy/staging/compose.yaml up -d
```

The compose file builds a multi-stage Docker image:
1. **Builder stage** — Node.js 22, builds Vite app
2. **Runtime stage** — nginx:alpine, serves the built app + proxies S3

### 5.2 nginx Configuration

The nginx config (`backend/deploy/staging/nginx.conf`) serves:

- **`/`** — the Vite SPA (browse grid, watch page, studio, upload portal)
- **`/{media-bucket}/`** — proxied to S3 for `.zmbc`, thumbnails, `catalog.json`
- **`/manifest.json`** — proxied to S3
- Standard headers: CORS, security headers, compression

Update the `proxy_pass` URLs to point to your S3 endpoint.

### 5.3 Manual Deploy (No Docker)

```bash
# Build the web player
cd frontend/zmbc-web-player
npm run build       # outputs to dist/

# Serve with any static file server
npx serve dist/ -l 8080

# Or deploy to Cloudflare Pages, Vercel, Netlify, S3 static hosting...
```

For the media proxy (Range request support), you'll need either:
- Direct S3 URLs (configure `MEDIA_BASE_URL` to the bucket endpoint)
- A CDN that supports Range requests (CloudFront, bunny.net, etc.)
- A reverse proxy (nginx, Caddy) configured per `backend/deploy/staging/nginx.conf`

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
[`frontend/zmbc-web-player/public/manifest.schema.json`](../frontend/zmbc-web-player/public/manifest.schema.json).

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
| Web player shows "Range-request streaming is not available" | S3/nginx missing `Accept-Ranges: bytes` header | Check CORS exposes `Content-Range`; verify nginx/cloudfront config |
| Upload fails with 403 | Presigned URL expired or S3 credentials wrong | Check `S3_ACCESS_KEY`/`S3_SECRET_KEY`; reduce clock skew |
| "No footer index found" | `.zmbc` file encoded without `--footer-index` (default off?) | Re-encode with `--footer-index` (it's the default) |
| Browse grid empty | `catalog.json` missing or wrong URL | Verify `MEDIA_BASE_URL` + bucket has `catalog.json` |
| Encoder WASM fails to load | WASM binary not built | `cd crates/zmbc-encoder-wasm && wasm-pack build` |
| CORS error in console | S3 bucket CORS not configured | See §4.2 |
| Health check fails in Docker | `curl` not installed in container image | Ensure `Containerfile.web` installs curl (it does as of the latest revision) |

---

## 10. Feature Matrix

| Feature | Status | Configuration Needed |
|---|---|---|
| Browse grid | ✅ Works | `catalog.json` in media bucket |
| Watch page (streaming) | ✅ Works | S3 with Range support |
| In-browser encoder | ✅ Works | WASM binaries built |
| Upload portal | ✅ Works | Presigned POST endpoint, S3 bucket |
| Studio (metadata editor) | ✅ Works | Pouët API (public, no key needed) |
| Encode farm (batch) | ✅ Works | Python deps + ffmpeg |
| Desktop player | ✅ Works | Native binary |
| SceneID auth | 🔜 Planned | Backend API + OAuth client |
| Upstash Redis (social) | 🔜 Planned | Upstash REST token |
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
| GitHub Issues | [github.com/kassoulet/zmbv/issues](https://github.com/kassoulet/zmbv/issues) |
| Architecture docs | [`docs/ARCHITECTURE.md`](ARCHITECTURE.md) |
| Format spec | [`docs/FORMAT.md`](FORMAT.md) |
| Roadmap | [`docs/ROADMAP.md`](ROADMAP.md) |
| Example deployment | [`lowres.stream`](https://lowres.stream) |
