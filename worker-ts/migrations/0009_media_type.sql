-- 0009_media_type.sql (2026-10-16): explicit media type on `catalog` + `catalog_public`.

-- The catalog has always been implicitly `.zmbc`-only, which is why an accepted
-- AV1 `.mkv` rendition cannot be catalogued today without also making it a card
-- the player cannot play. Before phase B ships playback, the catalog needs an
-- explicit media type so the public view can keep uncatalogued-by-design content
-- out of browse by rule, not by accident.
--
-- `media_type` is the durable counterpart of the upload-complete response's
-- `catalogued` / `container` fields: `zmbc` for a `.zmbc`, `av1_mkv` for a
-- validated AV1 + Opus Matroska rendition. Today only `zmbc` is ever written as
-- a catalog row; `av1_mkv` is reserved for when playback ships.
--
-- Apply BEFORE the matching Worker deploy and before a catalog poller/admin run
-- against prod: both sides read `catalog.media_type` (the Worker writes it on
-- upload-complete, the operator tooling selects it), so a lagging database
-- breaks their SQL rather than quietly doing the wrong thing.
--   npx wrangler d1 migrations apply lowres-stream-metadata --remote
-- NOT re-runnable: SQLite has no ADD COLUMN IF NOT EXISTS. A database that got
-- it by hand must be recorded first via scripts/d1-migrations-bootstrap.sh
-- (the same treatment 0003/0004 document for their own non-idempotent DDL).

-- Add the column. The runner applies each file exactly once per database.
ALTER TABLE catalog ADD COLUMN media_type TEXT NOT NULL DEFAULT 'zmbc';

-- Deliberately NO index on media_type: it is a low-cardinality filter the
-- public view applies over a full scan, never a lookup key, and an index here
-- makes SQLite abandon idx_catalog_meta_id for the `?id=` single-video lookup
-- (worker-ts/src/__tests__/catalog.test.ts asserts that plan).

-- The public catalog view is rebuilt here so the media_type column is part of
-- the shape `migrations.test.ts` asserts against (fresh DB = baseline + all
-- migrations == docs/schema.sql).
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
  AND c.media_type = 'zmbc'
  AND (m.visibility IS NULL OR m.visibility = 'public' OR m.visibility = 'unlisted');
