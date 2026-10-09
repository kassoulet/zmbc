-- 0006_short_video_ids.sql (2026-10-09): add short_id for shareable /watch?v=... URLs
-- base62 encoded, ~8 chars, unique per video

ALTER TABLE catalog ADD COLUMN short_id TEXT UNIQUE;

CREATE INDEX IF NOT EXISTS idx_catalog_short_id ON catalog(short_id);