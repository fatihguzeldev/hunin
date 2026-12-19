SELECT
    coalesce(scope.generation, 1),
    scope.terminal,
    EXISTS (
        SELECT 1 FROM control_requests
        WHERE run_id = ?1 AND action IN ('launch', 'attach')
          AND json_extract(result, '$.interrupted') = 1
    )
FROM runs
LEFT JOIN control_scopes scope ON scope.run_id = runs.id
WHERE runs.id = ?1;
