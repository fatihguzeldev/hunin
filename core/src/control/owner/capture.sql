SELECT EXISTS (
    SELECT 1
    FROM control_owners o
    JOIN control_requests r USING (caller, id)
    WHERE r.run_id = ?1 AND r.caller = ?2 AND r.id = ?3 AND o.slot = ?4
      AND r.action IN ('launch', 'attach') AND r.state = 'dispatched'
);
