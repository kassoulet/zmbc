# scripts/local/

Personal development scripts — not needed to use the project.

## Local Development Infrastructure

One-command scripts to start and stop the full local dev environment
(**RustFS** S3-compatible object store + encode farm + webplayer Vite dev server):

```bash
# Start everything
bash scripts/local/up.sh

# Stop everything (interactive — confirms before stopping)
bash scripts/local/down.sh

# Stop everything (no confirmation, keep data)
bash scripts/local/down.sh -f

# Stop everything + delete RustFS temp data
bash scripts/local/down.sh --clean
```

### What `up.sh` does

1. **Pre-flight checks** — verifies podman, python3 + uvicorn, node + npm, and
   curl ≥ 7.75 (for `--aws-sigv4` S3 bucket setup)
2. **RustFS** — starts an S3-compatible object store container via podman (port
   9000, console on 9001) in single-volume mode. On first start, RustFS
   initializes IAM — the script waits up to 120s with a progress message every
   30s (actual first start: ~2–10s, up to 30–90s on a fresh start with VFS storage driver)
3. **Farm** — starts the Python FastAPI encode farm (port 8000) in the background,
   with `S3_ACCESS_KEY`/`S3_SECRET_KEY` pointing at the local RustFS instance
4. **Web** — starts the Vite dev server (port 5173) in the **foreground** with
   env vars pointing at local RustFS

Press `Ctrl+C` to stop everything (runs through the same cleanup).

### Prerequisites

| Tool | Required | Notes |
|---|---|---|
| **podman** ≥ 4.x | **Yes** | Container runtime for RustFS |
| **python3** ≥ 3.10 | **Yes** | Runs the encode farm |
| **node** ≥ 18 | **Yes** | Runs the Vite dev server |
| `pip install -r zmbc-encode-farm/requirements.txt` | **Yes** | Installs uvicorn + farm deps |
| **curl** ≥ 7.75 with SigV4 | **Yes** | Used for automatic S3 bucket setup via `--aws-sigv4` |

### Configuration (via env vars)

| Env var | Default | Description |
|---|---|---|
| `RUSTFS_ACCESS_KEY` | `rustfsadmin` | RustFS root access key |
| `RUSTFS_SECRET_KEY` | `rustfsadmin` | RustFS root secret key |
| `RUSTFS_DATA_DIR` | `/tmp/zmbv-rustfs-data` | Where RustFS stores data on disk |
| `RUSTFS_LOGS_DIR` | `/tmp/zmbv-rustfs-logs` | Where RustFS writes logs |
| `MEDIA_BUCKET` | `media.zmbc.stream` | S3 bucket for serving .zmbc media files |
| `UPLOAD_BUCKET` | `upload.zmbc.stream` | S3 bucket for upload portal |
| `S3_REGION` | `us-east-1` | S3 region |
| `FARM_CONFIG` | `zmbc-encode-farm/config.yaml` | Farm config path |
| `WEB_PORT` | `5173` | Vite dev server port |

### Manual bucket setup

`up.sh` auto-configures both S3 buckets automatically (see pre-flight check
above). If you need to set them up by hand — or if you're using an older curl
that lacks `--aws-sigv4` (upgrade to ≥ 7.75 recommended) — run these commands
after RustFS is ready:

```bash
# Create media bucket (serves .zmbc files, thumbnails, metadata)
curl -X PUT \
  --aws-sigv4 "aws:amz:us-east-1:s3" \
  --user "rustfsadmin:rustfsadmin" \
  http://localhost:9000/media.zmbc.stream

# Create upload bucket (receives uploads via the portal)
curl -X PUT \
  --aws-sigv4 "aws:amz:us-east-1:s3" \
  --user "rustfsadmin:rustfsadmin" \
  http://localhost:9000/upload.zmbc.stream

# Set public-read policy on media bucket
curl -X PUT \
  --aws-sigv4 "aws:amz:us-east-1:s3" \
  --user "rustfsadmin:rustfsadmin" \
  -H "Content-Type: application/json" \
  -d '{"Version":"2012-10-17","Statement":[{"Effect":"Allow","Principal":"*","Action":"s3:GetObject","Resource":"arn:aws:s3:::media.zmbc.stream/*"}]}' \
  http://localhost:9000/media.zmbc.stream?policy

# Set CORS policy on both buckets
curl -X PUT \
  --aws-sigv4 "aws:amz:us-east-1:s3" \
  --user "rustfsadmin:rustfsadmin" \
  -H "Content-Type: application/xml" \
  -d '<?xml version="1.0" encoding="UTF-8"?><CORSConfiguration xmlns="http://s3.amazonaws.com/doc/2006-03-01/"><CORSRule><AllowedOrigin>*</AllowedOrigin><AllowedMethod>GET</AllowedMethod><AllowedMethod>HEAD</AllowedMethod><AllowedMethod>PUT</AllowedMethod><AllowedMethod>POST</AllowedMethod><AllowedHeader>*</AllowedHeader></CORSRule></CORSConfiguration>' \
  http://localhost:9000/media.zmbc.stream?cors

curl -X PUT \
  --aws-sigv4 "aws:amz:us-east-1:s3" \
  --user "rustfsadmin:rustfsadmin" \
  -H "Content-Type: application/xml" \
  -d '<?xml version="1.0" encoding="UTF-8"?><CORSConfiguration xmlns="http://s3.amazonaws.com/doc/2006-03-01/"><CORSRule><AllowedOrigin>*</AllowedOrigin><AllowedMethod>GET</AllowedMethod><AllowedMethod>HEAD</AllowedMethod><AllowedMethod>PUT</AllowedMethod><AllowedMethod>POST</AllowedMethod><AllowedHeader>*</AllowedHeader></CORSRule></CORSConfiguration>' \
  http://localhost:9000/upload.zmbc.stream?cors
```

## Benchmark Scripts

| Script | Does |
|---|---|
| `zmbv-benchmark.sh` | Compression benchmarks with HTML reports |
| `zmbv-historical-benchmark.sh` | Per-commit benchmark tracking |
| `gen_bench_gops.sh` | Generate benchmark GOP data |
| `_regenerate_history.py` | Regenerate benchmark history HTML |

These depend on local capture directories and are not part of the CI pipeline.
