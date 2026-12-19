SELECT
    x.kind, x.run, x.source, x.id, e.home,
    json_extract(e.body, '$.body.relation') AS relation,
    e.id AS entry
FROM knowledge_entries e
JOIN knowledge_edges x ON e.id = x.entry AND x.role = 'on'
WHERE e.kind = 'association' AND e.revision <= ?1
  AND NOT coalesce(json_extract(e.body, '$.withdrawn'), 0)
  AND NOT EXISTS (
      SELECT 1
      FROM knowledge_edges p
      JOIN knowledge_entries n ON n.id = p.entry
      WHERE p.role = 'replaces' AND p.kind = 'entry' AND p.id = e.id AND n.revision <= ?2
  )
