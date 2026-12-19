CREATE TABLE ranks (
    f BLOB,
    i BLOB,
    seq INTEGER,
    v TEXT,
    PRIMARY KEY (f, i, seq)
) WITHOUT ROWID;
