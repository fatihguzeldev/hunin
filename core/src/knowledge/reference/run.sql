SELECT json_object(
    'id', id,
    'investigation', investigation,
    'conditions', json(conditions),
    'revision', created_revision,
    'created_at_ms', created_at_ms,
    'label', label
)
FROM runs
WHERE id = ?
  AND created_revision <= ?;
