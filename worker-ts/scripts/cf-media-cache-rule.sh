#!/usr/bin/env bash
# Make Cloudflare's edge cache the public media (.zmbc + -thumbgrid.avif)
# on the media host, so a replay or a seek is an edge hit instead of an R2
# Class B read. `.zmbc` is not a default cacheable extension, hence the rule.
#
#   CF_API_TOKEN=… ZONE_ID=… worker-ts/scripts/cf-media-cache-rule.sh
#   MEDIA_HOST=media.example …                          # default media.lowres.stream
#
# Token scope: Zone → Cache Rules → Edit (Zone.Rulesets is enough), on the
# lowres.stream zone only. ZONE_ID: dashboard → lowres.stream → Overview.
#
# The rule (Rulesets API, phase http_request_cache_settings) makes the two
# extensions cache-eligible and RESPECTS the origin Cache-Control for both the
# edge and the browser TTL: upload-complete stamps `public, max-age=86400`
# (worker-ts/src/upload_complete.ts MEDIA_CACHE_CONTROL); objects without one
# get Cloudflare's default TTL (2 h for a 200). Not immutable on purpose —
# the operator tooling's recompress rewrites keys in place and purges the edge.
#
# Free plan: objects over 512 MB are never cached (the upload cap is 1 GiB),
# so those keep costing one R2 read per Range request.
#
# Idempotent: the rule is found by its `ref` and updated in place; other rules
# in the zone's cache-settings phase are left untouched. Prints the plan and
# changes nothing until you type `apply`.
set -euo pipefail

: "${CF_API_TOKEN:?set CF_API_TOKEN}" "${ZONE_ID:?set ZONE_ID}"
HOST=${MEDIA_HOST:-media.lowres.stream}
REF=lowres_media_cache
API="https://api.cloudflare.com/client/v4/zones/$ZONE_ID/rulesets"

cf() { # method path [json]
  curl -sS -X "$1" "$API$2" -H "Authorization: Bearer $CF_API_TOKEN" \
    -H 'Content-Type: application/json' ${3:+--data "$3"}
}

RULE=$(jq -n --arg host "$HOST" --arg ref "$REF" '{
  ref: $ref,
  description: "Media edge cache: .zmbc + .avif, origin Cache-Control",
  expression: "(http.host eq \"\($host)\" and http.request.uri.path.extension in {\"zmbc\" \"avif\"})",
  action: "set_cache_settings",
  action_parameters: {
    cache: true,
    edge_ttl: { mode: "respect_origin" },
    browser_ttl: { mode: "respect_origin" }
  },
  enabled: true
}')

entry=$(cf GET /phases/http_request_cache_settings/entrypoint)
if [ "$(jq -r .success <<<"$entry")" = true ]; then
  ruleset=$(jq -r .result.id <<<"$entry")
  rule_id=$(jq -r --arg ref "$REF" '.result.rules // [] | map(select(.ref == $ref)) | .[0].id // empty' <<<"$entry")
  current=$(jq --arg ref "$REF" '.result.rules // [] | map(select(.ref == $ref)) | .[0] // empty
    | {ref, description, expression, action, action_parameters, enabled}' <<<"$entry")
elif jq -e '.errors[]? | select(.code == 10003)' <<<"$entry" >/dev/null; then
  ruleset=""; rule_id=""; current="" # no cache-settings ruleset in this zone yet
else
  echo "Cloudflare API error:" >&2; jq . <<<"$entry" >&2; exit 1
fi

if [ -n "$current" ] && [ "$(jq -S . <<<"$current")" = "$(jq -S . <<<"$RULE")" ]; then
  echo "Rule '$REF' on $HOST is already up to date — nothing to do."
  exit 0
fi

if [ -z "$ruleset" ]; then
  plan="CREATE the zone's http_request_cache_settings ruleset with rule '$REF'"
  method=PUT; path=/phases/http_request_cache_settings/entrypoint; body=$(jq -n --argjson r "$RULE" '{rules: [$r]}')
elif [ -z "$rule_id" ]; then
  plan="ADD rule '$REF' to ruleset $ruleset"
  method=POST; path=/$ruleset/rules; body=$RULE
else
  plan="UPDATE rule '$REF' ($rule_id) in ruleset $ruleset"
  method=PATCH; path=/$ruleset/rules/$rule_id; body=$RULE
  echo "Current:"; jq . <<<"$current"
fi

echo "Plan: $plan"
echo "  $method $API$path"
jq . <<<"$RULE"
read -r -p "Type 'apply' to proceed: " answer
[ "$answer" = apply ] || { echo "Aborted, nothing changed."; exit 1; }

res=$(cf "$method" "$path" "$body")
if [ "$(jq -r .success <<<"$res")" != true ]; then
  echo "Failed:" >&2; jq . <<<"$res" >&2; exit 1
fi
echo "Done. Check: curl -sI https://$HOST/<key>.zmbc | grep -i cf-cache-status (MISS, then HIT)"
