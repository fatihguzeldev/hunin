SELECT c.seq, c.id, length(CAST(c.body AS BLOB))
FROM contexts c
WHERE c.run = ?1 AND c.revision <= ?2 AND c.seq > ?3
  AND NOT EXISTS (
      SELECT 1 FROM contexts n
      WHERE n.run = c.run AND n.corrects = c.id AND n.revision <= ?2
  )
ORDER BY c.seq
LIMIT ?4;
