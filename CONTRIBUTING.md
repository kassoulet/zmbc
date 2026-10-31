# Contributing to ZMBC

Thanks for your interest! This is a pre-1.0 project — the wire format is
still redefined in place — so please **open an issue** to discuss anything
non-trivial before investing significant effort. Open work, bugs and
proposals all live in [GitHub Issues](https://github.com/kassoulet/zmbc/issues);
landed work is recorded in [`CHANGELOG.md`](CHANGELOG.md).

The project is a generic ZMBC video platform; [`lowres.stream`](https://lowres.stream)
is one deployment of it. Keep code platform-generic, with deployment-specific
config isolated to env vars and deploy config.

## Setup

**One command:** [`scripts/dev/setup.sh`](scripts/dev/setup.sh) installs all
dependencies and builds every project in the monorepo — Rust workspace, WASM
packages, Python backends, and the frontend:

```bash
bash scripts/dev/setup.sh
```

Pass `--check` for a dry-run, or `--rust` / `--wasm` / `--python` / `--web`
to build individual scopes. `--release` switches to optimized profiles.

**Run the local stack:** [`scripts/dev/up.sh`](scripts/dev/up.sh) brings up
RustFS (S3-compatible object store on `:9000`), the encode farm (`:8000`),
the presign upload relay (`:8001`), and the Vite web dev server (`:5173`):

```bash
bash scripts/dev/up.sh
```

It installs Python deps into `backend/.venv` and rebuilds the wasm artifacts
automatically (`npm run dev` alone never does, so a Rust change would be
silently missing); press `Ctrl+C` to stop everything. Per-machine overrides
go in a gitignored `scripts/dev/.env` (see
[`scripts/dev/.env.example`](scripts/dev/.env.example)).

Manual setup details:

- **Rust** — the toolchain is pinned by [`rust-toolchain.toml`](rust-toolchain.toml);
  `rustup` picks it up automatically.
- **ffmpeg ≥ 4.x** — optional. DOSBox ZMBV `.avi` input is decoded natively;
  ffmpeg is only needed for other sources and for the e2e tests.
- **Web player:** `wasm-pack` ≥ 0.12 and Node ≥ 18. The wasm packages are
  gitignored `file:` dependencies, so build them **before** `npm ci`:

  ```bash
  cd frontend/zmbc-web-platform
  npm run build:wasm && npm run build:wasm-encoder
  npm ci
  ```

### Pre-commit hooks

The repo uses [`prek`](https://github.com/j178/prek) (a Rust clone of
pre-commit) with the config in `.pre-commit-config.yaml`:

```bash
cargo install --locked prek
prek install
```

- **On commit:** rustfmt, `scripts/check-doc-drift.sh`,
  `scripts/check-element-ids.sh`, `scripts/check-mermaid.sh`,
  `scripts/check-pages-config.sh`, `bash -n` on shell scripts.
- **On push:** `cargo clippy --workspace --all-targets -- -D warnings`,
  `cargo audit`, `tsc --noEmit` on the web platform, and the >50 MiB fixture
  guard.

## Before you push

```bash
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace                          # e2e tests are #[ignore]d
cargo test --workspace -- --ignored --nocapture # e2e: needs ffmpeg + fixtures
```

`zmbc-encoder-wasm` is excluded from the workspace (wasm32-only), so lint it
explicitly when you touch it:

```bash
cargo clippy --target wasm32-unknown-unknown --manifest-path crates/zmbc-encoder-wasm/Cargo.toml --all-targets -- -D warnings
cd crates/zmbc-decoder-wasm && wasm-pack test --node
```

Frontend (from `frontend/zmbc-web-platform/`): `npm run build` (`tsc --noEmit`
+ vite), `npm test` (vitest), `npm run test:e2e` (playwright), and
`npm test` in `frontend/zmbc-web-player-shared/`. `worker-ts/` has its own
`npm test` (vitest) and `tsc`. `tsc` errors inside `zmbc-web-player-shared`
*test* files are known DOM-mock noise — vitest is the gate there.

Guard scripts that CI / hooks enforce:

- [`scripts/check-doc-drift.sh`](scripts/check-doc-drift.sh) — wire-format
  constants in the Rust sources must be mentioned in `docs/FORMAT.md` /
  `docs/ARCHITECTURE.md`.
- [`scripts/check-mermaid.sh`](scripts/check-mermaid.sh) — Mermaid diagrams
  must render on GitHub (contiguous `packet-beta` bit ranges, valid types).
- [`scripts/check-element-ids.sh`](scripts/check-element-ids.sh) — every
  `getElementById("…")` has a matching `id=` in its template.
- [`scripts/check-pages-config.sh`](scripts/check-pages-config.sh) — the
  staging Pages config must agree with `worker-ts/wrangler.toml` on the storage
  settings both APIs share, and must never carry a credential.
- [`scripts/large-fixture-guard.sh`](scripts/large-fixture-guard.sh) — never
  commit files over 50 MiB; keep generated fixtures small.

## Documentation moves with the code

A change to the container or codec is not complete until
[`docs/FORMAT.md`](docs/FORMAT.md) (byte-level spec) and, where relevant,
[`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) are updated in the same
commit — the doc-drift guard exists to enforce this. Add a line under
`[Unreleased]` in [`CHANGELOG.md`](CHANGELOG.md) for user-visible changes.
Other references: [`docs/CLI.md`](docs/CLI.md), [`docs/TESTS.md`](docs/TESTS.md),
[`docs/DEPS.md`](docs/DEPS.md).

## Conventions

### Rust

- Clippy-clean under `-D warnings`, formatted with `cargo fmt --all`, edition
  2021. Use `#[allow(clippy::too_many_arguments)]` sparingly.
- `zmbc-core` is the one library every other crate depends on; it must keep
  compiling for `wasm32-unknown-unknown` (zstd is built with
  `features = ["wasm"]`).

### Wire format

- **`.zmbc` Version 1 is a work in progress, redefined in place** — no
  back-compat shims, no version-sniffing branches. Pin to a commit if you need
  stability.
- The container is flat binary, little-endian. Header fields live in
  `ZmbcHeader` (`crates/zmbc-core/src/header.rs`); grow `HEADER_SIZE` only when
  strictly necessary.
- **Reserved flag bits are not an extension point** (`docs/FORMAT.md` →
  "Spec Notes", E2). Writers must emit `0`; giving a reserved bit a meaning is
  a breaking change. Readers must be flag-aware (e.g. the per-GOP pixel-format
  flag means *every* GOP lead-in carries the byte).
- Unknown pixel-format / compression / audio-codec bytes are hard-rejected
  (`UnknownPixelFormat` / `UnknownCompressionType` / `UnknownAudioCodec`).
- Framerates are exact rationals (`5012/100`) — never quantize them to a float
  or integer.
- Per-frame audio sample boundaries come from the header's rational framerate
  with floor math: frame `n` spans
  `cumulative_samples(n+1) − cumulative_samples(n)` (see
  `zmbc_core::cumulative_samples`). Independent decoders must use the same math.
- Audio is stored inline per GOP (FLAC or Opus), never as an independent
  track — A/V sync cannot drift by construction.
- Decoders take everything (pixel format, resolution, framerate, audio config)
  from the file header — never add a `bpp` / `--framerate` argument to a
  decoder.
- Seek with `SeekableZmbcReader` and the at-start `ZIDX` index; never decode
  from frame 0 to reach a later frame.
- The native encoder streams one GOP at a time so long captures never OOM;
  keep peak memory bounded by one GOP.
- Explicit non-goals (see `docs/ARCHITECTURE.md` §1): chroma subsampling,
  B-frames, multi-track audio, real-time HLS/DASH, HW-accelerated decode.

### Web frontend

- Media and upload URLs come from `src/media-base.ts` — don't read the
  deployment globals for them anywhere else.
- The catalog manifest lives at `{OBJECT_KEY_PREFIX}manifest.json` on the
  media store, never at the bucket root.
- The streaming decoder (`ZmbcRemoteFile` in `zmbc-web-player-shared`) needs
  real HTTP Range support; a server that ignores `Range` and returns the whole
  file with `200` is refused.

#### View teardown

Every routed view in `zmbc-web-platform` must fully release what it acquires
when navigating away, so a route change never leaks listeners or WASM memory:

- Register a `__<view>Cleanup` function on the root container (e.g.
  `__watchCleanup = () => app.destroy()`); `main.ts` invokes them on route
  change.
- Guard in-place re-renders with the `prevCleanup` pattern (see `encode.ts`:
  run the previous cleanup before registering a new one).
- Detach **all** window/document listeners you added (keydown, click, resize,
  drag). `setupDropZone` in `zmbc-web-player-shared` returns a cleanup that
  removes its drag listeners.
- Free wasm-bindgen objects explicitly — `decoder.free()`, `metadata.free()`.
  They are not garbage-collected by JS.

New views must follow this convention; it is enforced by
`frontend/zmbc-web-platform/tests/view-cleanup-convention.test.ts`.

### Server side

- `worker-ts/` is the only production API Worker. Treat everything the
  browser sends or uploads as untrusted; re-validate on the server.
- Never add a second Worker against the same D1 database / R2 bucket.
- `worker-ts` requires wrangler ≥ 4.36 — older versions silently drop the
  `[[ratelimits]]` binding that implements edge rate limiting.

## Versioning and releases

- [SemVer 2.0](https://semver.org/). Pre-1.0 (`0.x.y`), a MINOR bump may break
  compatibility. `1.0.0` starts the back-compat guarantee.
- The crate version and the wire-format version (`ZmbcHeader::VERSION`, currently `1`,
  WIP and redefined in place, see [`docs/FORMAT.md`](./docs/FORMAT.md)) are independent.
  A future format `Version 2` would need a MAJOR crate bump.
- All workspace crates share one version and are released together
  (`zmbc-core`, `-encoder`, `-player`, `-inspect`, `-decoder-wasm`, `-encoder-wasm`,
  `-avi`, `zmbv-decoder`, `zmbc-integer-zoom`). `zmbc-encoder-wasm` is outside the
  Cargo workspace but versioned in lockstep. `worker-ts/` has its own `package.json`;
  the fuzz crate is not released.
- MSRV is `rust-toolchain.toml`; a change is noted under `Changed` in the changelog.

Release: bump `version` in the nine crate `Cargo.toml` files, move `[Unreleased]` in
`CHANGELOG.md` to a dated section, merge to `main` by reviewed PR (this fires the
deploy workflows, which need Cloudflare credentials, so forks never deploy by
accident), then `git tag vX.Y.Z && git push origin main --tags`. Publishing to
crates.io is optional, in dependency order. There is a single `main` branch and no LTS
branches; hotfixes branch from the tag as `vX.Y.x`.

## Pull request workflow

There is a single long-lived branch, `main`; every pull request targets it.

1. **Open an issue** first for non-trivial changes.
2. **Keep commits small and focused**, with the relevant docs updated in the
   same changeset.
3. **Checks must pass** — the hooks above plus CI.
4. **One approving review** from a maintainer is required.
5. **Squash-merge** into `main`; reference the issue it closes.

Pushing to `main` runs the deploy workflows (`.github/workflows/deploy-*.yml`)
for the maintainers' deployment; they need Cloudflare credentials, so forks
never deploy by accident.

## Licensing

By contributing, you agree to license your work under the project's dual
**MIT / Apache-2.0** terms ([LICENSE-MIT](LICENSE-MIT),
[LICENSE-APACHE](LICENSE-APACHE)).

## Conduct & security

- Please follow the [Code of Conduct](CODE_OF_CONDUCT.md).
- Security vulnerabilities: report privately per [SECURITY.md](SECURITY.md) —
  do **not** open a public issue.
