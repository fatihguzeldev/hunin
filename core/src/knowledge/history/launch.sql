SELECT body
FROM knowledge_controls c
WHERE json_extract(body, '$.run_id') = ?1 AND revision <= ?2
  AND json_extract(body, '$.action') = 'launch'
  AND revision = (
      SELECT max(revision) FROM knowledge_controls
      WHERE caller = c.caller AND id = c.id AND revision <= ?2
  )
LIMIT 2;
