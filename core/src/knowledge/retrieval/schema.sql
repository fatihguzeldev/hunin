CREATE TABLE IF NOT EXISTS search_state (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    generation INTEGER NOT NULL,
    cutoff INTEGER NOT NULL,
    building INTEGER NOT NULL,
    floor INTEGER NOT NULL,
    ceiling INTEGER NOT NULL,
    part INTEGER NOT NULL,
    rev INTEGER NOT NULL,
    position INTEGER NOT NULL,
    skip INTEGER NOT NULL
) STRICT;

INSERT OR IGNORE INTO search_state VALUES (1, 0, 0, 0, 0, 0, 0, 0, 0, 0);

CREATE TABLE IF NOT EXISTS search_postings (
    generation INTEGER NOT NULL,
    tag TEXT NOT NULL,
    key TEXT NOT NULL,
    revision INTEGER NOT NULL,
    kind TEXT NOT NULL,
    run TEXT NOT NULL,
    source TEXT NOT NULL,
    id TEXT NOT NULL,
    PRIMARY KEY (generation, tag, key, revision DESC, kind, run, source, id)
) WITHOUT ROWID, STRICT;
CREATE INDEX IF NOT EXISTS search_reverse ON search_postings (generation, kind, run, source, id, revision);
CREATE INDEX IF NOT EXISTS search_records ON records (revision);
CREATE INDEX IF NOT EXISTS search_run_records ON records (run, revision DESC, source, id);
CREATE INDEX IF NOT EXISTS search_contexts ON contexts (revision);
CREATE INDEX IF NOT EXISTS search_runs ON runs (created_revision);
CREATE INDEX IF NOT EXISTS search_run_names ON runs (created_revision DESC, id);
CREATE INDEX IF NOT EXISTS search_inquiries ON investigations (created_revision DESC, id);
CREATE INDEX IF NOT EXISTS search_entries ON knowledge_entries (revision);
CREATE INDEX IF NOT EXISTS search_associations ON knowledge_entries (revision) WHERE kind = 'association';
CREATE INDEX IF NOT EXISTS search_entry_names ON knowledge_entries (revision DESC, id);
CREATE INDEX IF NOT EXISTS search_launches ON control_requests (created_revision);
CREATE INDEX IF NOT EXISTS search_source_declarations_v2 ON sources (created_revision);
CREATE INDEX IF NOT EXISTS search_source_changes ON sources (cutoff);
CREATE INDEX IF NOT EXISTS search_deliveries ON source_events (revision);
CREATE INDEX IF NOT EXISTS search_relations ON relationships (revision);
CREATE INDEX IF NOT EXISTS search_edges ON knowledge_edges (kind, run, source, id, entry);
