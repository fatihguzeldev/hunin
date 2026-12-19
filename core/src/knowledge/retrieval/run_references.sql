SELECT json_object(
    'investigation', investigation,
    'capability', json_extract(conditions, '$.capability'),
    'knowledge', json_extract(conditions, '$.knowledge')
)
FROM runs
WHERE id = ?1 AND created_revision <= ?2

UNION ALL

SELECT json_extract(body, '$.arguments.measurement')
FROM knowledge_controls c
WHERE json_extract(body, '$.run_id') = ?1 AND revision <= ?2
  AND json_type(body, '$.arguments.measurement') = 'object'
  AND revision = (
      SELECT max(revision) FROM knowledge_controls
      WHERE caller = c.caller AND id = c.id AND revision <= ?2
  );
