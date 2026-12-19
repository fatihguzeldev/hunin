SELECT coalesce(nullif(created_revision, 0), (SELECT migration FROM knowledge_meta)),
       'run', '', '', '', id
FROM runs
WHERE created_revision <= ?1
UNION ALL
SELECT revision, 'entry', '', '', '', id
FROM knowledge_entries
WHERE revision <= ?1
