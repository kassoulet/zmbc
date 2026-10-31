-- 0012_catalog_notes.sql (2026-10-23): per-production public notes.
--
-- `notes` is free-form text about the video, edited in catalog-admin and
-- shown on the watch page under the player. It is distinct from
-- `description` (the short catalog blurb) and may span several lines.
--
-- Rebuild `catalog_public` so the Worker catalog API carries it; everything
-- else is unchanged from 0010.
--
--   npx wrangler d1 migrations apply lowres-stream-metadata --remote

ALTER TABLE catalog_meta ADD COLUMN notes TEXT;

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
    m.notes,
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
