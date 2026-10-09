# Versioning Policy — ZMBC Video Platform

> Defines how crate versions, wire-format versions, and release tags relate.
> Status: **pre-1.0, active development**. Adopted at 2026-07-15.

---

## 1. Semantic Versioning (SemVer 2.0)

All workspace crates use [Semantic Versioning 2.0](https://semver.org/):

```
MAJOR.MINOR.PATCH
```

- **MAJOR** — incompatible API or wire-format change.
- **MINOR** — new functionality, backward-compatible.
- **PATCH** — bug fixes, performance improvements, no API changes.

Pre-1.0 (`0.x.y`): **MINOR changes may break backward compatibility** without
a MAJOR bump. Treat `0.x` as "initial development" where `x` encodes major
milestones. This matches Rust ecosystem convention and Rust's own pre-1.0
history.

---

## 2. Crate Version vs. Wire-Format Version

**These are independent.** A single crate release may bump either, neither, or
both:

| Entity | Field | Scope |
|--------|-------|-------|
| **Workspace crate version** | `version` in `Cargo.toml` | Source API + binary interface |
| **Wire-format version** | `ZmbcHeader::VERSION` (`u16` = `1`) | `.zmbc` on-disk byte layout |

The wire format is `Version 1` and is **WIP — redefined in place** (see
[`docs/FORMAT.md`](./docs/FORMAT.md) → "Spec Notes", E2). A future `Version 2`
would be a breaking change requiring a MAJOR crate version bump.

| Wire format | Crate version | Meaning |
|---|---|---|
| `1` | `0.x.y` | Initial development; wire format may change without warning |
| `1` | `1.x.y` | Stable; wire format is frozen for `Version 1` |
| `2` | `2.x.y` | Wire format breaking change |

---

## 3. Workspace Lockstep Versioning

All crates in the workspace **share the same version number** and are
released together:

- `zmbc-core`
- `zmbc-encoder`
- `zmbc-player`
- `zmbc-inspect`
- `zmbc-decoder-wasm`
- `zmbc-encoder-wasm`
- `zmbc-avi`
- `zmbv-decoder`
- `zmbc-integer-zoom`

(`zmbc-encoder-wasm` is excluded from the Cargo workspace because it is
wasm32-only, but it is versioned in lockstep with the rest. The production
API, `worker-ts/`, is a TypeScript package with its own `package.json`.)

Rationale: the crates are tightly coupled — `zmbc-core` defines the wire
format that all others consume. Releasing them independently would cause
confusion about which `zmbc-core` version a given `zmbc-encoder` was built
against.

Exception: the fuzz target (`zmbc-core/fuzz/Cargo.toml`) is not part of the
workspace release cycle.

---

## 4. Pre-1.0 Milestone Track

Current version: **`0.3.0`** — released 2026-10-08. Unreleased work lives in
the `[Unreleased]` section at the top of `CHANGELOG.md`; planned work is
tracked in GitHub Issues.

| Version | Milestone | Status |
|---------|-----------|--------|
| `0.1.0` | GOP-atomic `.zmbc` format, encoder, desktop player, web player, inspection CLI | ✅ Shipped |
| `0.2.0` | `--mode zlib\|zstd` CLI redesign, encode-farm metadata integration, web encoder streaming GOP pipeline, native ZMBV AVI decode (no ffmpeg), META-chunk tag stamping, repo reorg | ✅ Shipped |
| `0.3.0` | Security hardening, streaming decode, browse posters, PBKDF2 100k, D1 migrations, Turnstile, fuzz CI | ✅ Shipped |
| `0.4.0` | Better CRT shaders | 🔄 Planned |
| `0.5.0` | Desktop player with ffmpeg (general-purpose player) | 🗓️ Future |
| `0.6.0` | Parallel web encoder | 🗓️ Future |
| `1.0.0` | Stable wire format (back-compat guarantee begins) | 🗓️ TBD |

---

## 5. Release Process

1. **Bump versions** — update the `version` in all nine crate `Cargo.toml`
   files listed in §3.
2. **Update `CHANGELOG.md`** — move `[Unreleased]` entries to a dated release
   section.
3. **Merge to `main`** — via a reviewed pull request, like any other change.
   Pushing to `main` fires the deploy workflows
   (`.github/workflows/deploy-*.yml`); they need Cloudflare credentials
   configured on the repository, so forks never deploy by accident.
4. **Tag** — on `main`: `git tag vX.Y.Z && git push origin main --tags`.
5. **Publish** — optional: `cargo publish -p zmbc-core`, etc. in dependency order.
6. **Branch** — for hotfixes, create `vX.Y.x` branch from the tag.

Branching model (pre-1.0): a single `main` branch; every pull request
targets it. Releases are tagged from `main` on an ad-hoc basis. No LTS
branches.

---

## 6. Dependencies

The workspace pins `rust-version = "1.97.0"` (see `rust-toolchain.toml`).
Crate version bumps do not imply an MSRV bump; MSRV changes are documented in
the changelog under `Changed`.

External pinned tooling:
- `ffmpeg` ≥ 4.x — optional; only needed to encode non-ZMBV sources
- `wasm-pack` ≥ 0.12 (for web builds)
- `Node` ≥ 18 (for web player dev)
