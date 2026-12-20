SELECT json_object(
    'ref', json_object('kind', 'request', 'id', c.id, 'caller', c.caller, 'view', ?2),
    'revision', c.revision,
    'state', json_extract(c.body, '$.state'),
    'action', json_extract(c.body, '$.action'),
    'cleanup', json_extract(c.body, '$.result.cleanup'),
    'cleanup_pending', json(CASE json_type(c.body, '$.result.cleanup_pending')
        WHEN 'true' THEN 'true'
        WHEN 'false' THEN 'false'
    END),
    'measurement', json_extract(c.body, '$.arguments.measurement.definition'),
    'selectors', json_extract(c.body, '$.arguments.selectors')
)
FROM knowledge_controls c
WHERE json_extract(c.body, '$.run_id') = ?1 AND c.revision <= ?2
  AND json_extract(c.body, '$.action') != 'reconcile'
  AND c.revision = (
      SELECT max(revision) FROM knowledge_controls
      WHERE caller = c.caller AND id = c.id AND revision <= ?2
  )
ORDER BY c.revision DESC, c.caller, c.id;
