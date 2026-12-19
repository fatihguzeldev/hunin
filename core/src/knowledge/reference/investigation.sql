SELECT json_object(
    'id', id,
    'name', name,
    'metadata', json(metadata),
    'revision', created_revision
)
FROM investigations
WHERE id = ?
  AND created_revision <= ?;
