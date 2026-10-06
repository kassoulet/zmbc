-- Short user ids + unique usernames (2026-10-06).
--
-- Users are identified by their (case-insensitively) unique username; the
-- user_id is only an opaque handle for keys and URLs, now `u` + 8 hex
-- (worker-ts/src/login.ts generateUserId). Existing `user_<32 hex>` ids are
-- shortened to `u` + their first 8 hex digits, in every table that holds
-- one. Object keys already issued (`lowres-stream/u/user_…/…`) are not
-- moved; they stay valid paths.
--
-- Apply: npx wrangler d1 migrations apply lowres-stream-metadata --remote
-- Every outstanding JWT carries the old id as `sub`: users must log in again.

PRAGMA defer_foreign_keys = true;

UPDATE users SET user_id = 'u' || substr(user_id, 6, 8)
 WHERE user_id LIKE 'user\_%' ESCAPE '\';
UPDATE catalog SET owner_id = 'u' || substr(owner_id, 6, 8)
 WHERE owner_id LIKE 'user\_%' ESCAPE '\';
UPDATE pending_uploads SET user_id = 'u' || substr(user_id, 6, 8)
 WHERE user_id LIKE 'user\_%' ESCAPE '\';
UPDATE rate_limits SET user_id = 'u' || substr(user_id, 6, 8)
 WHERE user_id LIKE 'user\_%' ESCAPE '\';

CREATE UNIQUE INDEX IF NOT EXISTS idx_users_name ON users(name COLLATE NOCASE);
