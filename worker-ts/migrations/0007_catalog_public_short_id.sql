-- 0007_catalog_public_short_id.sql (2026-10-10): update catalog_public view to expose short_id
-- The short_id column was added in migration 0006.
-- This migration updates the catalog_public view to expose c.short_id as short_id
-- while keeping m.id as id (the persistent id for ?id= lookups).
-- Preserves the CASE statement for hidden visibility from migration 0004.

-- Recreate catalog_public view to include c.short_id as short_id
DROP VIEW IF EXISTS catalog_public;

CREATE VIEW IF NOT EXISTS catalog_public AS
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
    c.short_id as short_id,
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
    -- hidden = 1 caps the effective visibility at unlisted.
    CASE WHEN c.hidden = 1 AND (m.visibility IS NULL OR m.visibility = 'public')
         THEN 'unlisted' ELSE m.visibility END AS visibility,
    m.uploader,
    m.thumbnail_gop,
    m.thumbnail_keyframe,
    m.thumbnail
FROM catalog c
LEFT JOIN catalog_meta m ON m.object_key = c.object_key
WHERE c.status IN ('done', 'validated', 'thumbnailed', 'processing')
  AND c.hidden < 2
  AND (m.visibility IS NULL OR m.visibility = 'public' OR m.visibility = 'unlisted');