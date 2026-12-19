PRAGMA journal_mode = OFF;
PRAGMA temp_store = MEMORY;
PRAGMA cache_size = -4096;

CREATE TABLE entries (
    id INTEGER PRIMARY KEY,
    value BLOB NOT NULL
);

BEGIN;
