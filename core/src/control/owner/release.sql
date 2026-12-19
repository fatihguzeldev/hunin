DELETE FROM control_owners
WHERE caller = ?1 AND id = ?2
  AND NOT EXISTS (
      SELECT 1 FROM control_requests
      WHERE caller = ?1 AND id = ?2
        AND intent_hash IS NOT NULL AND state = 'uncertain'
  )
  AND NOT EXISTS (
      SELECT 1
      FROM owned_sources o
      JOIN sources s ON (s.run, s.id) = (o.run, o.source)
      WHERE o.caller = ?1 AND o.request = ?2 AND s.closed = 0
  );
