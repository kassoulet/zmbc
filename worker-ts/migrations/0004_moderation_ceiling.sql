-- Moderation ceiling (2026-10-07).
--
-- `catalog.hidden` becomes the admin's visibility CEILING instead of a
-- private-only flag (an admin "unlisted" used to reset it to 0, letting the
-- owner re-publish): 0 = no moderation, 1 = at most unlisted (an owner's
-- 'public' is served as 'unlisted' — reachable by exact key, never listed),
-- 2 = private (never served). Only the admin visibility endpoint writes it.
-- Without this migration a hidden = 1 row is simply not served (fail closed).
--
-- Apply: npx wrangler d1 migrations apply lowres-stream-metadata --remote
-- NOT re-runnable: the UPDATE below would turn every admin "unlisted"
-- ceiling into private. A database that got it by hand must be recorded
-- first — scripts/d1-migrations-bootstrap.sh.

-- Rows hidden under the old meaning (hidden = 1 was "admin set private")
-- keep that meaning: move them to 2 before 1 starts meaning "unlisted".
UPDATE catalog SET hidden = 2 WHERE hidden = 1;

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
