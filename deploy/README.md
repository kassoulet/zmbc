# zmbc.stream — Deployment

Deploy the web player with any **S3-compatible object store** as the media
backend, using **podman** and **podman-compose**.

## Architecture

```
                   ┌──────────────┐
                   │   Browser    │
                   └──────┬───────┘
                          │ :80
                   ┌──────▼───────┐
                   │  nginx (web) │  ← Vite-built SPA
                   └──────┬───────┘
                          │ proxy_pass to S3
                          │
                   ┌──────▼──────────────────┐
                   │  S3-compatible          │
                   │  object store           │
                   │  (e.g. RustFS, AWS S3)  │
                   └─────────────────────────┘
                          ▲
                          │ S3 API
              ┌───────────┴──────────────┐
              │  encode farm             │ ← LOCAL (not containerized)
              │  ─ uploads via           │
              │  S3 API (Rust            │
              │  object_store crate)     │
              └──────────────────────────┘
```

- **web** — nginx container serving the built web player SPA, proxying media
  requests to the S3-compatible object store
- **S3-compatible object store** — provides the media bucket. Any S3-compatible
  backend works: **RustFS** (recommended for local dev), AWS S3, etc.
- **encode farm** — stays **local** (not containerized); uploads output files
  directly to S3 via the `object_store` crate (Rust subprocess)

### Bucket layout

The S3 bucket uses these object prefixes:

```
{BUCKET}/
├── zmbc-tv/manifest.json        # Global video catalog
├── zmbc-tv/demo.zmbc            # Encoded video files
├── data/demo/.meta.json         # Per-video enriched metadata
├── data/demo/frame_0000.png     # Thumbnail candidates
├── data/demo/.thumb.png         # Selected thumbnail
└── ...
```

## Prerequisites

- [Podman](https://podman.io/) ≥ 4.x
- [podman-compose](https://github.com/containers/podman-compose) (or `pip install podman-compose`)
- **S3-compatible object store** with a bucket created, public-read access
  configured, and CORS policy set
- Encode farm running locally (see project root README)

## S3 Bucket Setup (One-Time)

These steps are provider-specific but follow the same pattern for any
S3-compatible store. Below is a generic example using curl with AWS SigV4:

```bash
# 1. Configure your S3 credentials
export AWS_ACCESS_KEY_ID=YOUR_ACCESS_KEY
export AWS_SECRET_ACCESS_KEY=YOUR_SECRET_KEY

# 2. Create bucket
curl -X PUT \
  --aws-sigv4 "aws:amz:us-east-1:s3" \
  --user "$AWS_ACCESS_KEY_ID:$AWS_SECRET_ACCESS_KEY" \
  https://s3.REGION.example.com/zmbc

# 3. Set public-read policy
curl -X PUT \
  --aws-sigv4 "aws:amz:us-east-1:s3" \
  --user "$AWS_ACCESS_KEY_ID:$AWS_SECRET_ACCESS_KEY" \
  -H "Content-Type: application/json" \
  -d '{"Version":"2012-10-17","Statement":[{"Effect":"Allow","Principal":"*","Action":"s3:GetObject","Resource":"arn:aws:s3:::zmbc/*"}]}' \
  https://s3.REGION.example.com/zmbc?policy

# 4. Set CORS policy (required for browser access)
curl -X PUT \
  --aws-sigv4 "aws:amz:us-east-1:s3" \
  --user "$AWS_ACCESS_KEY_ID:$AWS_SECRET_ACCESS_KEY" \
  -H "Content-Type: application/xml" \
  -d '<?xml version="1.0" encoding="UTF-8"?><CORSConfiguration xmlns="http://s3.amazonaws.com/doc/2006-03-01/"><CORSRule><AllowedOrigin>*</AllowedOrigin><AllowedMethod>GET</AllowedMethod><AllowedMethod>HEAD</AllowedMethod><AllowedMethod>PUT</AllowedMethod><AllowedMethod>POST</AllowedMethod><AllowedHeader>*</AllowedHeader></CORSRule></CORSConfiguration>' \
  https://s3.REGION.example.com/zmbc?cors

# 5. Upload a test file
curl -X PUT \
  --aws-sigv4 "aws:amz:us-east-1:s3" \
  --user "$AWS_ACCESS_KEY_ID:$AWS_SECRET_ACCESS_KEY" \
  -T demo.zmbc \
  https://s3.REGION.example.com/zmbc/zmbc-tv/demo.zmbc
```

## Quick Start

1. **Copy and configure environment:**

   ```bash
   cp .env.example .env
   # Fill in:
   #   MEDIA_BASE_URL  — your S3 endpoint (e.g. https://s3.REGION.example.com)
   #   S3_BUCKET       — your bucket name (e.g. zmbc)
   #   S3_ACCESS_KEY   — your S3 access key
   #   S3_SECRET_KEY   — your S3 secret key
   #   S3_REGION       — your S3 region
   ```

2. **Start the web player:**

   ```bash
   podman-compose up -d
   ```

   This starts nginx, which serves the SPA and proxies media requests to
   your S3 bucket.

3. **Open the web player:**

   ```
   http://localhost:80
   ```

4. **Stop:**

   ```bash
   podman-compose down
   ```

## Configuration

| Env var | Required | Description |
|---------|----------|-------------|
| `WEB_PORT` | No (default `80`) | Port for the web player (nginx) |
| `MEDIA_BASE_URL` | **Yes** | S3 API endpoint (e.g. `https://s3.REGION.example.com`) |
| `S3_BUCKET` | **Yes** | S3 bucket name (e.g. `zmbc`) |
| `S3_REGION` | **Yes** | S3 region (e.g. `us-east-1`) |
| `S3_ACCESS_KEY` | **Yes** | S3 access key (from your provider) |
| `S3_SECRET_KEY` | **Yes** | S3 secret key (from your provider) |
| `NODE_VERSION` | No (default `22`) | Node.js version for the build stage |
| `ZMBC_S3_UPLOAD_URL` | For upload portal | Presigned POST endpoint URL |
| `ZMBC_CDN_BASE_URL` | For CDN links | Public CDN base for watch/studio links |

> **Note:** `S3_ACCESS_KEY` and `S3_SECRET_KEY` are not directly used by nginx
> (which proxies public reads). They are required by the Rust `object_store`
> crate for write operations (farm uploads, presigned URLs). Set them in the
> farm's environment or the web player container if using presigned uploads.

## Building the Web Player

The `Containerfile.web` uses a multi-stage build:

1. **Stage 1 (builder):** Installs dependencies, builds the WASM decoder + encoder, runs `vite build`
2. **Stage 2 (nginx):** Copies the built static files + nginx config with env var substitution

To rebuild after code changes:

```bash
podman-compose build web
podman-compose up -d
```

## Local Dev

For local development without a cloud provider, use **RustFS** as a
drop-in S3 backend. There is also a convenience script that starts all
services automatically (see below).

### Option 1: RustFS (recommended)

[RustFS](https://github.com/rustfs/rustfs) is an S3-compatible object store
written in Rust — Apache 2.0 licensed, lightweight, and purpose-built for
local development. Run via podman:

```bash
# Create data directories
mkdir -p /tmp/zmbv-rustfs-data/{rustfs0,rustfs1,rustfs2,rustfs3}
mkdir -p /tmp/zmbv-rustfs-logs

# Run RustFS via podman
podman run -d --name zmbv-rustfs \
  -p 9000:9000 -p 9001:9001 \
  -e RUSTFS_ACCESS_KEY=rustfsadmin \
  -e RUSTFS_SECRET_KEY=rustfsadmin \
  -e RUSTFS_VOLUMES=/data/rustfs{0..3} \
  -v /tmp/zmbv-rustfs-data/rustfs0:/data/rustfs0:Z,U \
  -v /tmp/zmbv-rustfs-data/rustfs1:/data/rustfs1:Z,U \
  -v /tmp/zmbv-rustfs-data/rustfs2:/data/rustfs2:Z,U \
  -v /tmp/zmbv-rustfs-data/rustfs3:/data/rustfs3:Z,U \
  -v /tmp/zmbv-rustfs-logs:/app/logs:Z,U \
  rustfs/rustfs:latest

# Set env vars for local dev
export MEDIA_BASE_URL=http://localhost:9000
export S3_BUCKET=zmbc
export S3_ACCESS_KEY=rustfsadmin
export S3_SECRET_KEY=rustfsadmin
export S3_REGION=us-east-1
```



### One-command setup (all services)

For the quickest local dev experience, use the convenience script that starts
RustFS, the encode farm, and the webplayer dev server all at once:

```bash
bash scripts/local/up.sh
```

This starts everything, creates the S3 bucket automatically, and sets all
env vars. Press `Ctrl+C` to stop.

See [`scripts/local/README.md`](../scripts/local/README.md) for details and
configuration options.

## Troubleshooting

**CORS errors in browser:** Ensure the S3 bucket has CORS configuration
as shown in the setup steps above. The `AllowedOrigins` should match your
web player's origin (or use `"*"` for development).

**Range request not working:** Verify that `proxy_set_header Range $http_range`
is present in the nginx config. S3 natively supports Range requests — the
issue is usually a missing header passthrough.

**Upload fails with 403:** The bucket is set to public-read for serving files.
For write operations (farm uploads, presigned POST), you MUST use the access
keys (`S3_ACCESS_KEY` / `S3_SECRET_KEY`).
