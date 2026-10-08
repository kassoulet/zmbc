#!/usr/bin/env bash
# S18 one-time bootstrap: record in `d1_migrations` the migrations a database
# already got by hand, so `wrangler d1 migrations apply` (CI) never re-runs
# them. Run ONCE against prod before the first CI deploy that applies
# migrations; afterwards it reports nothing to do.
#
#   worker-ts/scripts/d1-migrations-bootstrap.sh                 # prod (--remote)
#   worker-ts/scripts/d1-migrations-bootstrap.sh --local [--persist-to DIR]
#
# Only the non-re-runnable migrations are ever recorded, and only when the
# database provably has them (read-only probes: sqlite_master, PRAGMA
# table_info):
#   0003  ADD COLUMN catalog.hidden + users.token_version — re-running fails
#   0004  catalog_public filters `hidden < 2` — re-running would turn every
#         admin "unlisted" ceiling into private
# 0000-0002 are left unrecorded on purpose: they are IF NOT EXISTS / WHERE-
# guarded, so `migrations apply` re-runs them as no-ops (or fills a gap).
# Nothing is written until you type `record`.
set -euo pipefail
cd "$(dirname "$0")/.."

DB=lowres-stream-metadata
TARGET=(--remote)
if [ "${1:-}" = "--local" ]; then shift; TARGET=(--local "$@"); fi

# One query → one JSON row per line.
q() {
  npx wrangler d1 execute "$DB" "${TARGET[@]}" --json --command "$1" |
    node -e 'let s="";process.stdin.on("data",d=>s+=d).on("end",()=>{for(const r of JSON.parse(s)[0].results)console.log(JSON.stringify(r))})'
}
has() { grep -qxF "{\"o\":\"$1\"}" <<<"$objects"; }
col() { q "PRAGMA table_info($1)" | grep -qF "\"name\":\"$2\""; }

echo "Inspecting $DB (${TARGET[*]}), read-only…"
objects=$(q "SELECT type || ':' || name AS o FROM sqlite_master")
if ! has table:users; then
  echo "Fresh database: nothing to record — \`migrations apply\` builds it from 0000."
  exit 0
fi

col catalog hidden && hidden=1 || hidden=0
col users token_version && tv=1 || tv=0
q "SELECT sql FROM sqlite_master WHERE name = 'catalog_public'" | grep -qF 'hidden < 2' && ceiling=1 || ceiling=0
echo "  catalog.hidden: $hidden  users.token_version: $tv  catalog_public has 'hidden < 2': $ceiling"
if [ "$hidden" != "$tv" ]; then
  echo "ABORT: 0003 is half-applied (one of its two columns exists). Fix by hand first." >&2
  exit 1
fi
if [ "$ceiling" = 1 ] && [ "$hidden" = 0 ]; then
  echo "ABORT: the 0004 view exists without 0003's columns — inconsistent, fix by hand." >&2
  exit 1
fi

recorded=""
has table:d1_migrations && recorded=$(q "SELECT name FROM d1_migrations")
echo "  already in d1_migrations: $(grep -o '"name":"[^"]*"' <<<"$recorded" | cut -d'"' -f4 | tr '\n' ' ')"

todo=()
[ "$hidden" = 1 ] && todo+=(0003_moderation_sessions.sql)
[ "$ceiling" = 1 ] && todo+=(0004_moderation_ceiling.sql)
values=""
for m in "${todo[@]}"; do
  grep -qF "\"name\":\"$m\"" <<<"$recorded" || values+="${values:+, }('$m')"
done
if [ -z "$values" ]; then
  echo "Nothing to record. Pending migrations:"
  npx wrangler d1 migrations list "$DB" "${TARGET[@]}"
  exit 0
fi

# wrangler 4's own DDL (getCreateMigrationsTableQuery), so apply finds it as-is.
sql="CREATE TABLE IF NOT EXISTS d1_migrations(
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    name       TEXT UNIQUE,
    applied_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP NOT NULL
);
INSERT OR IGNORE INTO d1_migrations (name) VALUES $values;"
# 0003's index is only created by 0003 itself; it is IF NOT EXISTS, so add it
# in case the columns came from somewhere else.
has index:idx_catalog_meta_version ||
  sql+=$'\nCREATE INDEX IF NOT EXISTS idx_catalog_meta_version ON catalog_meta(catalog_version);'

printf '\nWill run against %s (%s):\n\n%s\n\n' "$DB" "${TARGET[*]}" "$sql"
read -r -p "Type 'record' to write it: " answer
[ "$answer" = record ] || { echo "Aborted, nothing written."; exit 1; }
npx wrangler d1 execute "$DB" "${TARGET[@]}" --command "$sql"
echo "Recorded. Pending migrations (CI applies these next):"
npx wrangler d1 migrations list "$DB" "${TARGET[@]}"
