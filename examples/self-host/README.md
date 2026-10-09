# Self-hosting example (nginx + containers)

**Community example, not built or tested by CI.** The supported deployment
is Cloudflare: the `worker-ts/` API plus the static SPA on Pages, deployed by
`.github/workflows/deploy-*.yml` (see [`docs/DOWNSTREAM.md`](../../docs/DOWNSTREAM.md)).

These compose files serve the same SPA from nginx with your own S3-compatible
bucket, for people who would rather not use Cloudflare:

| Dir | What it is |
|---|---|
| [`prod/`](prod/README.md) | Read-only public site, media from a CDN/bucket |
| [`staging/`](staging/README.md) | Same, plus the upload + encode services |
| `studio/` | Local studio build (upload + studio views enabled) |

Each `compose.yaml` builds from the repository root.
