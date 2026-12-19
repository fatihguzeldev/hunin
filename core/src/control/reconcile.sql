INSERT INTO control_requests (
    caller, id, run_id, action, arguments, generation, state, result, created_revision, intent_hash
)
SELECT ?1, ?2, run_id, 'reconcile', ?3, ?4, 'succeeded', result, ?5, ?6
FROM control_requests
WHERE caller = ?7 AND id = ?8;
