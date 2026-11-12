-- 0018_catalog_source.sql (2026-11-09): provenance of the original capture.
--
-- The upload page reports what the rendition was made from — file name, the
-- source codecs, its byte size and bitrate. Client-reported and untrusted: it
-- is stored for the admin view and auditing, never used as identity or as a
-- catalog field. A missing name or video codec leaves all five NULL.
--
--   npx wrangler d1 migrations apply lowres-stream-metadata --remote

ALTER TABLE catalog ADD COLUMN source_name TEXT;
ALTER TABLE catalog ADD COLUMN source_video_codec TEXT;
ALTER TABLE catalog ADD COLUMN source_audio_codec TEXT;
ALTER TABLE catalog ADD COLUMN source_size INTEGER;
ALTER TABLE catalog ADD COLUMN source_bitrate_kbps INTEGER;
