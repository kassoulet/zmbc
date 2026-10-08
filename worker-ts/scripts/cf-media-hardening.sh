#!/usr/bin/env bash
# S1 residual: harden the public media host so a stray object can never act
# as a lowres.stream web page, and give the staging sweep a storage backstop.
#
#   CF_API_TOKEN=… ZONE_ID=… ACCOUNT_ID=… worker-ts/scripts/cf-media-hardening.sh
#   MEDIA_HOST=media.example …                 # default media.lowres.stream
#   R2_BUCKET=… R2_PREFIX=…                    # default zmbc-media, lowres-stream/
#
# Token scope: Zone → Transform Rules → Edit (Zone.Rulesets) on the
# lowres.stream zone, plus Account → Workers R2 Storage → Edit. ZONE_ID and
# ACCOUNT_ID: dashboard → lowres.stream → Overview (right column).
#
# 1. Response Header Transform Rules (phase http_response_headers_transform)
#    on the media host:
#    - lowres_media_nosniff, every response:
#        X-Content-Type-Options: nosniff
#        Content-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; sandbox
#      (what raw.githubusercontent.com sends). CSP only binds documents, so
#      the SPA's fetch()/<img> loads — Range GETs, CORS, the decode worker —
#      are unaffected; a navigation to any object renders, at worst, inert.
#    - lowres_media_download, any path whose extension is not one the SPA
#      loads (.zmbc, .avif: -thumbgrid/-poster/.thumb, .json: manifest.json,
#      .meta.json, layout.json):
#        Content-Disposition: attachment
# 2. R2 lifecycle rule `lowres_incoming_expiry` on the bucket: objects under
#    `{R2_PREFIX}incoming/` expire after 2 days. A backstop only — the daily
#    cron (report.ts sweepStaging) deletes them after ~7 h; R2 runs lifecycle
#    rules lazily (within about a day). Published keys (`u/…`) never match.
#
# Idempotent: rules are found by their `ref` / `id` and updated in place;
# other transform rules and other lifecycle rules are left untouched (the
# lifecycle API replaces the whole list, so the others are sent back as-is).
# Prints the plan and changes nothing until you type `apply`.
#
# Check afterwards:
#   curl -sI https://$MEDIA_HOST/<prefix>manifest.json | grep -iE 'nosniff|content-security'
#   curl -sI https://$MEDIA_HOST/<prefix>x.txt         | grep -i content-disposition
set -euo pipefail

: "${CF_API_TOKEN:?set CF_API_TOKEN}" "${ZONE_ID:?set ZONE_ID}" "${ACCOUNT_ID:?set ACCOUNT_ID}"
HOST=${MEDIA_HOST:-media.lowres.stream}
BUCKET=${R2_BUCKET:-zmbc-media}
PREFIX=${R2_PREFIX:-lowres-stream/}
PHASE=http_response_headers_transform
RULESETS="https://api.cloudflare.com/client/v4/zones/$ZONE_ID/rulesets"
LIFECYCLE="https://api.cloudflare.com/client/v4/accounts/$ACCOUNT_ID/r2/buckets/$BUCKET/lifecycle"
LC_ID=lowres_incoming_expiry

cf() { # method url [json]
  curl -sS -X "$1" "$2" -H "Authorization: Bearer $CF_API_TOKEN" \
    -H 'Content-Type: application/json' ${3:+--data "$3"}
}
fail() { echo "Cloudflare API error ($1):" >&2; jq . <<<"$2" >&2; exit 1; }

CSP="default-src 'none'; style-src 'unsafe-inline'; sandbox"
NOSNIFF=$(jq -n --arg host "$HOST" --arg csp "$CSP" '{
  ref: "lowres_media_nosniff",
  description: "Media host: nosniff + inert-document CSP on every response",
  expression: "(http.host eq \"\($host)\")",
  action: "rewrite",
  action_parameters: { headers: {
    "X-Content-Type-Options": { operation: "set", value: "nosniff" },
    "Content-Security-Policy": { operation: "set", value: $csp }
  } },
  enabled: true
}')
DOWNLOAD=$(jq -n --arg host "$HOST" '{
  ref: "lowres_media_download",
  description: "Media host: force download of anything the SPA does not load",
  expression: "(http.host eq \"\($host)\" and not http.request.uri.path.extension in {\"zmbc\" \"avif\" \"json\"})",
  action: "rewrite",
  action_parameters: { headers: {
    "Content-Disposition": { operation: "set", value: "attachment" }
  } },
  enabled: true
}')
LC_RULE=$(jq -n --arg id "$LC_ID" --arg prefix "${PREFIX}incoming/" '{
  id: $id, enabled: true, conditions: { prefix: $prefix },
  deleteObjectsTransition: { condition: { type: "Age", maxAge: 172800 } }
}')

same() { [ "$(jq -S . <<<"$1")" = "$(jq -S . <<<"$2")" ]; }
plan=(); methods=(); urls=(); bodies=()
step() { methods+=("$1"); urls+=("$2"); bodies+=("$3"); }

# ── Transform rules ──────────────────────────────────────────────────────
entry=$(cf GET "$RULESETS/phases/$PHASE/entrypoint")
if [ "$(jq -r .success <<<"$entry")" = true ]; then
  ruleset=$(jq -r .result.id <<<"$entry")
elif jq -e '.errors[]? | select(.code == 10003)' <<<"$entry" >/dev/null; then
  ruleset="" # no response-header transform ruleset in this zone yet
else
  fail "rulesets" "$entry"
fi

if [ -z "$ruleset" ]; then
  plan+=("CREATE the zone's $PHASE ruleset with rules lowres_media_nosniff + lowres_media_download")
  step PUT "$RULESETS/phases/$PHASE/entrypoint" "$(jq -n --argjson a "$NOSNIFF" --argjson b "$DOWNLOAD" '{rules: [$a, $b]}')"
else
  for rule in "$NOSNIFF" "$DOWNLOAD"; do
    ref=$(jq -r .ref <<<"$rule")
    rule_id=$(jq -r --arg ref "$ref" '.result.rules // [] | map(select(.ref == $ref)) | .[0].id // empty' <<<"$entry")
    current=$(jq --arg ref "$ref" '.result.rules // [] | map(select(.ref == $ref)) | .[0] // empty
      | {ref, description, expression, action, action_parameters, enabled}' <<<"$entry")
    if [ -z "$rule_id" ]; then
      plan+=("ADD transform rule '$ref' to ruleset $ruleset")
      step POST "$RULESETS/$ruleset/rules" "$rule"
    elif ! same "$current" "$rule"; then
      plan+=("UPDATE transform rule '$ref' ($rule_id); current: $(jq -c . <<<"$current")")
      step PATCH "$RULESETS/$ruleset/rules/$rule_id" "$rule"
    fi
  done
fi

# ── R2 lifecycle ─────────────────────────────────────────────────────────
lc=$(cf GET "$LIFECYCLE")
[ "$(jq -r .success <<<"$lc")" = true ] || fail "lifecycle" "$lc"
lc_current=$(jq --arg id "$LC_ID" '.result.rules // [] | map(select(.id == $id)) | .[0] // empty' <<<"$lc")
if [ -z "$lc_current" ] || ! same "$lc_current" "$LC_RULE"; then
  plan+=("$( [ -z "$lc_current" ] && echo ADD || echo UPDATE ) R2 lifecycle rule '$LC_ID' on $BUCKET (other rules kept: $(jq -c --arg id "$LC_ID" '[.result.rules // [] | .[] | select(.id != $id) | .id]' <<<"$lc"))")
  step PUT "$LIFECYCLE" "$(jq --arg id "$LC_ID" --argjson r "$LC_RULE" '{rules: ([.result.rules // [] | .[] | select(.id != $id)] + [$r])}' <<<"$lc")"
fi

if [ ${#methods[@]} -eq 0 ]; then
  echo "Media hardening on $HOST / $BUCKET is already up to date — nothing to do."
  exit 0
fi

echo "Plan:"
printf '  - %s\n' "${plan[@]}"
for i in "${!methods[@]}"; do echo "  ${methods[i]} ${urls[i]}"; jq . <<<"${bodies[i]}"; done
read -r -p "Type 'apply' to proceed: " answer
[ "$answer" = apply ] || { echo "Aborted, nothing changed."; exit 1; }

for i in "${!methods[@]}"; do
  res=$(cf "${methods[i]}" "${urls[i]}" "${bodies[i]}")
  [ "$(jq -r .success <<<"$res")" = true ] || fail "${methods[i]} ${urls[i]}" "$res"
done
echo "Done. Check: curl -sI https://$HOST/${PREFIX}manifest.json | grep -iE 'nosniff|content-security'"
