CREATE TABLE sources (
    id TEXT PRIMARY KEY
);

CREATE TABLE scores (
    src TEXT,
    unit TEXT,
    k TEXT,
    label TEXT,
    weight NUMERIC,
    inclusive INTEGER,
    PRIMARY KEY (src, unit, k)
) WITHOUT ROWID;

CREATE TABLE pending (
    src TEXT,
    kind TEXT,
    body BLOB
);
CREATE INDEX by_source ON pending (src);

CREATE TABLE frames (
    src TEXT,
    sample TEXT,
    pos INTEGER,
    body BLOB,
    PRIMARY KEY (src, sample, pos)
) WITHOUT ROWID;

CREATE TABLE parents (
    src TEXT,
    child TEXT,
    parent TEXT,
    PRIMARY KEY (src, child)
) WITHOUT ROWID;

CREATE TABLE seen (
    src TEXT,
    sample TEXT,
    k TEXT,
    PRIMARY KEY (src, sample, k)
) WITHOUT ROWID;

CREATE TABLE dictionary (
    src TEXT,
    kind TEXT,
    k TEXT,
    body BLOB,
    PRIMARY KEY (src, kind, k)
) WITHOUT ROWID;

CREATE TABLE samples (
    src TEXT,
    unit TEXT,
    n INTEGER,
    PRIMARY KEY (src, unit)
) WITHOUT ROWID;
