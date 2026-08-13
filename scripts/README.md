# scripts/

Batch shell scripts for working with the ZMBC pipeline.

## User-facing

| Script | Does |
|---|---|
| `zmbc-encode.sh` | Batch-encode `.mkv` → `.zmbc` with GOP/Opus variants in parallel |
| `zmbc-concat.sh` | Concatenate multi-file captures into one `.zmbc` (probes + groups by spec) |
| `clear.sh` | Remove local dev junk (`node_modules`, `.venv`, `target/`, wasm `pkg*`, caches; `--data` for farm/benchmark data) |

## CI / dev

| Script | Does |
|---|---|
| `zmbv-gen-fixtures.sh` | Generate test fixtures from lavfi patterns + raw captures |
| `large-fixture-guard.sh` | Pre-push hook: reject staged files > 50 MiB |
| `check-doc-drift.sh` | Verify docs haven't drifted from live code |

## Catalog stress testing (browse grid at scale)

[`dev/stress-catalog.py`](dev/stress-catalog.py) simulates a catalog of
thousands of entries in the local dev object store: it multiplies the
current manifest N×, giving every duplicate its own id/title and its own
thumbgrid AVIF (same bytes, new key) while keeping the `.zmbc` video URL
unchanged. [`dev/measure-browse-memory.mjs`](dev/measure-browse-memory.mjs)
drives headless Chrome (via the frontend's playwright-core) and reports
JS heap / DOM nodes / renderer RSS per scale — the numbers that motivated
paging for the browse grid (see docs/MEMORY.md "Catalog Scale Stress Test").

```bash
# Requires the local stack: backend/deploy/dev/up.sh (or at least RustFS
# on :9000 + the Vite dev server on :5173, started with MEDIA_BUCKET set).

python3 scripts/dev/stress-catalog.py --multiplier 1000 --measure   # 1000× + measure
python3 scripts/dev/stress-catalog.py --sweep 1,10,50,100,250,500,1000 --measure
python3 scripts/dev/stress-catalog.py --restore --clean            # restore original catalog
```

## Verify

```bash
scripts/zmbc-encode.sh verify               # scan avi-zmbc/*.zmbc
scripts/zmbc-encode.sh verify --dir outputs/ # scan a directory
```

[`scripts/local/`](local/) contains personal/development scripts (compression benchmarks, historical benchmark tracking, GOP data generation).
