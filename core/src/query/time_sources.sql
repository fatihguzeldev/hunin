SELECT s.definition
FROM sources s
WHERE s.run = ?1 AND s.created_revision <= ?2 AND (?3 IS NULL OR s.id = ?3)
  AND (?4 IS NULL OR EXISTS (
      SELECT 1 FROM source_schemas ss
      WHERE ss.run = s.run AND ss.source = s.id AND ss.name = ?4
  ));
