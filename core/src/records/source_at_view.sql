SELECT
    definition,
    CASE WHEN cutoff <= ?3 THEN cutoff END,
    CASE WHEN cutoff <= ?3 THEN outcome END,
    EXISTS (
        SELECT 1 FROM source_events
        WHERE run = ?1 AND source = ?2 AND kind = 'ready' AND revision <= ?3
    ),
    (
        SELECT count(*) FROM source_events
        WHERE run = ?1 AND source = ?2 AND kind = 'gap' AND revision <= ?3
    ),
    closed AND cutoff <= ?3
FROM sources
WHERE run = ?1 AND id = ?2 AND created_revision <= ?3;
