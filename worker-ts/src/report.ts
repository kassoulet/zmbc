// Daily operator report (Cron Trigger, wrangler.toml [triggers]).
//
// Two parts, one run:
// - Bucket sweep: every R2 object must be registered — a catalogued
//   `.zmbc`, one of its sidecars (`-thumbgrid.avif`, `.meta.json`,
//   `.thumb.avif`, the catalog_meta `thumbnail`), the manifest, or an
//   upload still in flight (unexpired pending grant). Anything else is an
//   orphan (e.g. a PUT whose upload-complete failed). Catalogued videos whose
//   object is gone are reported as `missing`. Report only — never deletes,
//   except the staging sweep below.
// - Staging sweep: `incoming/` objects older than any grant's
//   completion window are deleted — a PUT whose upload-complete never came
//   (or was refused before it could clean up) would otherwise stay forever.
// - Digest: users, videos and removals since the previous cron run (an
//   admin "Run now" never moves that watermark).
// - D1 pruning: rate-limit windows and long-dead upload grants.
//
// The latest report is stored in D1 (`operator_reports`, read by the admin
// Stats tab via GET /api/admin/report). Mail goes out through the
// `DIGEST_EMAIL` send_email binding when there is something to say: any
// digest change, or — weekly, on Mondays — a non-empty sweep. No binding,
// no mail; the stored report still updates.

import { Env, jsonResponse, stagingKey, sourceSuffix, PRESIGN_TTL_SECS, COMPLETE_WINDOW_SECS } from './utils';
import { requireAdmin } from './admin_auth';
import { verifyCSRF } from './auth';
import { objectStore } from './s3';
import { AUDIT_RETENTION_SECS } from './audit';

export interface BucketObject {
  key: string;
  size: number;
}

export interface Report {
  run_at: number;
  since: number;
  scanned: number;
  /** First REPORT_MAX_LISTED, keys clipped; the totals are below. */
  orphans: BucketObject[];
  missing: string[];
  orphan_count: number;
  missing_count: number;
  new_users: string[];
  new_videos: { key: string; title: string | null; uploader: string | null }[];
  removed: string[];
}

const DAY = 86400;
/** The report is one D1 row (2 MB max) — planted orphans with long keys
 *  used to overflow it, so the insert threw and the mail never went out. */
export const REPORT_MAX_LISTED = 200;
const KEY_MAX_CHARS = 200;
/** RFC 5322: ≤ 998 octets per line. 240 code points × 4 bytes fits. */
const LINE_MAX_CHARS = 240;

/** Truncate to `max` code points (never splits a surrogate pair). */
function clip(s: string, max: number): string {
  const cps = Array.from(s);
  return cps.length > max ? cps.slice(0, max - 1).join('') + '…' : s;
}
/** Per-video sidecar suffixes (also deleted with the video, see admin.ts).
 *  `.report.json` is the upload page's encoding report — client-written, but
 *  it shares the video's stem, so it leaves when the video does. */
export const SIDECARS = ['-thumbgrid.avif', '.meta.json', '.thumb.avif', '.report.json'];

/** Every key the catalog accounts for. Pure — unit-tested. */
export function registeredKeys(
  catalogKeys: string[],
  thumbnails: (string | null)[],
  inflight: string[],
  prefix: string
): Set<string> {
  // In-flight uploads are registered at their final key AND at the staging
  // twin their PUT actually writes.
  const keys = new Set<string>([`${prefix}manifest.json`, ...inflight, ...inflight.map((k) => stagingKey(k, prefix))]);
  for (const key of catalogKeys) {
    keys.add(key);
    const stem = key.replace(/\.(zmbc|mkv)$/, '');
    for (const suffix of SIDECARS) keys.add(stem + suffix);
  }
  for (const t of thumbnails) if (t) keys.add(t);
  return keys;
}

/** The plain-text mail body; '' when there is nothing worth sending. */
export function digestText(r: Report, weekly: boolean): string {
  const lines: string[] = [];
  // Titles/names/keys are user-chosen — controls (CR/LF included), bidi
  // and line separators are stripped so every line is ours, one per item.
  const line = (s: string) => clip(s.replace(/[\p{Cc}\p{Cf}\p{Zl}\p{Zp}]/gu, ''), LINE_MAX_CHARS);
  const section = (title: string, items: string[], total = items.length) => {
    if (!total) return;
    const shown = items.slice(0, REPORT_MAX_LISTED);
    lines.push(`${title} (${total})`, ...shown.map((i) => line(`  - ${i}`)));
    if (total > shown.length) lines.push(`  … and ${total - shown.length} more`);
    lines.push('');
  };
  section('New users', r.new_users);
  section(
    'New videos',
    r.new_videos.map((v) => `${v.title || v.key}${v.uploader ? ` by ${v.uploader}` : ''}`)
  );
  section('Removed by moderation', r.removed);
  if (weekly) {
    section('Unregistered bucket files', r.orphans.map((o) => `${o.key} (${o.size} B)`), r.orphan_count);
    section('Catalogued but missing from the bucket', r.missing, r.missing_count);
  }
  return lines.join('\r\n');
}

async function listBucket(env: Env, prefix?: string): Promise<R2Object[]> {
  const bucket = objectStore(env);
  const out: R2Object[] = [];
  let cursor: string | undefined;
  do {
    const page = await bucket.list({ prefix, cursor, limit: 1000 });
    out.push(...page.objects);
    cursor = page.truncated ? page.cursor : undefined;
  } while (cursor);
  return out;
}

/** A staged object this old is past every grant that could complete it:
 *  the PUT starts within PRESIGN_TTL_SECS of the grant and upload-complete
 *  must follow within COMPLETE_WINDOW_SECS; an hour of margin on top. */
export const STAGING_MAX_AGE_SECS = PRESIGN_TTL_SECS + COMPLETE_WINDOW_SECS + 3600;

/** Delete stale staging objects; returns the deleted keys. */
export async function sweepStaging(env: Env, nowSecs: number): Promise<string[]> {
  const prefix = `${env.R2_PREFIX || 'lowres-stream/'}incoming/`;
  const cutoffMs = (nowSecs - STAGING_MAX_AGE_SECS) * 1000;
  const stale = (await listBucket(env, prefix))
    .filter((o) => o.uploaded.getTime() < cutoffMs)
    .map((o) => o.key);
  // R2 deletes at most 1000 keys per call.
  const bucket = objectStore(env);
  for (let i = 0; i < stale.length; i += 1000) await bucket.delete(stale.slice(i, i + 1000));
  return stale;
}

export async function buildReport(env: Env, nowSecs: number): Promise<Report> {
  const db = env.ZMBC_D1;
  const prefix = env.R2_PREFIX || 'lowres-stream/';
  const last = await db
    .prepare('SELECT run_at FROM operator_reports WHERE id = 1')
    .first<{ run_at: number }>();
  const since = last?.run_at ?? nowSecs - DAY;
  // The operator catalog tooling stamps first_seen (ISO, no created_at); the Worker stamps
  // created_at (unix secs). Either counts as "new".
  const sinceIso = new Date(since * 1000).toISOString().slice(0, 19);

  const [listed, catalog, thumbs, inflight, users, videos, removed] = await Promise.all([
    listBucket(env),
    db.prepare('SELECT object_key, status FROM catalog').all<{ object_key: string; status: string }>(),
    db.prepare('SELECT thumbnail FROM catalog_meta WHERE thumbnail IS NOT NULL').all<{ thumbnail: string }>(),
    db.prepare('SELECT key FROM pending_uploads WHERE expires_at > ?1').bind(nowSecs).all<{ key: string }>(),
    db.prepare('SELECT name FROM users WHERE created_at > ?1 ORDER BY created_at').bind(since).all<{ name: string }>(),
    db
      .prepare(
        `SELECT c.object_key AS key, m.title, m.uploader FROM catalog c
           LEFT JOIN catalog_meta m ON m.object_key = c.object_key
          WHERE c.created_at > ?1 OR (c.created_at IS NULL AND c.first_seen > ?2)
          ORDER BY c.object_key`
      )
      .bind(since, sinceIso)
      .all<{ key: string; title: string | null; uploader: string | null }>(),
    db
      .prepare('SELECT object_key FROM moderation_tombstones WHERE created_at > ?1')
      .bind(since)
      .all<{ object_key: string }>(),
  ]);

  const objects: BucketObject[] = listed.map((o) => ({ key: o.key, size: o.size }));
  const rows = catalog.results ?? [];
  const registered = registeredKeys(
    rows.map((r) => r.object_key),
    (thumbs.results ?? []).map((r) => r.thumbnail),
    (inflight.results ?? []).map((r) => r.key),
    prefix
  );
  const present = new Set(objects.map((o) => o.key));
  // Moderation deletes move objects to `trash/`, which is deliberately not
  // catalogued: don't page the operator about every recoverable deletion.
  const trash = `${prefix}trash/`;
  // A retained source capture (`<stem>-source.avi`, one object per joined
  // part) belongs to the video it sits beside. The catalog cannot enumerate
  // them — the part count is the upload's — so they are matched against the
  // catalogued stems instead of being spelled out key by key.
  const stems = new Set(rows.map((r) => r.object_key.replace(/\.(zmbc|mkv)$/, '')));
  const isRetainedSource = (key: string): boolean => {
    const stem = key.slice(0, key.lastIndexOf('-source'));
    return stem.length > 0 && stems.has(stem) && sourceSuffix(key, stem) !== null;
  };
  const orphans = objects.filter(
    (o) => !registered.has(o.key) && !o.key.startsWith(trash) && !isRetainedSource(o.key)
  );
  const missing = rows.filter((r) => r.status !== 'removed' && !present.has(r.object_key)).map((r) => r.object_key);
  // Digest lists are bounded by the register/upload limits; the sweep lists
  // are not (anyone can plant objects through a grant), so cap and clip them.

  return {
    run_at: nowSecs,
    since,
    scanned: objects.length,
    orphans: orphans.slice(0, REPORT_MAX_LISTED).map((o) => ({ key: clip(o.key, KEY_MAX_CHARS), size: o.size })),
    missing: missing.slice(0, REPORT_MAX_LISTED).map((k) => clip(k, KEY_MAX_CHARS)),
    orphan_count: orphans.length,
    missing_count: missing.length,
    new_users: (users.results ?? []).map((r) => r.name),
    new_videos: videos.results ?? [],
    removed: (removed.results ?? []).map((r) => r.object_key),
  };
}

async function sendDigest(env: Env, r: Report, body: string): Promise<void> {
  const from = env.DIGEST_FROM || 'digest@lowres.stream';
  const to = env.DIGEST_TO || '';
  const date = new Date(r.run_at * 1000);
  const raw = [
    `From: lowres.stream <${from}>`,
    `To: ${to}`,
    `Subject: lowres.stream digest ${date.toISOString().slice(0, 10)}`,
    `Date: ${date.toUTCString()}`,
    `Message-ID: <${crypto.randomUUID()}@lowres.stream>`,
    'MIME-Version: 1.0',
    'Content-Type: text/plain; charset=utf-8',
    'Content-Transfer-Encoding: 8bit',
    '',
    body,
  ].join('\r\n');
  // Dynamic import: the module exists only in the Workers runtime (vitest
  // never reaches this path — no binding in tests).
  const { EmailMessage } = await import('cloudflare:email');
  await env.DIGEST_EMAIL!.send(new EmailMessage(from, to, raw));
}

/** Build, store and (when worth it) mail the report. `mail` = the cron
 *  run: only it advances the digest watermark (`run_at` column) — an
 *  admin "Run now" keeps it, so the next cron still mails what changed. */
export async function runReport(env: Env, nowSecs: number, mail: boolean): Promise<Report> {
  const report = await buildReport(env, nowSecs);
  await env.ZMBC_D1
    .prepare('INSERT OR REPLACE INTO operator_reports (id, run_at, report) VALUES (1, ?1, ?2)')
    .bind(mail ? nowSecs : report.since, JSON.stringify(report))
    .run();
  const weekly = new Date(nowSecs * 1000).getUTCDay() === 1;
  const body = digestText(report, weekly);
  if (mail && body && env.DIGEST_EMAIL && env.DIGEST_TO) {
    await sendDigest(env, report, body);
  }
  return report;
}

/** Drop rate-limit windows past their end (the longest is a day) and
 *  grants long past their window — by then their staging object is swept,
 *  so presign's never-reuse-a-key check loses nothing. */
export async function pruneD1(env: Env, nowSecs: number): Promise<void> {
  const db = env.ZMBC_D1;
  await db.batch([
    db.prepare('DELETE FROM rate_limits WHERE window_start < ?1').bind(nowSecs - 2 * DAY),
    db.prepare('DELETE FROM pending_uploads WHERE expires_at < ?1').bind(nowSecs - 7 * DAY),
    // The modification trail is history, not an archive: half a year of it.
    db.prepare('DELETE FROM audit_log WHERE created_at < ?1').bind(nowSecs - AUDIT_RETENTION_SECS),
  ]);
}

/** GET: latest stored report. POST: run now (stored, never mailed). Admin only. */
export async function adminReport(req: Request, env: Env): Promise<Response> {
  if (!(await requireAdmin(env, req))) return jsonResponse(403, { error: 'admin required' });
  try {
    verifyCSRF(env, req);
  } catch {
    return jsonResponse(403, { error: 'origin verification failed' });
  }
  if (req.method === 'POST') {
    return jsonResponse(200, await runReport(env, Math.floor(Date.now() / 1000), false));
  }
  const row = await env.ZMBC_D1
    .prepare('SELECT report FROM operator_reports WHERE id = 1')
    .first<{ report: string }>();
  return jsonResponse(200, row ? JSON.parse(row.report) : null);
}
