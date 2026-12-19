BEGIN;

WITH RECURSIVE ids(n) AS (
    SELECT 1
    UNION ALL
    SELECT n + 1 FROM ids WHERE n < 1000000
),
data AS (
    SELECT n, json_object(
        'id', 'other-' || n,
        'schema', 'counter',
        'schema_version', 1,
        'subject', 'background',
        'payload', json_object('count', n)
    ) body
    FROM ids
)
INSERT INTO records (
    run, source, id, schema_name, schema_version, subject, body, body_bytes, revision
)
SELECT
    'run', 'source', 'other-' || n, 'counter', 1, 'background', body, length(body),
    (SELECT revision FROM project_info) + 1 + (n - 1) / 256
FROM data;

UPDATE project_info SET revision = revision + 3907;
COMMIT;
