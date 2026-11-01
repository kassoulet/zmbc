#!/usr/bin/env bash
# ============================================================================
# check-deploy-freshness.sh — assert the site serves the commit that was pushed.
#
# A deploy job can finish green while the site keeps serving an older build: a
# preflight guard aborts before `pages deploy`, the deployment itself fails, or
# the alias still points at the previous asset set. Nothing in the pipeline
# noticed — staging served a day-old bundle while `develop` moved on, and the
# only evidence was a deployment list nobody reads.
#
# The Vite build bakes the short commit hash into the bundle (vite.config.ts
# `gitCommitHash()`, the value the About page shows), so the served JavaScript
# itself says which commit it came from. This fetches the entry module from the
# site and requires that hash to be present.
#
# Usage:
#   bash scripts/check-deploy-freshness.sh <base-url> [expected-sha]
#
# expected-sha defaults to $GITHUB_SHA, then to `git rev-parse HEAD`.
# A fresh Pages deployment can take a few seconds to answer at the alias, so
# the check polls: ATTEMPTS (default 12) × DELAY (default 10) seconds.
#
# Exit: 0 when the served bundle carries the hash, 1 with the reason otherwise.
# ============================================================================
set -euo pipefail

base=${1:?usage: check-deploy-freshness.sh <base-url> [expected-sha]}
expected=${2:-${GITHUB_SHA:-}}
if [ -z "$expected" ]; then
    expected=$(git rev-parse HEAD 2>/dev/null || true)
fi
if [ -z "$expected" ]; then
    echo "check-deploy-freshness: no expected commit — pass it or set GITHUB_SHA" >&2
    exit 1
fi
short=${expected:0:7}

attempts=${ATTEMPTS:-12}
delay=${DELAY:-10}
timeout=${CURL_TIMEOUT:-30}

say() { printf '%s\n' "$*"; }

last="no response"
for i in $(seq 1 "$attempts"); do
    page=$(curl -fsS --max-time "$timeout" "${base%/}/" 2>/dev/null) || {
        last="the site answered no document"
        say "attempt $i/$attempts: $last"
        sleep "$delay"
        continue
    }

    # The entry MODULE: a deployment injects other scripts ahead of it
    # (`zmbc-config.js` carries runtime config and no commit stamp), so pick the
    # `type="module"` one — the Vite entry — rather than the first tag.
    entry=$(printf '%s' "$page" \
        | grep -oE '<script[^>]*src="[^"]+"' \
        | grep 'type="module"' \
        | head -1 | sed -E 's/.*src="([^"]+)".*/\1/' || true)
    if [ -z "$entry" ]; then
        # No module script (an older build): fall back to the last tag, which
        # is the bundle rather than the config shim.
        entry=$(printf '%s' "$page" \
            | grep -oE '<script[^>]*src="[^"]+"' \
            | tail -1 | sed -E 's/.*src="([^"]+)".*/\1/' || true)
    fi
    if [ -z "$entry" ]; then
        last="the document references no entry module"
        say "attempt $i/$attempts: $last at $base"
        sleep "$delay"
        continue
    fi
    entry=${entry#./}
    case "$entry" in
        http*) url=$entry ;;
        /*)    url="${base%/}$entry" ;;
        *)     url="${base%/}/$entry" ;;
    esac

    body=$(curl -fsS --max-time "$timeout" "$url" 2>/dev/null) || body=""
    if [ -z "$body" ] || printf '%s' "$body" | grep -qi '<!DOCTYPE html>'; then
        # A missing asset answers with the SPA fallback (HTTP 200 + HTML on
        # Pages), which a status-code check would call green.
        last="$url is not the bundle (empty or the SPA fallback)"
        say "attempt $i/$attempts: $last"
        sleep "$delay"
        continue
    fi

    if printf '%s' "$body" | grep -qE "(^|[^0-9a-f])${short}([^0-9a-f]|$)"; then
        say "OK: $base serves the bundle built from $short ($entry)"
        exit 0
    fi
    last="$entry carries no $short"
    say "attempt $i/$attempts: $last"
    sleep "$delay"
done

say ""
say "ERROR: $base is not serving the commit that was pushed (expected $short)."
say "Last result: $last"
say "Nothing else in the pipeline notices this — check the deploy run: a"
say "preflight guard may have aborted before 'pages deploy', the Pages"
say "deployment may have failed, or the alias may still point at the"
say "previous build."
exit 1
