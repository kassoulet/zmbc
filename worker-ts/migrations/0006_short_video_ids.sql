-- 0006_short_video_ids.sql (2026-10-09): add short_id for shareable /watch?v=... URLs
-- base62 encoded, ~8 chars, unique per video
-- SQLite doesn't support ADD COLUMN with UNIQUE, so add column then create unique index.

ALTER TABLE catalog ADD COLUMN short_id TEXT;
CREATE UNIQUE INDEX idx_catalog_short_id ON catalog(short_id);