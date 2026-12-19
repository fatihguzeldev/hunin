SELECT json_object(
    'id', id,
    'definition', json(definition),
    'revision', nullif(created_revision, 0),
    'closed', json(iif(cutoff <= ?3, 'true', 'false')),
    'cutoff', iif(cutoff <= ?3, cutoff, NULL),
    'outcome', json(iif(cutoff <= ?3, outcome, NULL))
)
FROM sources
WHERE run = ?1 AND id = ?2
  AND coalesce(nullif(created_revision, 0), (SELECT migration FROM knowledge_meta)) <= ?3;
