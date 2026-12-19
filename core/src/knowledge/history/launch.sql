SELECT body FROM knowledge_controls
WHERE json_extract(body, '$.run_id') = ?1 AND revision <= ?2
  AND json_extract(body, '$.action') = 'launch'
ORDER BY revision DESC LIMIT 1;
