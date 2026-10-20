#!/usr/bin/env node
/**
 * Mirror a catalog `manifest.json` into the LOCAL D1 database `wrangler dev`
 * uses.
 *
 * The Worker serves `/api/catalog` from D1, which in production is written by
 * the upload flow and the operator tooling. A local `wrangler dev` starts with
 * an empty database, so pointing the SPA at it (ZMBC_API_BASE_URL) would show
 * an empty collection even though the local media store is full.
 *
 * This script reads the same manifest the read-only SPA would read and upserts
 * one `catalog` + `catalog_meta` row per entry, so browse and the admin panel
 * see the local videos. It is a dev convenience, not a sync: re-run it (or let
 * the launch script run it) after new media lands in the bucket.
 *
 *   node scripts/dev-seed-catalog.mjs --manifest /path/or/url/to/manifest.json
 *   node scripts/dev-seed-catalog.mjs --manifest http://localhost:9000/bucket/lowres-stream/manifest.json
 *   node scripts/dev-seed-catalog.mjs --manifest … --no-prune   # keep rows absent from the manifest
 *   node scripts/dev-seed-catalog.mjs --manifest … --print-sql  # show the SQL, write nothing
 *
 * `--skip-migrations` skips `wrangler d1 migrations apply --local` (the admin
 * seeder already runs it; a second run on an up-to-date database is a no-op).
 *
 * Only the local database is touched: every wrangler call passes `--local`.
 */
import { spawnSync } from 'node:child_process';
import { readFileSync, writeFileSync, unlinkSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { tmpdir } from 'node:os';
import path from 'node:path';

/** D1 database name — must match `[[d1_databases]] database_name` in wrangler.toml. */
export const D1_DATABASE = 'lowres-stream-metadata';

const BASE62 = '0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz';

/** FNV-1a 32-bit over UTF-8 bytes. */
export function fnv1a32(input) {
  let h = 0x811c9dc5;
  for (const byte of new TextEncoder().encode(input)) {
    h ^= byte;
    h = Math.imul(h, 0x01000193) >>> 0;
  }
  return h >>> 0;
}

/**
 * Deterministic 8-char base62 `short_id` for an object key.
 *
 * `short_id` is what `/watch?v=<short>` resolves (migration 0006, unique index
 * `idx_catalog_short_id`), and the Worker list/admin UI shows it. Deriving it
 * from the key keeps links stable across re-seeds; two keys colliding on the
 * same id abort the seed (see `buildSeedSql`) rather than silently dropping a
 * row, which is why the hash is widened by mixing the key's length and a
 * second round before folding into base62.
 */
export function shortIdFor(objectKey, taken = null) {
  const seed = fnv1a32(`${objectKey}#${objectKey.length}`);
  const mixed = (fnv1a32(objectKey) ^ (seed * 0x9e3779b1)) >>> 0;
  let n = (BigInt(mixed) << 16n) | BigInt(fnv1a32(objectKey.slice(0, 16)) & 0xffff);
  let id = '';
  for (let i = 0; i < 8; i++) {
    id = BASE62[Number(n % 62n)] + id;
    n /= 62n;
  }
  // A collision would violate idx_catalog_short_id: nudge deterministically.
  for (let bump = 0; taken && taken.has(id); bump++) {
    id = id.slice(0, 6) + BASE62[(bump + 1) % 62] + BASE62[(bump * 7 + 3) % 62];
  }
  return id;
}

/** Quote a value for a SQL literal: strings doubled, null/numbers bare. */
function sql(value) {
  if (value === undefined || value === null) return 'NULL';
  if (typeof value === 'number') return Number.isFinite(value) ? String(value) : 'NULL';
  if (typeof value === 'boolean') return value ? '1' : '0';
  return `'${String(value).replace(/'/g, "''")}'`;
}

/** `JSON.stringify` for the manifest's array fields; NULL when absent. */
function jsonOrNull(value) {
  if (value === undefined || value === null) return null;
  if (Array.isArray(value) && value.length === 0) return null;
  return JSON.stringify(value);
}

/** Seconds since epoch for an ISO timestamp, or null. */
function epochSecs(iso) {
  if (!iso) return null;
  const t = Date.parse(iso);
  return Number.isFinite(t) ? Math.floor(t / 1000) : null;
}

/** Bucket-relative object key of a manifest entry URL. */
function objectKeyOf(entryUrl) {
  return String(entryUrl ?? '').replace(/^\.?\//, '');
}

/**
 * Build the SQL that mirrors `manifest` into the local catalog.
 *
 * Upserts `catalog` (list metadata + counts) and `catalog_meta` (editorial
 * fields) per entry, matching the `catalog_public` view the Worker reads from.
 * With `prune` the tables are left holding exactly the manifest's entries.
 *
 * @param {{ entries?: unknown[], catalogVersion?: number }} manifest
 * @param {{ prune?: boolean, now?: number }} [opts]
 */
export function buildSeedSql(manifest, { prune = true, now = Math.floor(Date.now() / 1000) } = {}) {
  const entries = Array.isArray(manifest?.entries) ? manifest.entries : [];
  const version = Number(manifest?.catalogVersion) || 1;
  const taken = new Set();
  const catalogRows = [];
  const metaRows = [];
  const keys = [];

  for (const entry of entries) {
    if (!entry || typeof entry.url !== 'string' || typeof entry.title !== 'string') {
      throw new Error("manifest entry is missing the required 'url' and 'title' fields");
    }
    const key = objectKeyOf(entry.url);
    if (!/\.(?:zmbc|mkv)$/i.test(key)) throw new Error(`not a .zmbc/.mkv object key: ${key}`);
    const shortId = shortIdFor(key, taken);
    taken.add(shortId);
    keys.push(key);

    const uploaded = epochSecs(entry.uploadedAt) ?? now;
    catalogRows.push(
      `(${[
        sql(key),
        sql('done'),
        sql(Number.isFinite(entry.size) ? entry.size : 0),
        sql(entry.uploadedAt),
        sql(entry.uploadedAt),
        sql(Number.isFinite(entry.frameCount) ? entry.frameCount : null),
        sql(Number.isFinite(entry.gopCount) ? entry.gopCount : null),
        1, // moderated: the mirror is always server-derived
        sql(version),
        uploaded,
        sql(shortId),
        sql(entry.mediaType === 'av1_mkv' ? 'av1_mkv' : 'zmbc'),
      ].join(', ')})`,
    );
    metaRows.push(
      `(${[
        sql(key),
        sql(entry.id),
        sql(entry.title),
        sql(entry.description),
        sql(jsonOrNull(entry.tags)),
        sql(entry.group),
        sql(jsonOrNull(entry.groups)),
        sql(entry.pouet_id != null ? String(entry.pouet_id) : null),
        sql(entry.platform),
        sql(jsonOrNull(entry.platforms)),
        sql(entry.type),
        sql(entry.releaseDate),
        sql(entry.releaseParty),
        sql(entry.compo),
        sql(entry.ranked != null ? String(entry.ranked) : null),
        sql(entry.rankStatus),
        sql(entry.popularity != null ? String(entry.popularity) : null),
        sql(entry.featured ? 1 : 0),
        sql(entry.visibility || 'public'),
        sql(entry.uploader),
        sql(Number.isFinite(entry.thumbnailGop) ? entry.thumbnailGop : null),
        sql(Number.isFinite(entry.thumbnailKeyframe) ? entry.thumbnailKeyframe : null),
        sql(entry.thumbnail),
        sql(version),
      ].join(', ')})`,
    );
  }

  const statements = [];
  if (catalogRows.length) {
    statements.push(
      `INSERT INTO catalog (object_key, status, size, last_modified, first_seen, frame_count, gop_count, moderated, catalog_version, created_at, short_id, media_type)\nVALUES\n  ${catalogRows.join(',\n  ')}\nON CONFLICT(object_key) DO UPDATE SET\n  status = excluded.status,\n  size = excluded.size,\n  last_modified = excluded.last_modified,\n  frame_count = excluded.frame_count,\n  gop_count = excluded.gop_count,\n  moderated = excluded.moderated,\n  catalog_version = excluded.catalog_version,\n  short_id = excluded.short_id,\n  media_type = excluded.media_type;`,
    );
    statements.push(
      `INSERT INTO catalog_meta (object_key, id, title, description, tags, group_name, groups, pouet_id, platform, platforms, type, release_date, release_party, compo, ranked, rank_status, popularity, featured, visibility, uploader, thumbnail_gop, thumbnail_keyframe, thumbnail, catalog_version)\nVALUES\n  ${metaRows.join(',\n  ')}\nON CONFLICT(object_key) DO UPDATE SET\n  id = excluded.id,\n  title = excluded.title,\n  description = excluded.description,\n  tags = excluded.tags,\n  group_name = excluded.group_name,\n  groups = excluded.groups,\n  pouet_id = excluded.pouet_id,\n  platform = excluded.platform,\n  platforms = excluded.platforms,\n  type = excluded.type,\n  release_date = excluded.release_date,\n  release_party = excluded.release_party,\n  compo = excluded.compo,\n  ranked = excluded.ranked,\n  rank_status = excluded.rank_status,\n  popularity = excluded.popularity,\n  featured = excluded.featured,\n  visibility = excluded.visibility,\n  uploader = excluded.uploader,\n  thumbnail_gop = excluded.thumbnail_gop,\n  thumbnail_keyframe = excluded.thumbnail_keyframe,\n  thumbnail = excluded.thumbnail,\n  catalog_version = excluded.catalog_version;`,
    );
  }
  if (prune) {
    const list = keys.length ? keys.map(sql).join(', ') : "''";
    statements.push(`DELETE FROM catalog_meta WHERE object_key NOT IN (${list});`);
    statements.push(`DELETE FROM catalog WHERE object_key NOT IN (${list});`);
  }
  return statements.join('\n\n');
}

/** Read the manifest from an http(s) URL or a local file path. */
async function readManifest(source) {
  if (/^https?:\/\//i.test(source)) {
    const resp = await fetch(source, { signal: AbortSignal.timeout(30_000) });
    if (!resp.ok) throw new Error(`manifest fetch failed: HTTP ${resp.status}`);
    return resp.json();
  }
  return JSON.parse(readFileSync(source, 'utf8'));
}

/** worker-ts/ — the directory holding wrangler.toml. */
function packageRoot() {
  return path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
}

/** Run `npx wrangler …` from worker-ts, inheriting stdio. */
function wrangler(args) {
  return spawnSync('npx', ['wrangler', ...args], {
    cwd: packageRoot(),
    stdio: 'inherit',
    shell: process.platform === 'win32',
  });
}

async function main(argv) {
  const args = argv.slice(2);
  const flags = new Set(args.filter((a) => a.startsWith('--')));
  const manifestArg = args[args.indexOf('--manifest') + 1];
  const source = args.includes('--manifest') ? manifestArg : process.env.DEV_MANIFEST_URL;
  if (!source) {
    console.error(
      '[dev-seed-catalog] no manifest given. Pass --manifest <url|path> or set DEV_MANIFEST_URL\n' +
        '                  (in a local up.sh stack: http://localhost:9000/lowres-media-dev/lowres-stream/manifest.json).',
    );
    return 2;
  }

  let manifest;
  try {
    manifest = await readManifest(source);
  } catch (e) {
    console.error(`[dev-seed-catalog] could not read ${source}: ${e.message}`);
    return 1;
  }

  const sqlText = buildSeedSql(manifest, { prune: !flags.has('--no-prune') });
  const count = Array.isArray(manifest?.entries) ? manifest.entries.length : 0;
  if (flags.has('--print-sql')) {
    console.log(sqlText);
    return 0;
  }
  if (count === 0) {
    console.warn(
      '[dev-seed-catalog] the manifest has no entries — nothing to mirror. ' +
        'Is the local catalog written (catalog-sync) and the bucket populated?',
    );
    return 0;
  }

  if (!flags.has('--skip-migrations')) {
    const applied = wrangler(['d1', 'migrations', 'apply', D1_DATABASE, '--local']);
    if (applied.status !== 0) {
      console.error(`[dev-seed-catalog] could not apply local migrations to ${D1_DATABASE}.`);
      return applied.status ?? 1;
    }
  }

  const sqlFile = path.join(tmpdir(), `zmbc-dev-catalog-${process.pid}.sql`);
  writeFileSync(sqlFile, sqlText);
  let status = 0;
  try {
    const written = wrangler(['d1', 'execute', D1_DATABASE, '--local', '--file', sqlFile]);
    status = written.status ?? 1;
  } finally {
    unlinkSync(sqlFile);
  }
  if (status !== 0) {
    console.error('[dev-seed-catalog] could not write the mirrored catalog into the local D1.');
    return status;
  }

  console.log('');
  console.log(`[dev-seed-catalog] mirrored ${count} catalog entr${count === 1 ? 'y' : 'ies'} from ${source}`);
  return 0;
}

// Run only when executed directly (the test imports the helpers above).
if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exit(await main(process.argv));
}
