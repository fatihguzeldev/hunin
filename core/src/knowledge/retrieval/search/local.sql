SELECT revision, 'record', run, source, '', id FROM records
WHERE run = ?6 AND revision <= ?1
UNION ALL
SELECT created_revision, 'source', run, '', '', id FROM sources
WHERE run = ?6 AND created_revision <= ?1
UNION ALL
SELECT revision, 'context', run, '', '', id FROM contexts
WHERE run = ?6 AND revision <= ?1
UNION ALL
SELECT created_revision, 'run', '', '', '', id FROM runs
WHERE id = ?6 AND created_revision <= ?1
UNION ALL
SELECT e.revision, 'entry', '', '', '', e.id FROM knowledge_entries e
WHERE e.revision <= ?1 AND EXISTS (
    SELECT 1 FROM knowledge_edges x
    WHERE x.entry = e.id AND (x.run = ?6 OR x.kind = 'run' AND x.id = ?6)
)
