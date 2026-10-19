-- 0010_catalog_public_media_type.sql (2026-10-19): let the public view carry
-- catalogued AV1 `.mkv` renditions.

-- 0009 added `media_type` but pinned `catalog_public` to `media_type = 'zmbc'`,
-- so a written `av1_mkv` row could never surface. The upload page now captures
-- a rendition's thumbgrid during its browser encode and the Worker catalogs the
-- `.mkv` when that grid is staged; a `.mkv` with no grid is still left out
-- (no row is written for it in the first place).
--
-- Rebuild the view so both media types are public. Everything else is unchanged
-- from 0009; this is the shape `migrations.test.ts` checks against
-- docs/schema.sql on a fresh database.
--
--   npx wrangler d1 migrations apply lowres-stream-metadata --remote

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
    c.media_type,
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
  -- `.zmbc` and catalogued AV1 renditions (a `.mkv` with a thumbgrid) are the
  -- public media; a stored-but-uncatalogued `.mkv` never reaches the view.
  AND c.media_type IN ('zmbc', 'av1_mkv')
  AND (m.visibility IS NULL OR m.visibility = 'public' OR m.visibility = 'unlisted');
