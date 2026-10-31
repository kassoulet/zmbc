-- 0014_catalog_reencoding.sql (2026-10-30): operator re-encode state on `catalog`.
--
-- Free-form status of an operator-driven re-encode of the row's video
-- ('pending' | 'running' | 'done' | 'error'), set by operator tooling through
-- the D1 REST API and shown on its status page. The Worker never reads or
-- writes it, and it is deliberately NOT part of `catalog_public`.
--
-- NULL = no re-encode in flight or recorded.
--
--   npx wrangler d1 migrations apply lowres-stream-metadata --remote
-- NOT re-runnable: SQLite has no ADD COLUMN IF NOT EXISTS.

ALTER TABLE catalog ADD COLUMN reencoding TEXT;
