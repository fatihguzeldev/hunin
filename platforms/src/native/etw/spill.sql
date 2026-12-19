PRAGMA journal_mode = OFF;
PRAGMA synchronous = OFF;
PRAGMA cache_size = -8192;
PRAGMA mmap_size = 0;

CREATE TABLE samples (
    qpc INTEGER,
    tid INTEGER,
    data BLOB
);

CREATE TABLE keys (
    qpc INTEGER,
    tid INTEGER,
    n INTEGER DEFAULT 0,
    w INTEGER DEFAULT 0,
    first BLOB,
    second BLOB,
    PRIMARY KEY (qpc, tid)
) WITHOUT ROWID;

BEGIN;
