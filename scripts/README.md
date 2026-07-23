# scripts/

Batch shell scripts for working with the ZMBC pipeline.

## User-facing

| Script | Does |
|---|---|
| `zmbc-encode.sh` | Batch-encode `.mkv` → `.zmbc` with GOP/Opus variants in parallel |
| `zmbc-concat.sh` | Concatenate multi-file captures into one `.zmbc` (probes + groups by spec) |
| `zmbv-repack.sh` | Repack one legacy DOSBox `.avi` → optimized FLAC `.mkv` |
| `zmbv-import.sh` | Batch inspect + repack every legacy `.avi` in a directory |

## CI / dev

| Script | Does |
|---|---|
| `zmbv-gen-fixtures.sh` | Generate test fixtures from lavfi patterns + raw captures |
| `large-fixture-guard.sh` | Pre-push hook: reject staged files > 50 MiB |
| `check-doc-drift.sh` | Verify docs haven't drifted from live code |

## Verify

```bash
scripts/zmbc-encode.sh verify               # scan avi-zmbc/*.zmbc
scripts/zmbc-encode.sh verify --dir outputs/ # scan a directory
```

[`scripts/local/`](local/) contains personal/development scripts (compression benchmarks, historical benchmark tracking, GOP data generation).
