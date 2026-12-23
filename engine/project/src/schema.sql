PRAGMA user_version=3;
CREATE TABLE identity(project TEXT PRIMARY KEY, quota INTEGER);
CREATE TABLE revisions(seq INTEGER PRIMARY KEY, token TEXT NOT NULL UNIQUE, created TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP);
CREATE TABLE receipts(key TEXT PRIMARY KEY, operation TEXT NOT NULL, fingerprint TEXT NOT NULL, receipt TEXT NOT NULL);
CREATE TABLE history(id TEXT NOT NULL, rev INTEGER NOT NULL REFERENCES revisions, body TEXT NOT NULL, PRIMARY KEY(id,rev));
CREATE INDEX revisions_by_time ON history(rev);
CREATE TABLE links(id TEXT NOT NULL, ref TEXT NOT NULL, rev INTEGER NOT NULL, PRIMARY KEY(id,ref,rev));
CREATE INDEX incoming ON links(ref);
CREATE TABLE observations(seq INTEGER PRIMARY KEY, recording TEXT NOT NULL, rev INTEGER NOT NULL, body TEXT NOT NULL);
CREATE INDEX observations_by_view ON observations(recording,rev,seq);
CREATE TABLE originals(id TEXT PRIMARY KEY, recording TEXT NOT NULL, rev INTEGER NOT NULL, metadata TEXT NOT NULL, bytes BLOB NOT NULL);
CREATE TABLE deliveries(recording TEXT NOT NULL, source TEXT NOT NULL, key TEXT NOT NULL, fingerprint TEXT NOT NULL,
 receipt TEXT NOT NULL, PRIMARY KEY(recording,source,key));
CREATE TABLE owners(id TEXT PRIMARY KEY, authority TEXT NOT NULL, started INTEGER NOT NULL DEFAULT 0);
CREATE TABLE controls(seq INTEGER PRIMARY KEY, owner TEXT NOT NULL, body TEXT NOT NULL);
CREATE TABLE monitor(id TEXT PRIMARY KEY, metrics TEXT NOT NULL);
