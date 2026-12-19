CREATE TABLE ordered (
    cost,
    tie TEXT,
    id TEXT,
    body BLOB,
    PRIMARY KEY (cost DESC, tie, id)
) WITHOUT ROWID;
