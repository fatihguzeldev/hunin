SELECT e.body
FROM source_events e
JOIN sources s ON s.run = e.run AND s.id = e.source
WHERE e.kind = 'seal' AND e.id = 'profile' AND json_extract(e.body, '$.id') = ?1
  AND s.closed = 1 AND json_extract(s.outcome, '$.profile_import_complete') = 1;
