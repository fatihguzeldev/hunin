SELECT created_revision,
       'investigation', '', '', '', id
FROM investigations
WHERE created_revision <= ?2
