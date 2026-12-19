PRAGMA application_id = 1111772465;
PRAGMA user_version = 1;
CREATE TABLE sync (id INTEGER PRIMARY KEY CHECK(id=1), rev INTEGER NOT NULL, active INTEGER NOT NULL, watermark INTEGER NOT NULL, stream INTEGER NOT NULL, before_id INTEGER NOT NULL, cutoff INTEGER NOT NULL, mode INTEGER NOT NULL, staged INTEGER NOT NULL);
-- stream 3 = idle. before=2147483648 exceeds every upstream PostgreSQL integer ID.
INSERT INTO sync VALUES (1,0,0,0,3,2147483648,0,0,0);
CREATE TABLE entries (
 slot INTEGER NOT NULL, stream INTEGER NOT NULL, remote_id INTEGER NOT NULL,
 name TEXT NOT NULL, target TEXT, category INTEGER, posts INTEGER, status TEXT,
 deprecated INTEGER, modified TEXT NOT NULL,
 PRIMARY KEY(slot,stream,remote_id)
) WITHOUT ROWID;
CREATE UNIQUE INDEX tag_name ON entries(slot,name) WHERE stream=0;
CREATE UNIQUE INDEX alias_name ON entries(slot,name) WHERE stream=1 AND status='active';
CREATE INDEX edge_lookup ON entries(slot,stream,name,status);
