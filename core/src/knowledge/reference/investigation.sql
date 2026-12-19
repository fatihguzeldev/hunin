SELECT json_object(
    'id', id,
    'name', name,
    'metadata', json(metadata),
    'revision', nullif(created_revision, 0)
)
FROM investigations
WHERE id = ?
  AND coalesce(nullif(created_revision, 0), (SELECT migration FROM knowledge_meta)) <= ?;
