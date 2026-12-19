SELECT coalesce(nullif(created_revision, 0), (SELECT migration FROM knowledge_meta)),
       'investigation', '', '', '', id
FROM investigations
WHERE created_revision <= ?2
