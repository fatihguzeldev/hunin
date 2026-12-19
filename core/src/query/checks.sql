WITH RECURSIVE checks(id) AS (
    SELECT id FROM contexts
    WHERE run = ?1 AND revision <= ?2 AND (
        subject = ?3 OR (
            id = 'output-check' AND origin = 'contributed'
            AND json_type(body, '$.value.scope') = 'text'
            AND json_extract(body, '$.value.outcome') IN ('passed', 'failed', 'missing')
        )
    )
    UNION
    SELECT c.id
    FROM contexts c
    JOIN checks ON c.corrects = checks.id
    WHERE c.run = ?1 AND c.revision <= ?2
)
SELECT json_extract(c.body, '$.value.scope'), json_extract(c.body, '$.value.outcome'), c.origin
FROM checks
JOIN contexts c ON c.run = ?1 AND c.id = checks.id
WHERE NOT EXISTS (
    SELECT 1 FROM contexts n
    WHERE n.run = c.run AND n.corrects = c.id AND n.revision <= ?2
)
LIMIT 257;
