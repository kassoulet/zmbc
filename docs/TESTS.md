# Running the Tests

How to run each test suite, where the fixtures come from, and what CI checks.
For system packages (ffmpeg, Linux `-dev` headers, wasm-pack, Node) see
[`DEPS.md`](DEPS.md).

## Rust workspace

```bash
cargo test --workspace                     # fast: unit + integration, skips #[ignore]
cargo test -p zmbc-core                    # one crate
cargo test -p zmbc-core --test conformance_vectors   # one integration test binary
cargo test --workspace -- --ignored --nocapture      # include e2e (needs ffmpeg + fixtures)
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
```

- **Unit tests** live in `#[cfg(test)]` modules next to the code and use
  synthetic, in-process data (deterministic gradients, single-pixel deltas).
- **Integration tests** live in `crates/<crate>/tests/`. Each file is its own
  test binary (`--test <file-stem>`).
- **E2E tests** are `#[ignore]`d because they shell out to `ffmpeg`/`ffprobe`
  and need generated fixtures. They skip cleanly when either is missing. The
  main ones:

  ```bash
  # Lossless audio+video round-trip over the generated fixture matrix
  cargo test -p zmbc-encoder --test e2e_lossless_round_trip -- --ignored --nocapture
  # `zmbc-encoder verify` on every .zmbc in avi-zmbc/
  cargo test -p zmbc-encoder --test e2e_verify_all_fixtures -- --ignored --nocapture
  ```

- **Benchmarks** are also `#[ignore]`d; run them in release:

  ```bash
  cargo test -p zmbc-core --test gop_cache_benchmark --release -- --ignored --nocapture
  ```

### WASM crates

The wasm crates need explicit commands — `zmbc-encoder-wasm` is excluded from
the workspace, so `--workspace` never builds or lints it.

```bash
# zmbc-decoder-wasm: wasm-bindgen-test suite (runs under Node)
cd crates/zmbc-decoder-wasm && wasm-pack test --node

# zmbc-encoder-wasm: lint for wasm32, unit tests on the host
cargo clippy --target wasm32-unknown-unknown \
  --manifest-path crates/zmbc-encoder-wasm/Cargo.toml --all-targets -- -D warnings
cargo test --manifest-path crates/zmbc-encoder-wasm/Cargo.toml
```

`node frontend/zmbc-web-platform/test-all-formats.mjs` (run from the repo root,
after `npm run build:wasm-encoder`) drives every pixel format through the
built WASM encoder.

### Conformance vectors

`crates/zmbc-core/tests/vectors/` holds small committed `.zmbc` files (16×16,
3 frames, one per pixel format, plus a 5-GOP seek vector) with golden `.rgba`
frames, so an independent decoder can be validated byte-for-byte against the
format (see [`FORMAT.md`](FORMAT.md)). After a deliberate format or codec
change that alters output, regenerate and commit them:

```bash
cargo test -p zmbc-core --test conformance_vectors \
  generate_conformance_vectors -- --ignored --nocapture
```

Pixel data is derived from `(x, y, frame)`; no ffmpeg is involved.

## Frontend

Run from `frontend/zmbc-web-platform/`. The WASM packages (`pkg/`,
`pkg-encoder/`) are gitignored `file:` dependencies, so build them **before**
installing:

```bash
npm run build:wasm && npm run build:wasm-encoder
npm ci
npm test                 # vitest (pretest rebuilds the encoder wasm)
npm run test:all         # platform + zmbc-web-player-shared vitest suites
npx tsc --noEmit         # must be clean for the platform package
npm run build            # tsc --noEmit + vite build
```

The shared player library has its own suite:

```bash
cd frontend/zmbc-web-player-shared && npm test
```

`tsc` errors inside `zmbc-web-player-shared` **test** files are DOM-mock noise;
vitest is the gate there.

### Playwright (browser e2e)

```bash
npx playwright install chromium       # once (add firefox / webkit for the matrix)
npm run test:e2e                      # all specs; starts its own Vite dev server
npx playwright test tests/<spec>.spec.ts
PW_WEBKIT=1 npx playwright test       # also run the webkit project
```

Projects: `chromium` runs every spec; `firefox` (and `webkit` with
`PW_WEBKIT=1`) run only specs tagged `@matrix`. Specs that need `.zmbc`
inputs intercept the request and serve the committed fixtures in
`tests/fixtures/` with real `206 Partial Content` responses
(`serveZmbcWithRangeSupport` in `tests/e2e-helpers.ts`), so the streaming
range-request path is exercised end to end.

`av1-encode.spec.ts` runs the upload page's over-budget AV1 rendition end to
end in Chromium: a four-second ZMBV + PCM AVI (`tests/fixtures/zmbv-pcm.avi`,
two GOPs) is transcoded with browser AV1 encoding opted in (`ZMBC_AV1_ENCODE`)
and the budget forced to 1 KiB (`ZMBC_AV1_BUDGET_BYTES`),
so the page's encode worker encodes AV1 — one worker per GOP — and Opus with
the browser's own WebCodecs encoders and muxes Matroska. The facts that the per-GOP
workers were spawned and their chunks were muxed back into source order are both
asserted, so this spec covers the pooled path, not just the single-threaded
fallback. The bytes that reach the mocked object store are demuxed with the
player's own `mkv-demux` — tracks, `av1C`/`OpusHead`, timestamps, keyframes and
the `Cues` index — so the assertion is on the delivered file, not the status
line. It
needs a browser with AV1 *encode* (Chromium); the page feature-detects, so a
browser without one never takes this path. The same artifact passes
`zmbc-inspect container` and the Worker's `checkAv1Matroska`, which is the
acceptance the upload endpoints apply.

Three measurement specs — `audio-boundary-glitch`, `backward-scrub-latency`,
`decoded-residency` — play long real captures that are not in the repo
(`mediaFixturePath` in `tests/e2e-helpers.ts`). They fail with a regeneration
hint when the file is missing and are skipped in CI. Their results are
recorded in [`PERF.md`](PERF.md) §7. `memory-regression.spec.ts` is
calibrated against [`PERF.md`](PERF.md) (Memory baselines) and needs
Chromium's `performance.memory`.

## Cloudflare Worker (`worker-ts/`)

The production API. Its tests run under vitest with in-memory D1/R2 stand-ins.

```bash
cd worker-ts
npm ci
npm run typecheck                        # tsc --noEmit
npx vitest run
npx wrangler deploy --dry-run --outdir dist
```

The dry-run is a real check: wrangler older than 4.36.0 silently drops the
`[[ratelimits]]` binding, and the dry-run prints the resolved bindings so a
missing `RATE_LIMITER` is visible. `migrations.test.ts` asserts that a fresh
database migrated through every file in `worker-ts/migrations/` matches
`docs/schema.sql`.

## Python backends

The suites are **standalone assertion scripts, run with plain Python** — there
is no pytest dependency, and the encode farm's virtualenv does not have pytest
installed (`python -m pytest` fails there). Install each service's
`requirements.txt` first, then run each file directly; a failure exits non-zero,
so they chain with `&&`:

```bash
cd backend/zmbc-encode-farm && python3 test_pouet.py && python3 test_remove_job.py
cd backend/zmbc-s3-presign  && python3 test_presign.py
```

`test_pouet.py` prints one line per case plus `all assertions passed`;
`test_remove_job.py` is a `unittest` module (it ends with `Ran N tests … OK`).
Both import `app` from the service directory, so run them from there. Using the
shared venv instead of `python3` works the same way:
`../.venv/bin/python test_pouet.py`.

### Kept source captures and re-encode provenance

When the upload page keeps the source `<stem>.avi` for a transcoded video, the
browser stages it beside the rendition as one object per part: `<stem>-source.avi`
for a single capture, `<stem>-source-<n>.avi` for a joined upload (`n` is
1-based). The on-page log emits a line of the form
`Retained source staged: lowres-stream/u/<user>/<stem>-source<n>.avi` so it is
findable in the same run, and `upload-complete` copies those staged grants to
their final keys (`sourceAviKey`/`sourceSuffix` in `worker-ts/src/utils.ts`),
deletes the staging copies, and returns the same paths in the upload response.

The source lands in the same bucket and prefix as the video it was kept for, so
its URL is the video's URL with `-source.avi` / `-source-<n>.avi` replacing the
`.avi` name component (`lowres-stream/u/<user>/<stem>-source.avi`). It is
stored with content type `video/x-msvideo` and is a sidecar — nothing serves it
to a reader, and it is retrievable only by key (or deleted with the video in the
admin replace/delete paths).

A later re-encode step can find the right source by stem from the catalog row's
`object_key` and the `-source…avi` suffix convention, or by listing the
`listRetainedSources` prefix. What was encoded from it is recorded in the
same object's sibling `<stem>.report.json`, which carries a `source` block
(`ReportSourceFile[]` with per-file name + size, and the source's overall
`bitrate_kbps`, duration and dimensions) so a re-encode worker can read the
provenance off the sidecar rather than re-probing the original AVI. The file
the `.zmbc` was encoded from is `report.source.files[0].name`.

## Fixtures

| Location | What | Committed? |
|---|---|---|
| `crates/zmbc-encoder/test-fixtures/*.mkv` | Short hand-picked source clips | yes |
| `crates/zmbc-encoder/test-fixtures/generated/` | ~1-minute ZMBV fixtures (pal8, RGB555/565/888, XRGB8888, CFR + VFR, lavfi patterns) for the e2e matrix | no — generated |
| `crates/zmbc-core/tests/vectors/` | Conformance vectors + golden RGBA | yes |
| `crates/zmbc-core/tests/golden/` | Golden RGBA frames for fixture round-trips | yes |
| `frontend/zmbc-web-platform/tests/fixtures/` | Tiny `.zmbc` / AVI files for vitest + Playwright | yes |
| `avi-zmbc/` | Full `.zmbc` encodes for `e2e_verify_all_fixtures` | no — generated |

Regenerating:

```bash
scripts/zmbv-gen-fixtures.sh          # → crates/zmbc-encoder/test-fixtures/generated/
scripts/zmbv-gen-fixtures.sh --help   # offset, duration, size, framerate options
scripts/zmbc-encode.sh <input.mkv>    # → avi-zmbc/<stem>-m1.zmbc
```

`zmbv-gen-fixtures.sh` always produces the lavfi-pattern fixtures; it also
cuts DOSBox captures from `avi-raw/*.avi` when that directory exists.
CI builds a minimal `avi-zmbc/` itself (a 2-frame ffmpeg `color` source
encoded in zlib and zstd modes).

**Licence caveat:** the video fixtures under
`crates/zmbc-encoder/test-fixtures/` are not covered by the project's
MIT/Apache-2.0 licence — see [`NOTICE`](../NOTICE). Do not copy them into
other projects on the assumption that they are.

Keep fixtures small: the `large-fixture-guard` pre-push hook
(`scripts/large-fixture-guard.sh`) rejects files over 50 MiB.

## Fuzzing

`crates/zmbc-core/fuzz/` is a separate cargo-fuzz workspace (nightly +
`cargo install cargo-fuzz`). Targets: `fuzz_decode_file` (whole-file decode,
GOP streaming, audio, metadata, seek — chunk CRCs are recomputed so mutations
get past them), `fuzz_avi`, `fuzz_zmbv`, `fuzz_header`, `fuzz_gop_block`,
`fuzz_seekable_reader`.

```bash
cd crates/zmbc-core/fuzz && cargo +nightly run --example gen_seeds   # seed corpora
cd crates/zmbc-core
for t in $(cargo +nightly fuzz list); do
  mkdir -p fuzz/corpus/$t fuzz/seeds/$t
  cargo +nightly fuzz run $t fuzz/corpus/$t fuzz/seeds/$t -- \
    -max_total_time=60 -rss_limit_mb=2048 -max_len=65536
done
cargo +nightly fuzz run <target> fuzz/artifacts/<target>/<crash-file>   # replay
```

Seeds (`fuzz/examples/gen_seeds.rs`) are generated, not committed: the
conformance vectors, small synthesized files covering every audio codec,
per-GOP pixel formats and metadata, and a few frames of the native ZMBV AVI
fixture. `-rss_limit_mb=2048` makes an attacker-sized allocation fail like a
panic. Minimise a crash with `cargo +nightly fuzz tmin <target> <file>` and
add the reproducer as a regular unit test in the crate that owns the bug.

## CI

`.github/workflows/ci.yml` runs four jobs on every push and PR:

- **`test`** — blocks committed build artifacts, installs the Linux `-dev`
  packages and ffmpeg, validates the prek config, then: clippy
  (`-D warnings`), `cargo fmt --check`, `cargo build --workspace
  --all-targets`, `cargo audit`, `cargo deny --all-features check all`, `cargo test --workspace`,
  clippy of `zmbc-encoder-wasm` for wasm32, `wasm-pack test --node` for
  `zmbc-decoder-wasm`, the `e2e_verify_all_fixtures` e2e on CI-generated
  fixtures, and the encode-farm `test_pouet.py`.
- **`web`** — builds both wasm packages, `npm ci`, `tsc --noEmit`, `npm run
  build`, `test-all-formats.mjs`, Playwright (chromium + firefox + webkit,
  the latter two on `@matrix` specs), then validates the browser-encoded Opus
  capture with `zmbc-inspect validate`.
- **`worker-ts`** — `npm ci`, `npm run typecheck`, `vitest run`,
  `wrangler deploy --dry-run`.
- **`fuzz`** — pinned nightly, every target for 60 s; crash reproducers are
  uploaded as the `fuzz-artifacts` artifact.

The other `#[ignore]`d e2e tests do not run in CI (they need the generated
fixture matrix). The deploy workflows (`deploy-web-platform.yml`,
`deploy-worker.yml`) re-run their own type checks and tests before publishing;
see [`DOWNSTREAM.md`](DOWNSTREAM.md).

## Pre-commit hooks

```bash
cargo install --locked prek && prek install
prek run --all-files                 # commit-stage hooks on the whole tree
```

Commit stage: rustfmt, `scripts/check-doc-drift.sh` (code constants vs docs),
`scripts/check-element-ids.sh` (`getElementById` vs template ids),
`scripts/check-mermaid.sh`, `scripts/check-pages-config.sh` (staging Pages
config vs `worker-ts/wrangler.toml`), `bash -n` on scripts. Push stage: clippy,
`cargo audit`, `tsc --noEmit`, and the 50 MiB fixture guard.
