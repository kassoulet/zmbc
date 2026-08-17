# Release Checklist — v0.2.0

> **Mechanical cut steps only.** For the evidence-driven readiness gate, see
> [`RELEASE-0.2.0-READINESS.md`](./RELEASE-0.2.0-READINESS.md).
>
> Status: **draft** — execute when 0.2.0 is ready to cut.
> Follows the process in [`VERSIONING.md`](../VERSIONING.md) §5. The `[0.2.0] — Unreleased`
> section at the top of [`CHANGELOG.md`](../CHANGELOG.md) is the milestone's home
> (see VERSIONING.md §4); this checklist turns it into the dated release.

**Scope of 0.2.0:** everything accumulated under the `[0.2.0] — Unreleased`
CHANGELOG section — `--mode zlib|zstd` CLI redesign, encode-farm metadata
integration, web encoder streaming GOP pipeline, native ZMBV AVI decode
(no ffmpeg), META-chunk tag stamping, repo reorg, plus all fixes/security
items listed there.

---

## 0. Pre-flight gates (must all pass first)

- [ ] `cargo fmt --all -- --check`
- [ ] `cargo build --workspace --all-targets`
- [ ] `cargo test --workspace` (all crates green)
- [ ] `cargo clippy --workspace -- -D warnings`
- [ ] wasm32 check: `cargo check -p zmbc-decoder-wasm -p zmbc-encoder-wasm --target wasm32-unknown-unknown` (and `zmbc-worker*` if touched)
- [ ] `cargo deny check` (license + advisory, mirrors CI)
- [ ] `bash scripts/check-doc-drift.sh` + `bash scripts/check-mermaid.sh`
- [ ] `.github/workflows/ci.yml` green on `develop` (fmt/build/test/clippy/deny)
- [ ] Working tree clean

## 1. Bump crate versions → 0.2.0

Workspace lockstep: bump **all 10** crates (VERSIONING.md §3 — list updated
2026-08-07; the original "five crates" predates the newer workspace members):

- [ ] `crates/zmbc-core/Cargo.toml`
- [ ] `crates/zmbc-encoder/Cargo.toml`
- [ ] `crates/zmbc-player/Cargo.toml`
- [ ] `crates/zmbc-inspect/Cargo.toml`
- [ ] `crates/zmbc-decoder-wasm/Cargo.toml`
- [ ] `crates/zmbc-encoder-wasm/Cargo.toml`
- [ ] `crates/zmbc-avi/Cargo.toml`
- [ ] `crates/zmbv-decoder/Cargo.toml`
- [ ] `crates/zmbc-worker/Cargo.toml`
- [ ] `crates/zmbc-worker-sheet/Cargo.toml`

  `sed -i 's/^version = "0\.1\.0"/version = "0.2.0"/' crates/*/Cargo.toml`

- [ ] Refresh `Cargo.lock`: `cargo build --workspace` (lockstep versions land
      in the lockfile automatically). No dependency-version churn expected —
      cross-crate deps are `path = "…"` without version pins.
- [ ] Grep for stragglers: `grep -rn '0\.1\.0' crates/ Cargo.toml` (only
      unrelated `zstd`/`ravif`/`opus` dep versions should remain).

## 2. Date the CHANGELOG section

- [ ] `## [0.2.0] — Unreleased` → `## [0.2.0] — YYYY-MM-DD` (release day)
- [ ] Split the accumulated entries into the standard categories if needed
      (`Added` / `Changed` / `Deprecated` / `Removed` / `Fixed` / `Security`
      — the skeleton already exists)
- [ ] Links at the bottom of `CHANGELOG.md`:
  - `[0.2.0]: …/compare/v0.1.0...HEAD` → `…/releases/tag/v0.2.0`
  - `[Unreleased]: …/compare/v0.1.0...HEAD` → `…/compare/v0.2.0...HEAD`
- [ ] Add a fresh empty `## [Unreleased]` section above the dated 0.2.0 one
      (home for post-0.2.0 work)

## 3. Update VERSIONING.md

- [ ] §4 "Current version: **`0.1.0`**" → `0.2.0`; drop/replace the "Next
      milestone: 0.2.0" note
- [ ] §4 milestone table: `0.2.0` row → ✅ Shipped
- [ ] §4: next open milestone `0.3.0` (better CRT shaders) → 🔄 Planned
      (already in place; no change unless scoped)

## 4. Commit the release

- [ ] Commit: `chore(release): 0.2.0 — bump workspace to 0.2.0, date
      changelog` (pre-commit hooks must pass: fmt, doc-drift, mermaid)
- [ ] Re-run `cargo test --workspace` once more on the bumped tree

## 5. Merge `develop` → `main`, then tag + push

- [ ] Open a PR `develop` → `main` and squash-merge it — `main` is the
      production branch (the deploy workflow fires on push to `main`) and
      is never committed to directly; all the release edits above land on
      `develop`.
- [ ] On `main`: `git tag v0.2.0 && git push origin main --tags`
- [ ] Verify tag: `git show v0.2.0 --stat | head -20`
- [ ] GitHub release notes from the dated CHANGELOG section (optional but
      recommended)

## 6. Optional / not applicable

- [ ] `cargo publish` (in dependency order: zmbc-core → zmbc-avi/zmbv-decoder
      → zmbc-encoder/zmbc-decoder-wasm/…). Skip for worker/wasm crates that
      are never published (confirm per crate before publishing).
- [ ] Hotfix branch `v0.2.x` only if a regression appears post-release.

---

## Rollback

Tag is cheap and local until pushed. If `cargo test --workspace` or CI fails
after the bump commit: `git reset --soft HEAD~1`, revert the version fields,
rebuild, and re-run gates. Nothing is destructive before `git push --tags`.
