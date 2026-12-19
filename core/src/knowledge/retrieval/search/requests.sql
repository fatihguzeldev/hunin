SELECT
    revision, caller, id,
    json_extract(body, '$.state'),
    json_extract(body, '$.run_id'),
    json_extract(body, '$.action')
FROM knowledge_controls c
WHERE revision <= ?1 AND (-revision, caller, id) > (?2, ?3, ?4)
  AND revision = (
      SELECT max(revision) FROM knowledge_controls x
      WHERE x.caller = c.caller AND x.id = c.id AND revision <= ?1
  )
ORDER BY revision DESC, caller, id
LIMIT ?5;
