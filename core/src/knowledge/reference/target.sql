SELECT json_object(
    'id', id,
    'identity', json(identity),
    'owned', json(iif(owned, 'true', 'false')),
    'revision', nullif(created_revision, 0)
)
FROM targets
WHERE run = ? AND id = ?
  AND coalesce(nullif(created_revision, 0), (SELECT migration FROM knowledge_meta)) <= ?;
