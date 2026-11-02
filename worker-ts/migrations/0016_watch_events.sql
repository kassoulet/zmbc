-- 0016_watch_events.sql (2026-11-02): who watched what, and when.
--
-- One row per playback the web player starts. `user_id` is set when the
-- request carried a session; `ip` is the client address the Worker saw
-- (CF-Connecting-IP), which is the only identity an anonymous viewer has.
-- `object_key` is the video's bucket key, so a row joins `catalog` without
-- naming the same video twice; a direct media URL that is not catalogued
-- still leaves a row.
--
-- Raw addresses are personal data: rows are deleted after 180 days
-- (report.ts: pruneD1), like the audit trail. Nothing here is public —
-- only GET /api/admin/watch (admin) and the totals in /api/admin/stats.
--
--   npx wrangler d1 migrations apply lowres-stream-metadata --remote

CREATE TABLE IF NOT EXISTS watch_events (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    created_at INTEGER NOT NULL,  -- unix seconds
    object_key TEXT NOT NULL,
    user_id    TEXT,              -- session account, NULL for anonymous
    ip         TEXT NOT NULL      -- client address, 'unknown' if unavailable
);

CREATE INDEX IF NOT EXISTS idx_watch_events_created ON watch_events(created_at);
CREATE INDEX IF NOT EXISTS idx_watch_events_object ON watch_events(object_key, created_at);
CREATE INDEX IF NOT EXISTS idx_watch_events_user ON watch_events(user_id, created_at);
