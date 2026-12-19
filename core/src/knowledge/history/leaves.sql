SELECT e.body
FROM knowledge_entries e
WHERE e.root = ?1 AND e.revision <= ?2
  AND NOT EXISTS (
      SELECT 1
      FROM knowledge_edges l
      JOIN knowledge_entries s ON s.id = l.entry
      WHERE l.kind = 'entry' AND l.id = e.id AND l.role = 'replaces' AND s.revision <= ?2
  )
ORDER BY e.id;
