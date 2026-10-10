-- 0008_backfill_short_id.sql (2026-10-10): backfill short_id for existing catalog entries
-- Generates a short_id for every row that doesn't have one.
-- Uses a simple deterministic scheme: base62-ish encoding of a simple hash of object_key.
-- For production, a one-time script with crypto.randomValues is preferred.

-- Simple approach: use a deterministic pseudo-hash of object_key
-- We'll use a simple approach: take the object_key, remove non-alphanumeric,
-- and create an 8-char ID from a simple checksum.

-- Step 1: Create temp table with simple short_ids
-- Use a simple hash: sum of character codes, formatted as 8-char base62-ish
CREATE TEMP TABLE temp_short_ids AS
SELECT
    object_key,
    -- Simple checksum: sum of char codes, convert to 8-char hex
    LOWER(SUBSTR(PRINTF('%08X',
        (SELECT SUM(CAST(UNICODE(SUBSTR(object_key, n, 1)) AS INTEGER))
         FROM (
             SELECT 1 AS n UNION ALL SELECT 2 UNION ALL SELECT 3 UNION ALL SELECT 4
             UNION ALL SELECT 5 UNION ALL SELECT 6 UNION ALL SELECT 7 UNION ALL SELECT 8
             UNION ALL SELECT 9 UNION ALL SELECT 10 UNION ALL SELECT 11 UNION ALL SELECT 12
             UNION ALL SELECT 13 UNION ALL SELECT 14 UNION ALL SELECT 15 UNION ALL SELECT 16
             UNION ALL SELECT 17 UNION ALL SELECT 18 UNION ALL SELECT 19 UNION ALL SELECT 20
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