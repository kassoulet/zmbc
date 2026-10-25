#!/usr/bin/env bash
# scripts/check-fork-sync.sh — the staging Pages API must be a byte-identical
# copy of the Worker's modules.
#
# Why a copy exists at all: Cloudflare Pages only bundles `functions/` from the
# site's own working directory, so the staging API (deployed by
# .github/workflows/deploy-web-platform-staging.yml) cannot import
# `worker-ts/src/*`. It carries copies instead.
#
# Why this check: the copies drifted silently. Staging ran an older presign
# without the `.mkv` kinds, an upload-complete with no AV1 path and no
# encoding report, an admin panel with no modification trail, and an
# `upload-ok` route that did not exist — while the same SPA called all of it.
# Two of those copies also imported an `Env` type from a module that never
# declared one, which esbuild erases and `wrangler pages deploy` therefore
# never noticed. Mirroring the modules makes the tested behaviour the deployed
# behaviour; this script keeps them mirrored.
#
# Usage: bash scripts/check-fork-sync.sh   (also runs as a pre-commit hook)

set -uo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
canon="$root/worker-ts/src"
fork="$root/frontend/zmbc-web-platform/functions/lib"

pass=0
fail=0

for src in "$canon"/*.ts; do
  name="$(basename "$src")"
  # The Worker's Hono router has no counterpart: Pages maps one file per route.
  [ "$name" = "index.ts" ] && continue

  if [ ! -f "$fork/$name" ]; then
    echo "MISSING $name — worker-ts/src/$name has no functions/lib copy"
    fail=$((fail + 1))
    continue
  fi

  if ! cmp -s "$src" "$fork/$name"; then
    echo "DRIFT   $name — copy it:"
    echo "        cp worker-ts/src/$name frontend/zmbc-web-platform/functions/lib/$name"
    diff -u "$src" "$fork/$name" | head -20
    fail=$((fail + 1))
    continue
  fi

  pass=$((pass + 1))
done

# A module only the fork carries is drift in the other direction: it is
# deployed but nothing tests it (this is how `media-base.ts`, a browser-side
# module reading `window`, ended up in the Pages runtime).
for dst in "$fork"/*.ts; do
  name="$(basename "$dst")"
  if [ ! -f "$canon/$name" ]; then
    echo "EXTRA   $name exists only in the fork (no worker-ts/src/$name)"
    fail=$((fail + 1))
  fi
done

echo "PASS: $pass"
echo "FAIL: $fail"

if [ "$fail" -ne 0 ]; then
  echo
  echo "The staging Pages API has drifted from the Worker. Copy the canonical"
  echo "module (or delete the fork-only one) and re-run this check."
  exit 1
fi

echo "staging Pages API is in sync with worker-ts."
exit 0
