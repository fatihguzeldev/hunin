SELECT
    s.rowid, s.id, length(CAST(s.definition AS BLOB)), s.closed AND s.cutoff <= ?1,
    CASE WHEN s.cutoff <= ?1 THEN s.cutoff END,
    EXISTS (
        SELECT 1 FROM source_events e
        WHERE e.run = s.run AND e.source = s.id AND e.kind = 'ready' AND e.revision <= ?1
    ),
    (
        SELECT count(*) FROM source_events e
        WHERE e.run = s.run AND e.source = s.id AND e.kind = 'gap' AND e.revision <= ?1
    )
FROM sources s
WHERE s.created_revision <= ?1 AND s.rowid > ?2 AND s.run = ?4
ORDER BY s.rowid
LIMIT ?3;
