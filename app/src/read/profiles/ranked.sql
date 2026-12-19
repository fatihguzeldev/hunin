CREATE TABLE ranked (
    weight INTEGER,
    k TEXT,
    PRIMARY KEY (weight DESC, k)
) WITHOUT ROWID;
