# zmbc-encode-farm

Lightweight local orchestrator and web dashboard for batch video processing.

> ⚠️ **Trust boundary.** The dashboard is an **unauthenticated operator tool** —
> its admin routes (`POST /api/restart`, `POST /settings`, `POST /api/jobs/remove`,
> `GET /logs/{filename}`) can cancel workers, rewrite config, delete jobs and
> read logs. It therefore binds to **localhost by default** (`FARM_HOST`, default
> `127.0.0.1`) and must only ever be reached from a trusted network or through a
> reverse proxy that adds its own auth. Do not expose port 8000 directly.

## Pipelines

```
AVI (avi-raw/)
 │
 ├─> [metadata worker] ──> Pouët API lookup ──> interactive review (/metadata)
 │
 ├─> [MKV worker] ──> avi-to-mkv.sh ──> outputs/youtube-upload/{name}/
 │                                           ├── {name}.mkv
 │                                           └── {name}.thumb.png
 │
 └─> [ZMBC worker] ──> avi-to-zmbc.sh ──> outputs/lowres-stream/{name}/
 │                                           └── {name}.zmbc
 │
 └─> [Concat worker] ──> zmbc-encoder encode ──> outputs/lowres-stream/{prod_name}.zmbc
                                                (for multi-part productions)
```

Files sharing a production name (e.g. `astral_001`, `astral_004`) are **auto-grouped** into concat groups and encoded as a single concatenated ZMBC with `--multi-res` and `--loose-concat`.

## How it works

1. AVI files land in `incoming_dir` (configurable, defaults to `avi-raw/`)
2. A **scanner** detects new `.avi` files every `scan_interval` seconds
3. **Metadata worker** looks up Pouët API for each capture using filename-derived production names
4. User reviews and confirms candidates on the `/metadata` page
5. Once metadata is **confirmed**, MKV and ZMBC workers pick up jobs
6. Files sharing a confirmed production name with ≥2 members form a **concat group** — encoded as one ZMBC instead of individually
7. Confirmed metadata **propagates** automatically to all members of the same concat group (both on confirm and on scanner ticks)
8. A **web dashboard** shows summary cards, per-task progress with elapsed timing, active workers, concat groups, and recent activity

## Features

- **Settings page** (`/settings`): configure zstd level (1-19), enable/disable MKV/ZMBC pipelines, set worker counts per pipeline, toggle multi-res and force-integer-zoom
- **Restart Now** button: apply pipeline toggles and worker counts without restarting the server
- **Per-task progress table**: live-updating dashboard showing each file's MKV/ZMBC state with elapsed/ duration
- **Per-video output folders**: each video's outputs (MKV, thumbnail, ZMBC) are grouped in a named subfolder
- **Keyframe thumbnails**: automatically extracted from the first I-frame via ffmpeg (configurable via `extract_thumbnails`)
- **Auto-grouping**: multi-part captures (e.g. `astral_001`–`astral_006`) are grouped into concat groups by filename-derived production name
- **Metadata propagation**: confirming metadata for one file in a concat group immediately syncs it to all group members
- **Multi-resolution support**: each input keeps its native resolution in concat encodes (`--multi-res`)
- **Integer zoom detection**: detects block-aligned integer scaling for better compression (`--force-integer-zoom`)

## Tech

- Python 3.12 + FastAPI + Jinja2 + PyYAML
- Server-rendered HTML with HTMX polling (auto-refresh every 5s)
- No database — the filesystem is authoritative
- Workers: MKV (shell → ffmpeg), ZMBC (shell → zmbc-encoder), Metadata (Pouët API), Concat (zmbc-encoder encode)

## Setup

```bash
cd zmbc-encode-farm
pip install -r requirements.txt
cp config.yaml config.local.yaml   # edit to match your paths

# Start with a specific config:
ZMBC_FARM_CONFIG=config.local.yaml python app.py

# Or with test config (zstd:1, fast encodes):
ZMBC_FARM_CONFIG=config.test.yaml python app.py
```

Default config loads from `config.yaml` or `$ZMBC_FARM_CONFIG`.

## Config

```yaml
# How often the scanner polls for new files (seconds)
scan_interval: 10

# Pipeline toggles — set to false to skip an encoder entirely
mkv_enabled: true
mkv_workers: 4
zmbc_enabled: true
zmbc_workers: 2

# Metadata / Concat workers
metadata_workers: 1
concat_workers: 1

# Audio codec for concat encodes: flac (default) or opus
concat_audio_codec: flac
concat_opus_bitrate: 128

# Multi-resolution support — keep each input's native resolution
multi_res: true

# Force integer-zoom detection — even for native DOS resolutions
force_integer_zoom: false

# Zstd compression level: 1 (fast) for testing, 19 (best) for production
zstd_level: 19

# Extract keyframe thumbnails from source videos
extract_thumbnails: true

# Pipeline commands (use {input} placeholder for the source file path)
mkv_command: "./avi-to-mkv.sh {input}"
zmbc_command: "./avi-to-zmbc.sh {input}"

# Directories
data_dir: "./data"
incoming_dir: "/path/to/avi-raw"
```

See `config.yaml` for every option and its default.

## Dashboard

| Page | Route | Description |
|------|-------|-------------|
| Health | `/health` | Liveness probe (like the presign relay): `{status, service, jobs, active_workers, total_workers}` — a monitor can detect "up but stalled" (queued jobs, no active workers) |
| Dashboard | `/` | Summary cards, pipeline progress, per-task table, workers, concat groups, activity log |
| Settings | `/settings` | Zstd level, pipeline toggles, worker counts, encoding options, restart |
| Metadata | `/metadata` | Pouët candidate review and confirmation |
| Report | `/report` | Per-file compression report with MKV/ZMBC comparison |
| Failed | `/failed` | Failed jobs with log links |
| Video Info | `/video/{filename}` | Per-file detail page with settings and pipeline status |
| Logs | `/logs/{filename}` | Raw encode logs (path stays inside `data_dir/logs` — traversal rejected) |

> Set `FARM_HOST` (default `127.0.0.1`) to bind the dashboard to another
> interface when a reverse proxy fronts it.

