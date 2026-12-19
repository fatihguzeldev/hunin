UNION
SELECT
    CASE a.kind
        WHEN 'record' THEN (SELECT revision FROM records WHERE run = a.run AND source = a.source AND id = a.id)
        WHEN 'entry' THEN (SELECT revision FROM knowledge_entries WHERE id = a.id)
        WHEN 'run' THEN (SELECT created_revision FROM runs WHERE id = a.id)
        WHEN 'context' THEN (SELECT revision FROM contexts WHERE run = a.run AND id = a.id)
        WHEN 'source' THEN (SELECT created_revision FROM sources WHERE run = a.run AND id = a.id)
        WHEN 'target' THEN (SELECT created_revision FROM targets WHERE run = a.run AND id = a.id)
        WHEN 'investigation' THEN (SELECT created_revision FROM investigations WHERE id = a.id)
        ELSE h.rev
    END,
    a.kind, a.run, a.source, '', a.id
FROM base h
JOIN assoc a ON a.entry = h.id
WHERE h.kind = 'entry' AND a.relation = 'labels'
