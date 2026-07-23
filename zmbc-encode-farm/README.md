# zmbc-encode-farm

Lightweight local orchestrator and web dashboard for batch video processing.

## Pipelines

```
AVI
 ├─> MKV repack (ZMBV + FLAC)  ──> youtube-upload/
 └─> ZMBC encoding (ZMBZ + Opus) ──> zmbc.tv/
```

## How it works

1. Files land in `incoming/`
2. A **scanner** detects new `.avi` files every 10 seconds
3. **Metadata worker** looks up Pouët API for each capture (interactive review via `/metadata` page)
4. Once metadata is confirmed, **MKV workers** and **ZMBC workers** pick up jobs
5. A **web dashboard** shows progress, worker status, logs, and failure details

## Tech

- Python 3.12 + FastAPI + Jinja2 + PyYAML
- Server-rendered HTML with HTMX polling
- No database — the filesystem is authoritative
- Worker counts configurable per pipeline type

## Setup

```bash
cd zmbc-encode-farm
pip install -r requirements.txt
cp config.yaml.example config.yaml   # edit to match your paths
python app.py
```

## Config

```yaml
scan_interval: 10
mkv_workers: 4
zmbc_workers: 2
mkv_command: "./avi-to-mkv.sh {input}"
zmbc_command: "./avi-to-zmbc.sh {input}"
incoming_dir: "./incoming"
```

Full spec in [`specs.md`](specs.md).
