CREATE TABLE IF NOT EXISTS requests (
    scope TEXT,
    id TEXT,
    kind TEXT,
    digest TEXT,
    group_id TEXT,
    answer TEXT,
    PRIMARY KEY (scope, id)
) STRICT;

CREATE TABLE IF NOT EXISTS objects (
    scope TEXT,
    kind TEXT,
    id TEXT,
    body TEXT NOT NULL,
    PRIMARY KEY (scope, kind, id)
) STRICT;

CREATE UNIQUE INDEX IF NOT EXISTS workspace_name ON objects(scope, json_extract(body,'$.name'))
WHERE kind='workspace';
