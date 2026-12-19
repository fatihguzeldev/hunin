SELECT json_object(
    'id', id,
    'identity', json(identity),
    'owned', json(iif(owned, 'true', 'false')),
    'revision', created_revision
)
FROM targets
WHERE run = ? AND id = ?
  AND created_revision <= ?;
