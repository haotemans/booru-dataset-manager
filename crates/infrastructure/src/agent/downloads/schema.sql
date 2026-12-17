CREATE TABLE IF NOT EXISTS agent_downloads(id INTEGER PRIMARY KEY REFERENCES ingest_jobs(id),request_id TEXT UNIQUE NOT NULL,fingerprint TEXT NOT NULL,state TEXT NOT NULL,expires INTEGER NOT NULL DEFAULT 0);
CREATE INDEX IF NOT EXISTS agent_downloads_by_state ON agent_downloads(state,id);
CREATE TABLE IF NOT EXISTS agent_refresh_subscriptions (
 id INTEGER PRIMARY KEY,
 request_id TEXT NOT NULL UNIQUE,
 first_download_id INTEGER NOT NULL,
 head_download_id INTEGER NOT NULL REFERENCES agent_downloads(id) ON DELETE CASCADE,
 collection_id INTEGER NOT NULL,
 source TEXT NOT NULL CHECK(source IN ('danbooru','safebooru','gelbooru')),
 binding TEXT NOT NULL CHECK(length(binding)=64),
 interval_seconds INTEGER NOT NULL CHECK(interval_seconds BETWEEN 1800 AND 2592000),
 next_due INTEGER NOT NULL,
 state TEXT NOT NULL CHECK(state IN ('active','paused','blocked','cancelled')),
 reason TEXT
);
CREATE INDEX IF NOT EXISTS agent_refresh_subscriptions_due
 ON agent_refresh_subscriptions(binding,state,next_due,id);
CREATE UNIQUE INDEX IF NOT EXISTS agent_refresh_subscriptions_head
 ON agent_refresh_subscriptions(binding,head_download_id) WHERE state!='cancelled';
