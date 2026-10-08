-- P3 (2026-10-07): `GET /api/catalog?id=` resolves a
-- `#/watch?id=` link without loading the whole catalog. Without this index
-- the lookup scans the view (~1.8 rows read per catalog row); with it, 4.
--
-- Apply: npx wrangler d1 migrations apply lowres-stream-metadata --remote

CREATE INDEX IF NOT EXISTS idx_catalog_meta_id ON catalog_meta(id);
