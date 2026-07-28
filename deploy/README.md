# zmbc.stream — Deployment

Deploy the web player and RustFS S3 media server using **podman** and **podman-compose**.

## Architecture

```
                   ┌──────────────┐
                   │   Browser    │
                   └──────┬───────┘
                          │ :80
                   ┌──────▼───────┐
                   │  nginx (web) │  ← Vite-built SPA
                   └──────┬───────┘
                          │ proxy_pass to RustFS
                          │
                   ┌──────▼───────┐
                   │  rustfs (s3) │  ← S3-compatible object store
                   └──┬───────┬───┘
                      │       │
                      │       │ S3 API (port 9000)
                      │       │
              ┌───────▼───┐ ┌─▼──────────────┐
              │ RustFS    │ │  encode farm   │ ← LOCAL (not containerized)
              │ internal  │ │  ─ uploads via │
              │ data      │ │  S3 API (Rust  │
              │ store     │ │  object_store) │
              └───────────┘ │                │
                            └────────────────┘
                                   │
                                   │ mc-init (one-shot)
                                   ▼
                            ┌──────────────┐
                            │  Bucket init │ ← Creates "zmbc" bucket
                            └──────────────┘
```

- **web** — nginx container serving the built web player SPA, proxying media requests to RustFS
- **rustfs** — [RustFS](https://github.com/rustfs/rustfs), a high-performance S3-compatible object storage server written in Rust. Replaces the previous static-web-server
- **mc-init** — one-shot MinIO Client container that creates the `zmbc` S3 bucket on first startup
- **encode farm** — stays **local** (not containerized); uploads output to RustFS via the `object_store` crate (Rust subprocess)

### Bucket layout

RustFS serves a single bucket named **`zmbc`** with these object prefixes:

```
zmbc/
├── zmbc-tv/manifest.json        # Global video catalog
├── zmbc-tv/demo.zmbc            # Encoded video files
├── data/demo/.meta.json         # Per-video enriched metadata
├── data/demo/frame_0000.png     # Thumbnail candidates
├── data/demo/.thumb.png         # Selected thumbnail
└── ...
```

This mirrors the original data directory layout for backward compatibility.

## Prerequisites

- [Podman](https://podman.io/) ≥ 4.x
- [podman-compose](https://github.com/containers/podman-compose) (or `pip install podman-compose`)
- Encode farm running locally (see project root README)

## Quick Start

1. **Prepare the RustFS data directory:**

   RustFS runs as non-root user `UID 10001:GID 10001` inside the container.
   Ensure the data directory is owned by this user:

   ```bash
   mkdir -p data/rustfs
   sudo chown 10001:10001 data/rustfs
   ```

2. **Copy and tweak env vars:**

   ```bash
   cp .env.example .env
   # Edit WEB_PORT, RUSTFS_S3_PORT, SHARED_DATA_DIR as needed
   ```

3. **Start the services:**

   ```bash
   podman-compose up -d
   ```

   This starts nginx, RustFS, and the mc-init container (which creates the
   `zmbc` bucket and sets it to public-read).

4. **Open the web player:**

   ```
   http://localhost:80
   ```

5. **Access the RustFS management console:**

   ```
   http://localhost:9001
   ```
   Default login: `rustfsadmin` / `rustfsadmin`

6. **Stop:**

   ```bash
   podman-compose down
   ```

## Configuration

| Env var | Default | Description |
|---------|---------|-------------|
| `WEB_PORT` | `80` | Port for the web player (nginx) |
| `RUSTFS_S3_PORT` | `9000` | Port for the RustFS S3 API |
| `RUSTFS_CONSOLE_PORT` | `9001` | Port for the RustFS management console |
| `SHARED_DATA_DIR` | `../data` | Path to the encode farm's output directory |
| `RUSTFS_DATA_DIR` | `../data/rustfs` | RustFS object storage directory |
| `RUSTFS_ACCESS_KEY` | `rustfsadmin` | S3 API access key |
| `RUSTFS_SECRET_KEY` | `rustfsadmin` | S3 API secret key |
| `MEDIA_BASE_URL` | `http://rustfs:9000` | Internal URL of the RustFS S3 API |
| `NODE_VERSION` | `22` | Node.js version for the build stage |

## Building the Web Player

The `Containerfile.web` uses a multi-stage build:

1. **Stage 1 (builder):** Installs dependencies, builds the WASM decoder + encoder, runs `vite build`
2. **Stage 2 (nginx):** Copies the built static files + nginx config with env var substitution

To rebuild after code changes:

```bash
podman-compose build web
podman-compose up -d
```

## Media Server — RustFS

The media server is [RustFS](https://github.com/rustfs/rustfs), a high-performance
S3-compatible object storage server written in Rust. It replaces the previous
`static-web-server` (static file server).

### Key features

- **S3-compatible API** — use any S3 SDK or CLI tool (`aws-sdk-s3`, `object_store`,
  `mc`, `aws-cli`, `boto3`) to interact with the media store
- **Range request support** — required for streaming .zmbc playback (S3 natively
  supports Range requests)
- **Management console** — web UI at port 9001 for browsing objects and configuring
  the server
- **Presigned URLs** — generate temporary access URLs for browser uploads

### Interacting with RustFS

Using MinIO Client (`mc`):

```bash
mc alias set zmbc http://localhost:9000 rustfsadmin rustfsadmin --api S3v4
mc ls zmbc/zmbc
mc cp demo.zmbc zmbc/zmbc/zmbc-tv/
```

Using the `object_store` crate (Rust):

```rust
use object_store::ObjectStore;
use object_store::aws::AmazonS3Builder;

let store = AmazonS3Builder::new()
    .with_bucket_name("zmbc")
    .with_endpoint("http://localhost:9000")
    .with_access_key_id("rustfsadmin")
    .with_secret_access_key("rustfsadmin")
    .with_allow_http(true)
    .build()?;
```

### Troubleshooting

**Permission denied when starting RustFS:** Ensure the `RUSTFS_DATA_DIR` host
directory is owned by UID 10001:GID 10001:

```bash
sudo chown -R 10001:10001 data/rustfs
```

**Buckets not created:** If the `mc-init` container failed, run it manually:

```bash
podman-compose run mc-init
```

**Uploads fail with 403:** The bucket is set to public-read for serving files.
For write operations, use the access keys (`RUSTFS_ACCESS_KEY` / `RUSTFS_SECRET_KEY`).
