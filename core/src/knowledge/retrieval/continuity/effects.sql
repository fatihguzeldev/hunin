SELECT revision, 'request', '', '', caller, id
FROM controls c
WHERE revision = (
    SELECT max(revision) FROM knowledge_controls
    WHERE caller = c.caller AND id = c.id AND revision <= ?2
)
AND json_extract(body, '$.action') != 'reconcile'
AND (
    json_extract(body, '$.state') IN ('accepted', 'dispatched', 'uncertain')
    OR json_extract(body, '$.result.cleanup_pending') = 1
)

UNION ALL

SELECT created_revision, 'run', '', '', '', id
FROM members m
WHERE NOT EXISTS (
    SELECT 1 FROM controls c
    WHERE json_extract(c.body, '$.run_id') = m.id
      AND json_extract(c.body, '$.action') IN ('launch', 'attach')
)
