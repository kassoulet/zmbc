# ZMBC Video Platform — Production Deployment

This directory contains example production-grade deployment configuration
for the ZMBC Video Platform web player.

## Architecture

```
                    ┌──────────────┐
                    │   Browser    │
                    └──────┬───────┘
                           │ :443 (HTTPS)
                    ┌──────▼───────┐
                    │  nginx (web) │  ← Vite-built SPA
                    │  + SSL       │
                    └──────┬───────┘
                           │ proxy_pass to S3
                           │
                    ┌──────▼──────────────────┐
                    │  S3-compatible          │
                    │  object store           │
                    │  (e.g. AWS S3, MinIO)   │
                    └─────────────────────────┘
```

> **This is one of two supported topologies.** It puts a reverse proxy in front
> of the object store, so media is same-origin and no CORS is involved. The
> alternative is a **static host** — publish `frontend/zmbc-web-platform/dist` to
> Cloudflare Pages / Vercel / Netlify / S3 website hosting, set
> `ZMBC_MEDIA_BASE_URL` to the bucket's public URL, and let the browser read
> media directly (requires bucket CORS). Neither is deprecated; see
> `docs/DOWNSTREAM.md` §5.

**Components:**
- **nginx** — serves the built web player SPA, proxies media requests to S3,
  terminates TLS, adds security headers
- **S3-compatible object store** — stores `.zmbc` files, thumbnails, and
  `catalog.json`. Any S3-compatible backend works.

## Quick Start

```bash
# 1. Configure environment
cp .env.example .env
# Fill in: MEDIA_BASE_URL, MEDIA_BUCKET, VITE_SITE_TITLE

# 2. Deploy
docker compose up -d
```

## Cloudflare Pages — static-host deployment (no server)

This is the other supported prod topology and the one the upstream
`lowres.stream` instance uses: **Cloudflare Pages** serves the static SPA,
**Cloudflare R2** (with a public custom domain) serves the media. No nginx,
no TLS termination to operate. See `docs/DOWNSTREAM.md` §5.3 for the full
theory.

> **Dev vs prod.** Local development (`scripts/dev/up.sh`) is
> completely separate: it launches RustFS + the farm + the presign relay +
> the Vite dev server on localhost and never touches Cloudflare. The config
> below exists only for the prod publish.

### Continuous deployment

`.github/workflows/deploy-web-platform.yml` builds the WASM decoder + encoder
and the SPA, then publishes `frontend/zmbc-web-platform/dist` with the
`cloudflare/wrangler-action`. It is **opt-in**: the job is skipped entirely
unless the repo defines the `PAGES_PROJECT` variable, and it triggers on push
to `main` (or manual `workflow_dispatch`).

### One-time setup — GitHub repo settings

The workflow reads configuration from **Settings → Secrets and variables →
Actions** (not from a local `.env`); `examples/self-host/prod/cloudflare.env.example`
is a reference card for the exact names. Everything is scoped to the repo:

| Type | Name | Value |
|---|---|---|
| Variable | `PAGES_PROJECT` | existing Cloudflare Pages project name — **enables the workflow** |
| Variable | `ZMBC_MEDIA_BASE_URL` | public URL of the media bucket, e.g. `https://media.lowres.stream` — required (build fails if unset) |
| Variable | `ZMBC_CDN_BASE_URL` | optional; defaults to `ZMBC_MEDIA_BASE_URL` |
| Variable | `VITE_SITE_TITLE` | optional; site branding |
| Secret | `CLOUDFLARE_API_TOKEN` | token with "Cloudflare Pages: Edit" permission |
| Secret | `CLOUDFLARE_ACCOUNT_ID` | account the Pages project belongs to |

### Prerequisites on the bucket (R2)

- Attach a **public custom domain** to the R2 bucket (`r2.cloudflarestorage.com`
  is the credentialed API endpoint, not the browser URL) and hand that URL to
  `ZMBC_MEDIA_BASE_URL`.
- CORS allowing the site origin with `ExposeHeaders` including
  `Content-Range`, `Content-Length` **and** `Accept-Ranges` — omit any and
  seeking breaks silently (§4.2 in `docs/DOWNSTREAM.md`).

### First-deployment policy

The build bakes `ZMBC_DISABLE_UPLOAD=1` + `ZMBC_DISABLE_STUDIO=1` in: the
public site is **read-only**. Catalog edits happen only through the local
operator's catalog-admin application, which holds the S3 credentials.

## SSL / TLS

By default, nginx expects certificates at:
- `/etc/ssl/certs/zmbc.crt`
- `/etc/ssl/private/zmbc.key`

Replace these paths in `nginx.conf` or use a TLS-terminating reverse proxy
(Caddy, Traefik, Cloudflare, AWS ALB, etc.). The compose.yaml includes a
commented-out Caddy service for automatic Let's Encrypt certificates.

## Security Checklist

- [ ] SSL certificate configured and auto-renewing
- [ ] `Strict-Transport-Security` header set (HSTS preload)
- [ ] S3 bucket CORS configured (see `examples/self-host/staging/README.md`)
- [ ] S3 bucket policy restricts public access to read-only
- [ ] Secrets (S3 credentials) stored in `.env`, never committed
- [ ] Container runs as non-root (set `USER` in Containerfile if needed)
- [ ] Resource limits set in compose.yaml
- [ ] Log rotation configured (default: 10 MB per file, 3 files)
- [ ] Health check endpoint `/health` monitored

## Updating

```bash
# Rebuild with latest code
docker compose build --no-cache web
docker compose up -d

# Rolling update (if using swarm/kubernetes)
# docker service update --image my-registry/zmbc-web:latest zmbc_web
```
