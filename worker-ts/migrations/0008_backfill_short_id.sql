-- 0008_backfill_short_id.sql (2026-10-10): backfill short_id for existing catalog entries
-- Generates a short_id for every row that doesn't have one.
-- Uses a simple deterministic scheme based on object_key (no crypto in SQLite).
-- For production, a one-time script with crypto.randomValues is preferred;
-- this migration provides a deterministic fallback.

-- Simple deterministic short_id: use first 8 chars of a hash of object_key
-- We compute a simple FNV-1a-like hash of the object_key string.
-- SQLite doesn't support complex expressions in UPDATE, so we do it in two steps.

-- Step 1: Create a temporary table with the computed short_ids
CREATE TEMP TABLE temp_short_ids AS
SELECT
    object_key,
    LOWER(SUBSTR(PRINTF('%08X',
        -- Simple FNV-1a hash of object_key
        0x811C9DC5 + -- FNV offset basis
        (SELECT SUM(
            (CAST(UNICODE(SUBSTR(object_key, n, 1)) AS INTEGER) * 0x100000001) % 0x100000000
        ) FROM (
            SELECT 1 AS n UNION ALL SELECT 2 UNION ALL SELECT 3 UNION ALL SELECT 4
            UNION ALL SELECT 5 UNION ALL SELECT 6 UNION ALL SELECT 7 UNION ALL SELECT 8
            UNION ALL SELECT 9 UNION ALL SELECT 10 UNION ALL SELECT 11 UNION ALL SELECT 12
            UNION ALL SELECT 13 UNION ALL SELECT 14 UNION ALL SELECT 15 UNION ALL SELECT 16
            UNION ALL SELECT 17 UNION ALL SELECT 18 UNION ALL SELECT 18 UNION ALL SELECT 20
        ) WHERE n <= LENGTH(object_key))
    ), 1, 8)) AS short_id
FROM catalog
WHERE short_id IS NULL OR short_id = '';

-- Step 2: Update catalog from the temp table
UPDATE catalog
SET short_id = (SELECT short_id FROM temp_short_ids WHERE temp_short_ids.object_key = catalog.object_key)
WHERE short_id IS NULL OR short_id = '';

-- Cleanup
DROP TABLE temp_short_ids;

-- Ensure unique index exists
CREATE UNIQUE INDEX IF NOT EXISTS idx_catalog_short_id ON catalog(short_id);