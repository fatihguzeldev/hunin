UPDATE control_owners
SET scratch = ?4
WHERE caller = ?1 AND id = ?2 AND slot = ?3 AND scratch IS NULL
  AND EXISTS (
      SELECT 1 FROM control_requests
      WHERE caller = ?1 AND id = ?2 AND action = 'launch' AND state = 'dispatched'
  );
