## Summary

What this PR does and why. Reference the relevant § ID / tracking issue where
applicable (see `CONTRIBUTING.md` — non-trivial changes should have a tracking
issue first).

## Changes

- ...

## Docs

- [ ] `docs/FORMAT.md` / `docs/ARCHITECTURE.md` updated in the same changeset
      (required for format or architecture changes)
- [ ] `CHANGELOG.md` entry added under `[Unreleased]`

## Checks

- [ ] `cargo fmt --all -- --check`
- [ ] `cargo clippy --workspace --all-targets -- -D warnings`
- [ ] `cargo test --workspace`
- [ ] `scripts/check-doc-drift.sh`
- [ ] Frontend: `tsc --noEmit` + `vitest run` (if frontend touched)

## Notes

Anything reviewers should know (test evidence, trade-offs, follow-ups).
