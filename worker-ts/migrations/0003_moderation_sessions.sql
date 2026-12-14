-- Moderation switch, session revocation and catalog-version index (2026-10-06).
--
-- 1. `catalog.hidden` is the ADMIN moderation switch. The public view
--      honours it and owners cannot touch it, so an owner flipping their
--      own `visibility` back can no longer undo a moderation decision.
-- 2. `users.token_version` is stamped into every JWT (`tv`) and checked
--      on each authenticated request; logout bumps it, revoking every
--      session of that user.
-- 3. Index for the per-request MAX(catalog_version).
--
-- Apply: npx wrangler d1 migrations apply lowres-stream-metadata --remote
-- NOT re-runnable (SQLite has no ADD COLUMN IF NOT EXISTS): a database that
-- got it by hand must be recorded first — scripts/d1-migrations-bootstrap.sh.

ALTER TABLE catalog ADD COLUMN hidden INTEGER NOT NULL DEFAULT 0;
ALTER TABLE users ADD COLUMN token_version INTEGER NOT NULL DEFAULT 0;
CREATE INDEX IF NOT EXISTS idx_catalog_meta_version ON catalog_meta(catalog_version);

DROP VIEW IF EXISTS catalog_public;
CREATE VIEW catalog_public AS
SELECT
    c.object_key,
    c.status,
    c.size,
    c.etag,
    c.last_modified,
    c.first_seen,
    c.removed_at,
    c.frame_count,
    c.gop_count,
    c.moderated,
    c.catalog_version as catalog_version,
    m.id,
    m.title,
    m.description,
    m.tags,
    m.group_name,
    m.groups,
    m.pouet_id,
    m.platform,
    m.platforms,
    m.type,
    m.release_date,
    m.release_party,
    m.compo,
    m.ranked,
    m.rank_status,
    m.popularity,
    m.featured,
    m.visibility,
    m.uploader,
    m.thumbnail_gop,
    m.thumbnail_keyframe,
    m.thumbnail
FROM catalog c
LEFT JOIN catalog_meta m ON m.object_key = c.object_key
WHERE c.status IN ('done', 'validated', 'thumbnailed', 'processing')
  AND c.hidden = 0
  AND (m.visibility IS NULL OR m.visibility = 'public' OR m.visibility = 'unlisted');
