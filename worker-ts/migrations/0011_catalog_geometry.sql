-- 0011_catalog_geometry.sql (2026-10-21): pixel geometry + duration on
-- `catalog` for the admin video list.

-- The admin table shows file size but had no resolution/duration: the
-- upload-complete parser already reads width/height/duration from the file
-- (`.zmbc` header, Matroska Info/Tracks), it just never stored them. Keep
-- them on the catalog row so `/api/admin/videos` returns them without a
-- per-row range fetch.
--
-- All three are NULL for rows written before this migration (and for a file
-- whose geometry cannot be read); the admin UI renders a dash.
--
--   npx wrangler d1 migrations apply lowres-stream-metadata --remote
-- NOT re-runnable: SQLite has no ADD COLUMN IF NOT EXISTS. A database that
-- got it by hand must be recorded first via scripts/d1-migrations-bootstrap.sh.

ALTER TABLE catalog ADD COLUMN width INTEGER;
ALTER TABLE catalog ADD COLUMN height INTEGER;
ALTER TABLE catalog ADD COLUMN duration_ms INTEGER;
