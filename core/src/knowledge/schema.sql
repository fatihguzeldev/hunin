CREATE TABLE knowledge_meta (
    migration INTEGER NOT NULL
) STRICT;

CREATE TABLE knowledge_entries (
    id TEXT PRIMARY KEY,
    revision INTEGER NOT NULL,
    slot INTEGER NOT NULL,
    kind TEXT NOT NULL,
    home TEXT REFERENCES investigations(id),
    root TEXT NOT NULL,
    body TEXT NOT NULL,
    UNIQUE (revision, slot)
) STRICT;
CREATE INDEX knowledge_home ON knowledge_entries (home, revision);
CREATE INDEX knowledge_root ON knowledge_entries (root, revision);

CREATE TABLE knowledge_edges (
    entry TEXT NOT NULL REFERENCES knowledge_entries(id),
    ordinal INTEGER NOT NULL,
    role TEXT NOT NULL,
    kind TEXT NOT NULL,
    run TEXT NOT NULL,
    source TEXT NOT NULL,
    id TEXT NOT NULL,
    view INTEGER NOT NULL,
    PRIMARY KEY (entry, ordinal)
) STRICT;
CREATE INDEX knowledge_reverse ON knowledge_edges (kind, id, role, entry);

CREATE TABLE knowledge_heads (
    key TEXT NOT NULL,
    revision INTEGER NOT NULL,
    entry TEXT UNIQUE NOT NULL REFERENCES knowledge_entries(id),
    PRIMARY KEY (key, revision)
) STRICT;

CREATE TABLE knowledge_receipts (
    id TEXT PRIMARY KEY,
    revision INTEGER NOT NULL UNIQUE,
    body TEXT NOT NULL,
    digest BLOB NOT NULL,
    normalization INTEGER NOT NULL DEFAULT 1
) STRICT;

CREATE TABLE knowledge_controls (
    caller TEXT NOT NULL,
    id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    body TEXT NOT NULL,
    PRIMARY KEY (caller, id, revision)
) STRICT;
CREATE INDEX knowledge_launch ON knowledge_controls (json_extract(body, '$.run_id'), revision);

CREATE TABLE changed_requests (
    caller TEXT NOT NULL,
    id TEXT NOT NULL,
    PRIMARY KEY (caller, id)
) STRICT;

CREATE TRIGGER request_insert AFTER INSERT ON control_requests
BEGIN
    INSERT OR IGNORE INTO changed_requests VALUES (new.caller, new.id);
END;

CREATE TRIGGER request_update AFTER UPDATE ON control_requests
BEGIN
    INSERT OR IGNORE INTO changed_requests VALUES (new.caller, new.id);
END;
