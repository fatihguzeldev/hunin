SELECT ss.body
FROM source_schemas ss
JOIN sources s ON s.run = ss.run AND s.id = ss.source
WHERE ss.run = ?1
  AND (?2 IS NULL OR ss.source = ?2)
  AND (?3 IS NULL OR ss.name = ?3)
  AND s.created_revision <= ?4
  AND (?5 IS NULL OR ss.version = ?5);
