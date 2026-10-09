# Self-hosted production example (nginx + object store)

**Community example, not built or tested by CI.** The supported deployment is
Cloudflare — the `worker-ts/` API plus the static SPA on Pages, deployed by
`.github/workflows/deploy-worker.yml` and `deploy-web-platform.yml`; see
[`docs/DOWNSTREAM.md`](../../../docs/DOWNSTREAM.md) §5.3. This directory is for
people who would rather serve the read-only SPA from their own nginx.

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

> It puts a reverse proxy in front of the object store, so media is
> same-origin and no CORS is involved. The alternative is a static host
> (Cloudflare Pages / Vercel / Netlify / S3 website hosting) with
> `ZMBC_MEDIA_BASE_URL` set to the bucket's public URL and bucket CORS
> configured — see `docs/DOWNSTREAM.md` §5.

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

The site is **read-only**: build with `ZMBC_DISABLE_UPLOAD=1` and
`ZMBC_DISABLE_STUDIO=1`. `cloudflare.env.example` lists the variable names the
Cloudflare Pages workflow reads, for reference.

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
