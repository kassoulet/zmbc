-- 0017_watch_duration.sql (2026-11-02): watch time, counted server-side.
--
-- `duration_secs` is stamped by the Worker from the catalogued video's runtime
-- when the watch is recorded — the client reports no duration and sends no
-- second request. One row therefore contributes the runtime of the video it
-- started; a video with no catalog row (a direct URL) contributes 0.
--
--   npx wrangler d1 migrations apply lowres-stream-metadata --remote

ALTER TABLE watch_events ADD COLUMN duration_secs INTEGER NOT NULL DEFAULT 0;
