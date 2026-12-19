SELECT json_object(
    'ref', json_object('kind', 'entry', 'id', e.id, 'view', ?2),
    'withdrawn', json_extract(e.body, '$.withdrawn'),
    'reason', json_extract(e.body, '$.revision_reason')
)
FROM knowledge_entries e
WHERE e.root = (SELECT root FROM knowledge_entries WHERE id = ?1) AND e.revision <= ?2
  AND NOT EXISTS (
      SELECT 1
      FROM knowledge_edges p
      JOIN knowledge_entries n ON n.id = p.entry
      WHERE p.role = 'replaces' AND p.kind = 'entry' AND p.id = e.id AND n.revision <= ?2
  )
ORDER BY e.id;
