SELECT revision, 'entry', '', '', '', id
FROM effective e
WHERE (SELECT count(*) FROM effective b WHERE b.root = e.root) > 1
   OR EXISTS (
       SELECT 1 FROM knowledge_edges l
       WHERE l.entry = e.id AND l.role IN ('contradicts', 'corrects_record')
   )
   OR EXISTS (
       SELECT 1
       FROM knowledge_edges l
       JOIN knowledge_edges r ON r.kind = 'entry' AND l.id = r.id AND r.role = 'replaces'
       JOIN knowledge_entries n ON n.id = r.entry
       WHERE l.entry = e.id AND l.kind = 'entry'
         AND l.role IN ('supports', 'requires', 'body') AND n.revision <= ?2
   )
