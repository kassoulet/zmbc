# Contributing to ZMBC

Thanks for your interest! This is a pre-1.0 project — the wire format is
still redefined in place — so please open an issue to discuss anything
non-trivial before investing significant effort.

**Downstream deployment:** The primary deployment of this platform is
**lowres** at [`lowres.stream`](https://lowres.stream) — a demoscene capture
gallery. The project itself is a generic ZMBC video platform; `lowres.stream`
is one downstream instance using it. When contributing, keep this distinction
in mind: code should remain platform-generic, with deployment-specific config
isolated to env vars and deploy scripts.

## Setup

**One command:** [`scripts/dev/setup.sh`](scripts/dev/setup.sh) installs all
dependencies and builds every project in the monorepo — Rust workspace, WASM
packages, Python backends, and the frontend.  Run it first:

```bash
bash scripts/dev/setup.sh
```

Pass `--check` for a dry-run, or `--rust` / `--wasm` / `--python` / `--web`
to build individual scopes.  `--release` switches to optimized profiles.

**Run the local stack:** [`scripts/dev/up.sh`](scripts/dev/up.sh) brings up
everything you need to test the platform locally — RustFS (S3-compatible
object store on `:9000`), the encode farm (`:8000`), the presign upload
relay (`:8001`), and the Vite web dev server (`:5173`):

```bash
bash scripts/dev/up.sh
```

It installs Python deps into `backend/.venv` and rebuilds the wasm artifacts
automatically; press `Ctrl+C` to stop everything. Per-machine overrides go
in a gitignored `scripts/dev/.env` (see
[`scripts/dev/.env.example`](scripts/dev/.env.example)).

---

Manual setup details:

- **Rust** — the toolchain is pinned by [`rust-toolchain.toml`](rust-toolchain.toml)
  (currently 1.97.0); `rustup` picks it up automatically.
- **ffmpeg ≥ 4.x with the `zmbv` codec** (encoder ingest only):

  ```bash
  ffmpeg -codecs 2>/dev/null | grep -i zmbv   # must list "zmbv"
  ```

- Optional, web player only: `wasm-pack` ≥ 0.12 and Node ≥ 18.

### Building the WASM decoder

```bash
wasm-pack build crates/zmbc-decoder-wasm
```

Builds the `zmbc-decoder-wasm` crate as a `.wasm` binary consumed by the Vite +
TypeScript web players in `frontend/zmbc-web-platform/` and
`frontend/zmbc-web-player-shared/`.

### Pre-commit hooks

The repo uses [`prek`](https://github.com/j178/prek) for local pre-commit
checks (clippy + fmt). Install and activate:

```bash
cargo install --locked prek
prek install
```

This installs a `.git/hooks/pre-commit` that mirrors the CI gates:
1. `cargo clippy --workspace --all-targets -- -D warnings`
2. `cargo fmt --all -- --check`
3. `bash -n` on shell scripts
4. `scripts/check-doc-drift.sh`
5. `scripts/check-mermaid.sh`
6. `scripts/check-element-ids.sh`

## Before you push

```bash
cargo fmt --all
cargo clippy --workspace --all-targets
cargo test --workspace
```

The repo also has guard scripts that CI / hooks enforce:

- [`scripts/check-doc-drift.sh`](scripts/check-doc-drift.sh) — wire-format
  constants in the Rust sources must be mentioned in
  `docs/FORMAT.md` / `docs/ARCHITECTURE.md` / `docs/ROADMAP.md`.
- [`scripts/check-mermaid.sh`](scripts/check-mermaid.sh) — Mermaid diagrams
  must render on GitHub (contiguous `packet-beta` bit ranges, valid types).
- [`scripts/large-fixture-guard.sh`](scripts/large-fixture-guard.sh) — never
  commit files over 50 MiB; keep generated fixtures small.

## Documentation moves with the code

A change to the container or codec is not complete until
[`docs/FORMAT.md`](docs/FORMAT.md) (byte-level spec) and, where relevant,
[`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) are updated in the same
commit — the doc-drift guard exists to enforce this culture.

Other key docs:
- [`docs/ROADMAP.md`](docs/ROADMAP.md) — forward-looking work and point-in-time task history.
- [`docs/DEPS.md`](docs/DEPS.md) — external dependency reference.

### § ID convention

Roadmap items use stable § IDs (e.g. `§6.21`). **Do not renumber them** —
numeric gaps reflect completed work, and stale numbers break cross-references
from [`ARCHITECTURE.md`](docs/ARCHITECTURE.md) and commit messages. New items
pick the next available ID.

## Pull request workflow

1. **Open an issue** first to discuss non-trivial changes — the wire format is
   still pre-1.0 and redefined in place.
2. **Keep commits small and focused.** Each commit should update the
   relevant docs (`docs/FORMAT.md`, `docs/ARCHITECTURE.md`) in the same
   changeset.
3. **Pre-commit checks must pass** — run `cargo fmt --all` and
   `cargo clippy --workspace --all-targets -- -D warnings` before opening.
4. **One approving review** from a maintainer is required.
5. **Squash-merge** into `develop` — the commit message should reference the
   relevant § ID and close the tracking issue.

> **Branching model:** `develop` is the integration branch — every pull
> request targets it. `main` is production-only: it is updated only by
> merging `develop` into it, and pushing to `main` fires the production
> deploy (`.github/workflows/deploy-web-platform.yml`). Never commit to
> `main` directly.

## Licensing

By contributing, you agree to license your work under the project's dual
**MIT / Apache-2.0** terms ([LICENSE-MIT](LICENSE-MIT),
[LICENSE-APACHE](LICENSE-APACHE)).

## Conduct & security

- Please follow the [Code of Conduct](CODE_OF_CONDUCT.md).
- Security vulnerabilities: report privately per [SECURITY.md](SECURITY.md) —
  do **not** open a public issue.
