-- D1 schema for the zmbc catalog
-- The operator tooling (not part of this repo) keeps a local SQLite mirror
-- with the same schema.
-- Reference + local schema: worker-ts/migrations/0000_baseline.sql + every
-- later migration, in order (enforced by worker-ts migrations.test.ts). D1 is
-- only ever changed through `wrangler d1 migrations apply` — never run
-- this file against an existing database: CREATE TABLE IF NOT EXISTS never
-- adds a column. A schema change = a new migration + the same edit here.

-- Users table for authentication
CREATE TABLE IF NOT EXISTS users (
    user_id       TEXT PRIMARY KEY,
    email         TEXT UNIQUE NOT NULL,
    name          TEXT NOT NULL,
    password_hash TEXT NOT NULL,  -- PBKDF2-SHA256 hash
    admin         INTEGER NOT NULL DEFAULT 0,
    created_at    INTEGER NOT NULL,
    updated_at    INTEGER NOT NULL,
    token_version INTEGER NOT NULL DEFAULT 0  -- JWT `tv`; logout bumps it
);

-- Users are identified by their username: unique, case-insensitively.
-- user_id is an opaque `u` + 8 hex handle for keys and URLs.
CREATE UNIQUE INDEX IF NOT EXISTS idx_users_name ON users(name COLLATE NOCASE);

-- Processing state: one row per video, keyed by S3/R2 object key
CREATE TABLE IF NOT EXISTS catalog (
    object_key       TEXT PRIMARY KEY,
    status           TEXT NOT NULL DEFAULT 'unknown',
    size             INTEGER NOT NULL DEFAULT 0,
    etag             TEXT,
    last_modified    TEXT,
    first_seen       TEXT,
    removed_at       TEXT,
    local_path       TEXT,
    thumbgrid        TEXT,
    recompressed_from INTEGER,
    error            TEXT,
    frame_count      INTEGER,
    gop_count        INTEGER,
    meta_etag        TEXT,
    has_sidecar      INTEGER,
    updated_at       TEXT,
    created_at       INTEGER,  -- unix secs; written by upload-complete, sorted by admin list
    moderated        INTEGER NOT NULL DEFAULT 0,  -- 1 = server-verified (Worker validated)
    catalog_version  INTEGER NOT NULL DEFAULT 1,
    owner_id         TEXT REFERENCES users(user_id),  -- User who uploaded/owns this video
    hidden           INTEGER NOT NULL DEFAULT 0,  -- admin visibility ceiling: 1 = max unlisted, 2 = private; owners cannot change it
    short_id         TEXT,  -- base62 random ID for /watch?v=SHORT_ID URLs (migration 0006); unique via idx_catalog_short_id
    media_type       TEXT NOT NULL DEFAULT 'zmbc',  -- container/media kind: 'zmbc' (default), 'av1_mkv' (AV1 + Opus Matroska rendition; catalogued once it carries a thumbgrid)
    width            INTEGER,  -- video pixel width (migration 0011); NULL when unknown
    height           INTEGER,  -- video pixel height (migration 0011); NULL when unknown
    duration_ms      INTEGER,  -- video duration in milliseconds (migration 0011); NULL when unknown
    reencoding       TEXT,     -- operator re-encode state (migration 0014); NULL when none; not in catalog_public
    source_name       TEXT,  -- original upload file name (migration 0018); NULL when unknown
    source_video_codec TEXT,  -- source video codec (migration 0018); NULL when unknown
    source_audio_codec TEXT,  -- source audio codec (migration 0018); NULL when unknown
    source_size       INTEGER,  -- source file size in bytes (migration 0018); NULL when unknown
    source_bitrate_kbps INTEGER  -- source video bitrate in kbps (migration 0018); NULL when unknown
);

-- No index on media_type: it is a low-cardinality filter the public view
-- applies to a whole-table scan, never a lookup key, and an index on it makes
-- the planner abandon the `?id=` lookup's idx_catalog_meta_id (see
-- catalog.test.ts).

-- Manifest-facing metadata: one row per video, CASCADE-deleted with catalog row
CREATE TABLE IF NOT EXISTS catalog_meta (
    object_key         TEXT PRIMARY KEY REFERENCES catalog(object_key) ON DELETE CASCADE,
    id                 TEXT,
    title              TEXT,
    description        TEXT,
    tags               TEXT,
    group_name         TEXT,
    groups             TEXT,
    pouet_id           TEXT,
    platform           TEXT,
    platforms          TEXT,
    type               TEXT,
    release_date       TEXT,
    release_party      TEXT,
    compo              TEXT,
    ranked             TEXT,
    popularity         TEXT,
    featured           INTEGER,
    visibility         TEXT,
    uploader           TEXT,
    rank_status        TEXT,
    thumbnail_gop      INTEGER,
    thumbnail_keyframe INTEGER,
    thumbnail          TEXT,
    catalog_version    INTEGER,
    notes              TEXT
);

-- Indexes for common query patterns
CREATE INDEX IF NOT EXISTS idx_catalog_status ON catalog(status);
CREATE INDEX IF NOT EXISTS idx_catalog_last_modified ON catalog(last_modified);
CREATE INDEX IF NOT EXISTS idx_catalog_moderated ON catalog(moderated);
CREATE INDEX IF NOT EXISTS idx_catalog_owner ON catalog(owner_id);
CREATE INDEX IF NOT EXISTS idx_catalog_meta_pouet_id ON catalog_meta(pouet_id);
CREATE INDEX IF NOT EXISTS idx_catalog_meta_visibility ON catalog_meta(visibility);
CREATE INDEX IF NOT EXISTS idx_catalog_meta_featured ON catalog_meta(featured);
CREATE INDEX IF NOT EXISTS idx_catalog_meta_version ON catalog_meta(catalog_version);
CREATE INDEX IF NOT EXISTS idx_catalog_meta_id ON catalog_meta(id);  -- `?id=` lookup (migration 0005)
CREATE UNIQUE INDEX IF NOT EXISTS idx_catalog_short_id ON catalog(short_id);  -- `/watch?v=SHORT_ID` lookup (migration 0006)

-- Trigger to maintain catalog_version on catalog_meta changes
CREATE TRIGGER IF NOT EXISTS trg_catalog_meta_version
AFTER UPDATE ON catalog_meta
WHEN NEW.catalog_version IS NULL OR NEW.catalog_version <= OLD.catalog_version
BEGIN
    UPDATE catalog_meta SET catalog_version = COALESCE(OLD.catalog_version, 0) + 1
    WHERE object_key = NEW.object_key;
END;

-- Trigger to maintain catalog_version on catalog changes (status, moderated)
CREATE TRIGGER IF NOT EXISTS trg_catalog_version
AFTER UPDATE ON catalog
WHEN NEW.moderated = 1 AND (OLD.moderated = 0 OR OLD.moderated IS NULL)
BEGIN
    UPDATE catalog_meta SET catalog_version = COALESCE(catalog_version, 0) + 1
    WHERE object_key = NEW.object_key;
END;

-- Rate limits table: atomic upsert with RETURNING count
CREATE TABLE IF NOT EXISTS rate_limits (
    user_id      TEXT NOT NULL,
    action       TEXT NOT NULL,  -- 'upload', 'upload_daily', 'login:email', etc.
    window_start INTEGER NOT NULL,  -- unix timestamp of window start (hour/day)
    count        INTEGER NOT NULL DEFAULT 1,
    PRIMARY KEY (user_id, action, window_start)
);

-- Pending upload grants: one row per presign issued by
-- /api/presign-upload. upload-complete requires an unconsumed, unexpired
-- grant for the exact key before it will catalogue anything, so an upload
-- can only ever be finalised for a key the granter issued to that user.
CREATE TABLE IF NOT EXISTS pending_uploads (
    key        TEXT PRIMARY KEY,
    user_id    TEXT NOT NULL REFERENCES users(user_id),
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    consumed   INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_pending_uploads_expiry ON pending_uploads(expires_at);

-- Moderation tombstones: deleted keys are recorded here so
-- upload-complete can refuse to re-catalogue removed content.
CREATE TABLE IF NOT EXISTS moderation_tombstones (
    object_key TEXT PRIMARY KEY,
    created_at INTEGER NOT NULL
);

-- Daily operator report (worker-ts/src/report.ts, migration 0002): the
-- latest bucket sweep + digest, one row (id = 1).
CREATE TABLE IF NOT EXISTS operator_reports (
    id      INTEGER PRIMARY KEY,
    run_at  INTEGER NOT NULL,
    report  TEXT NOT NULL
);

-- Modification trail (migration 0013, worker-ts/src/audit.ts): one row per
-- upload, metadata edit, visibility change, delete, admin action, account
-- creation and catalog-poller operation. `detail` is JSON — per-field old → new
-- for an edit, the trashed keys for a delete, and so on. Pruned after 180
-- days (report.ts: pruneD1).
CREATE TABLE IF NOT EXISTS audit_log (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    created_at INTEGER NOT NULL,      -- unix seconds
    action     TEXT NOT NULL,         -- 'video.update', 'video.delete', …
    actor_id   TEXT,                  -- user_id of whoever did it (NULL: system)
    actor_name TEXT,                  -- display name, or the service name
    object_key TEXT,                  -- the video involved, when there is one
    subject_id TEXT,                  -- the account involved (admin actions)
    detail     TEXT                   -- JSON: what changed
);

CREATE INDEX IF NOT EXISTS idx_audit_log_created ON audit_log(created_at);
CREATE INDEX IF NOT EXISTS idx_audit_log_object ON audit_log(object_key);

-- Watch telemetry (migrations 0016/0017, worker-ts/src/watch.ts): one row per
-- playback the web player starts. `user_id` is the session account (NULL for
-- anonymous), `ip` the client address the Worker saw, `object_key` the video's
-- bucket key. `duration_secs` is the video's runtime, stamped by the Worker from
-- the catalog at insert time (the client sends no duration), so watch time is a
-- plain SUM. Raw addresses are personal data: rows are deleted after 180 days
-- (report.ts: pruneD1).
CREATE TABLE IF NOT EXISTS watch_events (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    created_at    INTEGER NOT NULL,  -- unix seconds
    object_key    TEXT NOT NULL,
    user_id       TEXT,              -- session account, NULL for anonymous
    ip            TEXT NOT NULL,     -- client address, 'unknown' if unavailable
    duration_secs INTEGER NOT NULL DEFAULT 0  -- runtime stamped from catalog
);

CREATE INDEX IF NOT EXISTS idx_watch_events_created ON watch_events(created_at);
CREATE INDEX IF NOT EXISTS idx_watch_events_object ON watch_events(object_key, created_at);
CREATE INDEX IF NOT EXISTS idx_watch_events_user ON watch_events(user_id, created_at);

-- View for the public catalog API (joins catalog + catalog_meta)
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

-- The same join with the visibility ceiling removed (migration 0015), for the
-- keyed lookup the uploader and admins get: `GET /api/catalog?key=` with a
-- session reads this view and adds `uploader = <caller> OR <caller is admin>`
-- to its WHERE clause. Anonymous requests never reach it. Keep the column list
-- identical to catalog_public's — the API maps rows by name.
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
