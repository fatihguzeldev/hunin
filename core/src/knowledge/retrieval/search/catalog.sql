SELECT created_revision,
       'run', '', '', '', id
FROM runs
WHERE created_revision <= ?1
UNION ALL
SELECT revision, 'entry', '', '', '', id
FROM knowledge_entries
WHERE revision <= ?1
