INSERT INTO knowledge_controls
SELECT
    r.caller,
    r.id,
    p.revision,
    json_object(
        'caller', r.caller,
        'id', r.id,
        'run_id', r.run_id,
        'action', r.action,
        'arguments', json(r.arguments),
        'state', r.state,
        'generation', r.generation,
        'result', json(r.result),
        'created_revision', r.created_revision,
        'revision', p.revision
    )
FROM changed_requests d
CROSS JOIN control_requests r USING (caller, id)
CROSS JOIN project_info p;

DELETE FROM changed_requests;
