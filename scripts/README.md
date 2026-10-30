# scripts/

Shell and Python helpers for working with the ZMBC pipeline.

## Running the project

| Script | Does |
|---|---|
| [`dev/setup.sh`](dev/setup.sh) | One-shot: install every dependency and build the whole monorepo (`--check` / `--rust` / `--wasm` / `--python` / `--web` / `--release`) |
| [`dev/up.sh`](dev/up.sh) | Launch the local stack — RustFS `:9000`, encode farm `:8000`, presign relay `:8001`, Vite dev server `:5173`. Config via [`dev/.env.example`](dev/.env.example) → `dev/.env` |

## Encoding

| Script | Does |
|---|---|
| `zmbc-encode.sh` | Batch-encode `.mkv` → `.zmbc` with GOP/Opus variants in parallel |
| `zmbc-concat.sh` | Concatenate multi-file captures into one `.zmbc` (probes + groups by spec) |
| `_zmbc-concat-lib.sh` | Shared grouping/probing helpers sourced by the two scripts above — not run directly |
| `zmbv-repack.sh` | Re-pack one DOSBox ZMBV+PCM `.avi` → ZMBV zlib-9 + FLAC in Matroska (lossless) |
| `zmbv-repack-all.sh` | Batch wrapper over `zmbv-repack.sh` for a whole directory |
| `zmbv-to-av1.sh` | Transcode one DOSBox ZMBV+PCM `.avi` → AV1 + Opus 128k in Matroska (lossy; libaom 4:4:4 CRF 20 with the screen-content tools, tuned for low-res game captures) |
| `zmbv-cut-avi.py` | Trim a ZMBV `.avi` to a frame range (fixture prep) |

## Guards (pre-commit / CI)

| Script | Does |
|---|---|
| `check-doc-drift.sh` | Wire-format constants in the Rust sources must appear in `docs/FORMAT.md` / `docs/ARCHITECTURE.md`; also fails on any `zmbc-encoder pack` reference (the subcommand is `encode`) |
| `check-mermaid.sh` | Mermaid diagrams must render on GitHub (contiguous `packet-beta` ranges, valid types) |
| `check-element-ids.sh` | Every `getElementById("…")` has a matching `id=` in the same file's template |
| `check-pages-config.sh` | The staging Pages config (`frontend/zmbc-web-platform/wrangler.toml`) agrees with `worker-ts/wrangler.toml` on the shared storage settings, names the same bucket in `R2_BUCKET_NAME` and its R2 binding, and carries no credential |
| `large-fixture-guard.sh` | Pre-push hook: reject files > 50 MiB |

## Fixtures and benchmarks

| Script | Does |
|---|---|
| `zmbv-gen-fixtures.sh` | Regenerate the synthetic test fixtures (`testsrc`, `testsrc2`, `mandelbrot`, `vfr-*`) from lavfi patterns |
| `clear.sh` | Remove local dev junk (`node_modules`, `.venv`, `target/`, wasm `pkg*`, caches; `--data` also clears farm/benchmark data) |
| [`bench/`](bench/) | Benchmarking scripts: `zmbv-benchmark.sh`, `zmbv-historical-benchmark.sh`, `gen_bench_gops.sh` |

## Catalog stress testing (browse grid at scale)

[`dev/stress-catalog.py`](dev/stress-catalog.py) simulates a catalog of
thousands of entries in the local dev object store: it multiplies the
current manifest N×, giving every duplicate its own id/title and its own
thumbgrid AVIF (same bytes, new key) while keeping the `.zmbc` video URL
unchanged. [`dev/measure-browse-memory.mjs`](dev/measure-browse-memory.mjs)
drives headless Chrome (via the frontend's playwright-core) and reports
JS heap / DOM nodes / renderer RSS per scale — the numbers that motivated
paging for the browse grid (see `docs/PERF.md`, "Memory baselines").

```bash
# Requires the local stack: scripts/dev/up.sh (or at least RustFS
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
