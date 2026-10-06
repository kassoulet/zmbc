-- Daily operator report (worker-ts/src/report.ts): the latest bucket sweep +
-- digest, one row (id = 1), read by GET /api/admin/report.
-- Apply: npx wrangler d1 migrations apply lowres-stream-metadata --remote
CREATE TABLE IF NOT EXISTS operator_reports (
    id      INTEGER PRIMARY KEY,
    run_at  INTEGER NOT NULL,  -- unix secs; the next run's digest starts here
    report  TEXT NOT NULL      -- JSON (report.ts Report)
);
