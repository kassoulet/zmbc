// Watch telemetry: who watched what (migration 0016, `watch_events`).
//
// The browser records one event per playback it starts (the SPA's
// `watch-trace.ts`), carrying the video's bucket key. The event names the
// viewer twice over — the account when the request carries a session, the
// client address always — because the first question asked of this data was
// "who is watching", which an anonymous-only counter cannot answer. Rows are
// pruned after WATCH_RETENTION_SECS (report.ts: pruneD1), like the audit
// trail: this is recent history, not an archive.
//
// The record route is public by nature (most viewers are anonymous), so it is
// the one write path with no identity requirement: it is origin-checked,
// rate-limited per network, and bounded to a plausible video key. Nothing it
// stores is trusted as content — only counted.

import { Env, jsonResponse, getClientIP, ipKey } from './utils';
import { authenticate, verifyCSRF } from './auth';
import { requireAdmin } from './admin_auth';
import { readJsonObject } from './metadata';

/** How long a watch event is kept — the audit trail's half year. */
export const WATCH_RETENTION_SECS = 180 * 86400;

/** Longest key this endpoint accepts; R2's own limit is 1024 bytes and the
 *  catalogue's keys are far shorter. */
const KEY_MAX_CHARS = 512;

/** Bucket object keys are `<prefix>…/<name>.zmbc|.mkv`; a report naming
 *  anything else could not be a video this catalogue served. */
const VIDEO_KEY = /^[A-Za-z0-9._/-]+\.(zmbc|mkv)$/;

/** Reports one network may send per minute. One per playback start, so this
 *  is generous to a household and useless as a write amplifier. */
const WATCH_REPORTS_PER_MIN = 30;

/**
 * Record one watch: `POST /api/watch` `{ key }`.
 *
 * Answers 202 for an accepted report — the player does not wait for it, and a
 * slow D1 write must never delay a video. Anonymous is the normal case:
 * `authenticate()` costs a D1 read only when a session is actually presented,
 * and a stale cookie falls back to the anonymous row rather than losing it.
 */
export async function recordWatch(req: Request, env: Env): Promise<Response> {
  try {
    verifyCSRF(env, req);
  } catch {
    return jsonResponse(403, { error: 'origin verification failed' });
  }

  const ip = getClientIP(req);
  const { rateLimit } = await import('./ratelimit');
  if (!(await rateLimit(env, `watch:${ipKey(ip)}`, WATCH_REPORTS_PER_MIN, 60))) {
    return jsonResponse(429, { error: 'too many watch reports' });
  }

  const body = await readJsonObject<{ key?: unknown }>(req);
  if (body instanceof Response) return body;
  const key = typeof body.key === 'string' ? body.key : '';
  if (key.length > KEY_MAX_CHARS || !VIDEO_KEY.test(key)) {
    return jsonResponse(400, { error: 'invalid video key' });
  }

  const user = await authenticate(env, req).catch(() => null);
  const now = Math.floor(Date.now() / 1000);
  try {
    // Watch time is counted here, at the Worker: the row takes the runtime of
    // the catalogued video (`catalog.duration_ms`), so the client never reports
    // a duration and no second request is needed. `${prefix}/x.zmbc` with no
    // catalog row (a direct URL) records 0 seconds — an unknown runtime is not
    // guessed.
    await env.ZMBC_D1
      .prepare(
        `INSERT INTO watch_events (created_at, object_key, user_id, ip, duration_secs)
         SELECT ?1, ?2, ?3, ?4,
                COALESCE(CAST(ROUND((SELECT duration_ms FROM catalog WHERE object_key = ?2) / 1000.0) AS INTEGER), 0)`
      )
      .bind(now, key, user?.sub ?? null, ip)
      .run();
  } catch (e) {
    // Telemetry is advisory: a missing row must not become a player error.
    console.error('[recordWatch] D1 insert failed:', e);
    return jsonResponse(500, { error: 'could not record watch' });
  }

  return jsonResponse(202, { ok: true });
}

/** The aggregate half of the stats tab: totals plus the most-watched videos.
 *  Runs alongside the other `/api/admin/stats` queries (admin.ts). */
export interface WatchTotals {
  totalWatches: number;
  /** Distinct viewers: an account where there is one, the address otherwise,
   *  so a signed-in viewer who changes network still counts once. */
  uniqueViewers: number;
  /** Watches since 00:00 UTC. */
  watchesToday: number;
  /** Total watch time: the sum of each event's stamped runtime. */
  totalWatchSeconds: number;
  /** Most-watched videos, with the catalogue title when the row has one (a
   *  direct URL that was never catalogued has only its key). */
  topWatches: {
    object_key: string;
    title: string | null;
    watches: number;
    viewers: number;
    seconds: number;
  }[];
}

const TOP_WATCHED = 10;

export async function watchTotals(env: Env, nowSecs: number): Promise<WatchTotals> {
  const db = env.ZMBC_D1;
  const dayStart = nowSecs - (nowSecs % 86400);
  const [totals, viewers, today, top] = await Promise.all([
    db
      .prepare('SELECT COUNT(*) AS count, COALESCE(SUM(duration_secs), 0) AS seconds FROM watch_events')
      .first<{ count: number; seconds: number }>(),
    db
      .prepare('SELECT COUNT(DISTINCT COALESCE(user_id, ip)) AS count FROM watch_events')
      .first<{ count: number }>(),
    db
      .prepare('SELECT COUNT(*) AS count FROM watch_events WHERE created_at >= ?1')
      .bind(dayStart)
      .first<{ count: number }>(),
    db
      .prepare(
        `SELECT w.object_key, m.title, COUNT(*) AS watches,
                COUNT(DISTINCT COALESCE(w.user_id, w.ip)) AS viewers,
                COALESCE(SUM(w.duration_secs), 0) AS seconds
           FROM watch_events w LEFT JOIN catalog_meta m ON m.object_key = w.object_key
          GROUP BY w.object_key ORDER BY watches DESC, w.object_key LIMIT ?1`
      )
      .bind(TOP_WATCHED)
      .all<{ object_key: string; title: string | null; watches: number; viewers: number; seconds: number }>(),
  ]);

  return {
    totalWatches: Number(totals?.count || 0),
    uniqueViewers: Number(viewers?.count || 0),
    watchesToday: Number(today?.count || 0),
    totalWatchSeconds: Number(totals?.seconds || 0),
    topWatches: (top.results ?? []).map((r) => ({
      object_key: String(r.object_key),
      title: r.title == null ? null : String(r.title),
      watches: Number(r.watches || 0),
      viewers: Number(r.viewers || 0),
      seconds: Number(r.seconds || 0),
    })),
  };
}

export interface WatchEvent {
  id: number;
  created_at: number;
  object_key: string;
  user_id: string | null;
  name: string | null;
  ip: string;
}

const PAGE_DEFAULT = 50;
const PAGE_MAX = 200;

/**
 * The watch trace, newest first (admin only): `GET /api/admin/watch`.
 * `?key=` narrows it to one video, `?limit=` caps it.
 *
 * This is the only place raw addresses leave the database; the stats tab is
 * where an operator reads them, and nothing else does.
 */
export async function listWatch(req: Request, env: Env): Promise<Response> {
  if (!(await requireAdmin(env, req))) return jsonResponse(403, { error: 'admin required' });

  try {
    verifyCSRF(env, req);
  } catch {
    return jsonResponse(403, { error: 'origin verification failed' });
  }

  const url = new URL(req.url);
  const key = url.searchParams.get('key');
  const rawLimit = Number(url.searchParams.get('limit') ?? PAGE_DEFAULT);
  const limit = Number.isFinite(rawLimit)
    ? Math.max(1, Math.min(PAGE_MAX, Math.floor(rawLimit)))
    : PAGE_DEFAULT;

  // LEFT JOIN: a deleted account (or a direct URL's anonymous viewer) still
  // leaves its event readable.
  const sql =
    `SELECT w.id, w.created_at, w.object_key, w.user_id, u.name, w.ip
       FROM watch_events w LEFT JOIN users u ON u.user_id = w.user_id` +
    (key ? ' WHERE w.object_key = ?1' : '') +
    ' ORDER BY w.created_at DESC, w.id DESC LIMIT ?' +
    (key ? '2' : '1');

  const stmt = env.ZMBC_D1.prepare(sql);
  const rows = key
    ? await stmt.bind(key, limit).all<Record<string, unknown>>()
    : await stmt.bind(limit).all<Record<string, unknown>>();

  const entries: WatchEvent[] = (rows.results ?? []).map((row) => ({
    id: Number(row.id),
    created_at: Number(row.created_at),
    object_key: String(row.object_key),
    user_id: row.user_id === null ? null : String(row.user_id),
    name: row.name === null ? null : String(row.name),
    ip: String(row.ip),
  }));

  return jsonResponse(200, { entries, limit });
}
