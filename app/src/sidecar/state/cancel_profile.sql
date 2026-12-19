UPDATE requests
SET answer = json_set(answer, '$.cancel_requested', json('true'))
WHERE scope = ? AND id = ? AND kind = 'measure'
  AND json_extract(answer, '$.receipt.kind') = 'profile'
  AND json_extract(answer, '$.receipt.run') = ?
  AND json_extract(answer, '$.status') IN ('accepted', 'pending');
