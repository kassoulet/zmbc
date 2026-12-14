// The modification trail (`audit_log`, migration 0013).
//
// One row per change the API makes, so "who moved this video to private?" or
// "what did the last metadata save touch?" is a query instead of an
// archaeology exercise over bucket timestamps. Every write goes through
// `audit()`:
//
// - It NEVER throws and never fails the request it records. A lost audit row
//   is a gap in the trail; a failed upload because of one is a bug.
// - `actor_id` is the authenticated account, `actor_name` its display name
//   (or the service that acted), `object_key` the video, `subject_id` the
//   account an admin action was about.
// - `detail` is JSON: what changed, in whatever shape suits the action —
//   per-field old → new for metadata, the trashed keys for a delete.
//
// Reads: `GET /api/admin/audit` (admin-only, see admin.ts:listAudit).

import { Env } from './utils';
import { nowSecs } from './utils';

/** Actions recorded. Kept as a union so a typo is a type error, not a row
 *  nobody can group. */
export type AuditAction =
  | 'video.upload'
  | 'video.update'
  | 'video.visibility'
  | 'video.delete'
  | 'video.recompress'
  | 'video.thumbgrid_regenerate'
  | 'account.register'
  | 'account.role'
  | 'catalog.backfill';

export interface AuditEntry {
  action: AuditAction;
  /** The account that performed it; null for a service or the scheduler. */
  actorId?: string | null;
  /** Display name, or a service name (e.g. `catalog-poller`). */
  actorName?: string | null;
  /** The video involved, when the change is about one. */
  objectKey?: string | null;
  /** The account the change was about (admin actions on users). */
  subjectId?: string | null;
  /** JSON-serialisable description of the change. */
  detail?: unknown;
}

/** Rows kept by `pruneD1` (report.ts): half a year of history. */
export const AUDIT_RETENTION_SECS = 180 * 24 * 60 * 60;

/**
 * Append one row to the trail.
 *
 * Best-effort by contract: the insert's failure is logged and swallowed, so a
 * D1 hiccup can never turn a successful upload or edit into an error.
 */
export async function audit(env: Env, entry: AuditEntry): Promise<void> {
  try {
    // A display name is a read away and makes the trail readable without a
    // join; an explicit `actorName` (a service) always wins over the lookup.
    let actorName: string | null = entry.actorName ?? null;
    if (actorName === null && entry.actorId) {
      const row = await env.ZMBC_D1
        .prepare('SELECT name FROM users WHERE user_id = ?1')
        .bind(entry.actorId)
        .first<{ name: string }>();
      actorName = row?.name ?? null;
    }
    await env.ZMBC_D1
      .prepare(
        `INSERT INTO audit_log (created_at, action, actor_id, actor_name, object_key, subject_id, detail)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)`
      )
      .bind(
        nowSecs(),
        entry.action,
        entry.actorId ?? null,
        actorName,
        entry.objectKey ?? null,
        entry.subjectId ?? null,
        entry.detail === undefined ? null : JSON.stringify(entry.detail)
      )
      .run();
  } catch (e) {
    console.error('[audit] could not record', entry.action, entry.objectKey, e);
  }
}

/** A value in the form the column stores it, for comparing two of them:
 *  absent and `null` are the same nothing, a boolean is the 0/1 it is written
 *  as, and an array is its JSON text. */
function comparable(value: unknown): string | null {
  if (value === null || value === undefined) return null;
  if (typeof value === 'boolean') return value ? '1' : '0';
  if (Array.isArray(value)) return JSON.stringify(value.map((x) => String(x)));
  return String(value);
}

/** Values as they will be stored, from the PATCH request's own field names. */
export type MetadataValues = Record<string, unknown>;

/**
 * Per-field `{ from, to }` for the fields a PATCH actually changes.
 *
 * `before` is the row read just before the update and `after` the values the
 * request sets; a field that ends up with the value it already had is dropped,
 * so the trail records the change, not the whole payload the client sent.
 */
export function diffFields(
  before: Record<string, unknown>,
  after: MetadataValues
): Record<string, { from: unknown; to: unknown }> {
  const changes: Record<string, { from: unknown; to: unknown }> = {};
  for (const [column, value] of Object.entries(after)) {
    const from = comparable(before[column]);
    const to = comparable(value);
    if (from !== to) changes[column] = { from, to };
  }
  return changes;
}
