CREATE TABLE IF NOT EXISTS project_info (
    project_id TEXT PRIMARY KEY,
    revision INTEGER NOT NULL CHECK (revision >= 0),
    metadata TEXT NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS investigations (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    metadata TEXT NOT NULL,
    created_revision INTEGER NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS runs (
    id TEXT PRIMARY KEY,
    investigation TEXT NOT NULL REFERENCES investigations(id),
    conditions TEXT NOT NULL,
    created_revision INTEGER NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS control_scopes (
    run_id TEXT PRIMARY KEY REFERENCES runs(id),
    generation INTEGER NOT NULL,
    terminal TEXT
) STRICT;

CREATE TABLE IF NOT EXISTS control_requests (
    caller TEXT NOT NULL,
    id TEXT NOT NULL,
    run_id TEXT NOT NULL REFERENCES runs(id),
    action TEXT NOT NULL,
    arguments TEXT NOT NULL,
    generation INTEGER NOT NULL,
    state TEXT NOT NULL,
    result TEXT,
    PRIMARY KEY (caller, id)
) STRICT;

CREATE TABLE IF NOT EXISTS targets (
    run TEXT NOT NULL REFERENCES runs(id),
    id TEXT NOT NULL,
    identity TEXT NOT NULL,
    owned INTEGER NOT NULL CHECK (owned IN (0, 1)),
    created_revision INTEGER NOT NULL,
    PRIMARY KEY (run, id)
) STRICT;

CREATE TABLE IF NOT EXISTS sources (
    run TEXT NOT NULL REFERENCES runs(id),
    id TEXT NOT NULL,
    definition TEXT NOT NULL,
    closed INTEGER NOT NULL DEFAULT 0 CHECK (closed IN (0, 1)),
    outcome TEXT,
    cutoff INTEGER,
    created_revision INTEGER NOT NULL,
    PRIMARY KEY (run, id)
) STRICT;

CREATE TABLE IF NOT EXISTS source_schemas (
    run TEXT NOT NULL,
    source TEXT NOT NULL,
    name TEXT NOT NULL,
    version INTEGER NOT NULL,
    body TEXT NOT NULL,
    PRIMARY KEY (run, source, name, version),
    FOREIGN KEY (run, source) REFERENCES sources(run, id)
) STRICT;

CREATE TABLE IF NOT EXISTS source_events (
    seq INTEGER PRIMARY KEY,
    run TEXT NOT NULL,
    source TEXT NOT NULL,
    kind TEXT NOT NULL,
    id TEXT NOT NULL,
    body TEXT NOT NULL,
    revision INTEGER NOT NULL,
    UNIQUE (run, source, kind, id),
    FOREIGN KEY (run, source) REFERENCES sources(run, id)
) STRICT;
CREATE INDEX IF NOT EXISTS events_scope ON source_events (run, source, kind, revision, seq);

CREATE TABLE IF NOT EXISTS delivery_batches (
    run TEXT NOT NULL,
    source TEXT NOT NULL,
    id TEXT NOT NULL,
    digest BLOB NOT NULL,
    record_count INTEGER NOT NULL,
    revision INTEGER NOT NULL,
    PRIMARY KEY (run, source, id),
    FOREIGN KEY (run, source) REFERENCES sources(run, id)
) STRICT;

CREATE TABLE IF NOT EXISTS records (
    seq INTEGER PRIMARY KEY,
    run TEXT NOT NULL,
    source TEXT NOT NULL,
    id TEXT NOT NULL,
    schema_name TEXT NOT NULL,
    schema_version INTEGER NOT NULL,
    subject TEXT NOT NULL,
    clock TEXT,
    start INTEGER,
    end INTEGER,
    uncertainty TEXT,
    function TEXT,
    location TEXT,
    operation TEXT,
    body TEXT NOT NULL,
    body_bytes INTEGER NOT NULL,
    revision INTEGER NOT NULL,
    UNIQUE (run, source, id),
    FOREIGN KEY (run, source) REFERENCES sources(run, id)
) STRICT;
CREATE INDEX IF NOT EXISTS records_run ON records (run, seq);
CREATE INDEX IF NOT EXISTS records_source ON records (run, source, seq);
CREATE INDEX IF NOT EXISTS records_function ON records (run, function, seq);
CREATE INDEX IF NOT EXISTS records_operation ON records (run, operation, seq);
CREATE INDEX IF NOT EXISTS records_location ON records (run, location, seq);
CREATE INDEX IF NOT EXISTS records_time ON records (run, clock, start, seq);

CREATE TABLE IF NOT EXISTS record_fields (
    record INTEGER NOT NULL REFERENCES records(seq),
    name TEXT NOT NULL,
    value TEXT NOT NULL,
    PRIMARY KEY (record, name)
) STRICT;
CREATE INDEX IF NOT EXISTS field_lookup ON record_fields (name, value, record);

CREATE TABLE IF NOT EXISTS contexts (
    seq INTEGER PRIMARY KEY,
    run TEXT NOT NULL REFERENCES runs(id),
    id TEXT NOT NULL,
    subject TEXT NOT NULL,
    origin TEXT NOT NULL,
    body TEXT NOT NULL,
    corrects TEXT,
    revision INTEGER NOT NULL,
    UNIQUE (run, id)
) STRICT;
CREATE INDEX IF NOT EXISTS context_corrections ON contexts (run, corrects, revision);

CREATE TABLE IF NOT EXISTS relationships (
    seq INTEGER PRIMARY KEY,
    run TEXT NOT NULL REFERENCES runs(id),
    id TEXT NOT NULL,
    from_run TEXT NOT NULL,
    from_source TEXT NOT NULL,
    from_id TEXT NOT NULL,
    to_run TEXT NOT NULL,
    to_source TEXT NOT NULL,
    to_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    origin TEXT NOT NULL,
    body TEXT NOT NULL,
    corrects TEXT,
    revision INTEGER NOT NULL,
    UNIQUE (run, id)
) STRICT;
CREATE INDEX IF NOT EXISTS relations_forward ON relationships (from_run, from_source, from_id, revision, seq);
CREATE INDEX IF NOT EXISTS relations_reverse ON relationships (to_run, to_source, to_id, revision, seq);
CREATE INDEX IF NOT EXISTS relation_corrections ON relationships (run, corrects, revision);
