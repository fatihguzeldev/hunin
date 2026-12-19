SELECT json_object(
    'id', id,
    'definition', json(definition),
    'revision', created_revision,
    'closed', json(iif(cutoff <= ?3, 'true', 'false')),
    'cutoff', iif(cutoff <= ?3, cutoff, NULL),
    'outcome', json(iif(cutoff <= ?3, outcome, NULL))
)
FROM sources
WHERE run = ?1 AND id = ?2
  AND created_revision <= ?3;
