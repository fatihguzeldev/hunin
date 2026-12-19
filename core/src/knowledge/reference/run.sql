SELECT json_object(
    'id', id,
    'investigation', investigation,
    'conditions', json(conditions),
    'revision', nullif(created_revision, 0),
    'created_at_ms', created_at_ms,
    'label', label
)
FROM runs
WHERE id = ?
  AND coalesce(nullif(created_revision, 0), (SELECT migration FROM knowledge_meta)) <= ?;
