-- 0015_catalog_owner_view.sql (2026-11-01): a second catalog view for the
-- uploader/admin keyed lookup.
--
-- `catalog_public` is the anonymous catalog: it drops `hidden >= 2` (the
-- private ceiling) and any row whose visibility is not public or unlisted.
-- That is right for browse, and it also means the studio's keyed prefill
-- (`GET /api/catalog?key=…`) cannot read back a video its own uploader just
-- made private — the form falls back to the `.meta.json` sidecar, or to a bare
-- title when there is none.
--
-- This view carries the same 36 columns from the same join with only the
-- status filter kept. It is NEVER served anonymously: catalog.ts reads it only
-- for a `?key=` request that carries a session, and adds
-- `uploader = <caller> OR <caller is an admin>` to the WHERE clause. Keep the
-- two views' column lists in lockstep — the API maps rows onto its entry shape
-- by name, not by position.
--
--   npx wrangler d1 migrations apply lowres-stream-metadata --remote

DROP VIEW IF EXISTS catalog_owner;

CREATE VIEW catalog_owner AS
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
-- `media_type` is deliberately not filtered: an owner may prefill a rendition
-- that is not catalogued yet. Only the status gate stays, so an in-flight or
-- failed row is not editable.
WHERE c.status IN ('done', 'validated', 'thumbnailed', 'processing');
