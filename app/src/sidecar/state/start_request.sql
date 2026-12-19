UPDATE requests
SET answer = ?1
WHERE scope = ?2 AND id = ?3 AND group_id = ?4
  AND json_extract(answer, '$.phase') = 'unstarted'
  AND NOT EXISTS (
      SELECT 1 FROM objects
      WHERE scope = ?2 AND kind = 'stop' AND id = ?4
  );
