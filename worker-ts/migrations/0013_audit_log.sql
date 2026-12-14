-- 0013_audit_log.sql (2026-10-25): a trail of who changed what.
--
-- One row per modification the API performs: an upload, a metadata edit, a
-- visibility change, a delete, an admin action, an account creation, or an
-- operation an external catalog poller pushes through D1. `detail` is JSON —
-- per-field old → new for a metadata edit, the trashed keys for a delete,
-- the new role for a role change — so the table stays one shape for every
-- action without a column per kind of change.
--
-- Rows are pruned after 180 days (report.ts: pruneD1) — the trail is for
-- tracing recent changes, not an archive.
--
--   npx wrangler d1 migrations apply lowres-stream-metadata --remote

CREATE TABLE IF NOT EXISTS audit_log (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    created_at INTEGER NOT NULL,      -- unix seconds
    action     TEXT NOT NULL,         -- 'video.update', 'video.delete', …
    actor_id   TEXT,                  -- user_id of whoever did it (NULL: system)
    actor_name TEXT,                  -- display name, or the service name
    object_key TEXT,                  -- the video involved, when there is one
    subject_id TEXT,                  -- the account involved (admin actions)
    detail     TEXT                   -- JSON: what changed
);

CREATE INDEX IF NOT EXISTS idx_audit_log_created ON audit_log(created_at);
CREATE INDEX IF NOT EXISTS idx_audit_log_object ON audit_log(object_key);
