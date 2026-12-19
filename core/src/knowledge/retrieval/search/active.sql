SELECT h.rev, h.kind, h.run, h.source, h.extra, h.id
FROM hits h
JOIN knowledge_heads c ON c.entry = h.id AND h.kind = 'entry'
JOIN knowledge_entries e ON e.id = h.id
WHERE json_extract(e.body, '$.body.action') = 'register'
  AND c.revision = (
      SELECT max(revision) FROM knowledge_heads
      WHERE key = c.key AND revision <= ?2
  )
