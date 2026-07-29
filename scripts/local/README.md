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

1. **Pre-flight checks** — verifies podman, python3 + uvicorn, node + npm
2. **RustFS** — starts an S3-compatible object store container via podman (port
   9000, console on 9001), creates the `zmbc` bucket, sets public-read + CORS
   policy using MinIO Client (`mc`)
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
| **MinIO Client (`mc`)** | Recommended | Used for automatic bucket setup; without it, you must create the bucket manually |
| `pip install -r zmbc-encode-farm/requirements.txt` | **Yes** | Installs uvicorn + farm deps |

### Configuration (via env vars)

| Env var | Default | Description |
|---|---|---|
| `RUSTFS_ACCESS_KEY` | `rustfsadmin` | RustFS root access key |
| `RUSTFS_SECRET_KEY` | `rustfsadmin` | RustFS root secret key |
| `RUSTFS_DATA_DIR` | `/tmp/zmbv-rustfs-data` | Where RustFS stores data on disk |
| `RUSTFS_LOGS_DIR` | `/tmp/zmbv-rustfs-logs` | Where RustFS writes logs |
| `S3_BUCKET` | `zmbc` | S3 bucket name |
| `S3_REGION` | `us-east-1` | S3 region |
| `FARM_CONFIG` | `zmbc-encode-farm/config.yaml` | Farm config path |
| `WEB_PORT` | `5173` | Vite dev server port |

### Manual bucket setup (without `mc`)

If you don't have the MinIO Client installed, `up.sh` will warn and skip
automatic bucket creation. After RustFS is running, create the bucket manually:

```bash
# Install mc: https://min.io/docs/minio/linux/reference/minio-mc.html
mc alias set local http://localhost:9000 rustfsadmin rustfsadmin --api S3v4
mc mb local/zmbc
mc anonymous set download local/zmbc
```

## Benchmark Scripts

| Script | Does |
|---|---|
| `zmbv-benchmark.sh` | Compression benchmarks with HTML reports |
| `zmbv-historical-benchmark.sh` | Per-commit benchmark tracking |
| `gen_bench_gops.sh` | Generate benchmark GOP data |
| `_regenerate_history.py` | Regenerate benchmark history HTML |

These depend on local capture directories and are not part of the CI pipeline.
