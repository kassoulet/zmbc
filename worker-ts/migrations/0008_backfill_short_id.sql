-- 0008_backfill_short_id.sql (2026-10-10): add short_id column for existing catalog entries
-- This migration only adds the column and index.
-- Actual backfill is done via a separate one-time Worker script (see scripts/backfill_short_id.ts)
-- because D1 doesn't support complex UPDATE expressions needed for deterministic backfill.

-- Add short_id column (migration 0006 added it to baseline, but ensure it exists)
-- SQLite doesn't support ADD COLUMN with UNIQUE, so add column then create unique index.
-- The column was added in 0000_baseline, so we just ensure the index exists.

CREATE UNIQUE INDEX IF NOT EXISTS idx_catalog_short_id ON catalog(short_id);

-- Note: Run `npx wrangler d1 execute lowres-stream-metadata --remote --command="SELECT short_id FROM catalog WHERE short_id IS NULL"`
-- to verify backfill status, then run the backfill script: `npm run backfill:short-id`