SELECT body
FROM knowledge_receipts r
WHERE revision <= ?1
  AND (?2 IS NULL OR json_extract(body, '$.investigation') = ?2 OR EXISTS (
      SELECT 1 FROM knowledge_entries
      WHERE revision = r.revision AND home = ?2
  ))
  AND (?3 IS NULL OR revision = (SELECT revision FROM knowledge_entries WHERE id = ?3))
ORDER BY revision DESC
LIMIT ?4;
