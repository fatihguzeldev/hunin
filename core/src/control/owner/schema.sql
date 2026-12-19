CREATE INDEX control_requests_by_run ON control_requests (run_id, action);

CREATE TABLE control_owners (
    caller TEXT NOT NULL,
    id TEXT NOT NULL,
    slot INTEGER NOT NULL CHECK (slot >= 0),
    scratch TEXT,
    PRIMARY KEY (caller, id),
    FOREIGN KEY (caller, id) REFERENCES control_requests(caller, id)
) STRICT;
CREATE INDEX control_owner_slot ON control_owners (slot);

CREATE TABLE owned_sources (
    run TEXT NOT NULL,
    source TEXT NOT NULL,
    caller TEXT NOT NULL,
    request TEXT NOT NULL,
    PRIMARY KEY (run, source),
    FOREIGN KEY (run, source) REFERENCES sources(run, id),
    FOREIGN KEY (caller, request) REFERENCES control_owners(caller, id) ON DELETE CASCADE
) STRICT;
CREATE INDEX owned_source_request ON owned_sources (caller, request);
