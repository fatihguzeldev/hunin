SELECT revision, 'entry', '', '', '', id FROM entries
UNION
SELECT created_revision, 'run', '', '', '', id FROM members
UNION
SELECT revision, 'record', run, source, '', id FROM records
WHERE run IN (SELECT id FROM members)
UNION
SELECT revision, 'request', '', '', caller, id FROM controls
UNION
SELECT revision, 'source_event', run, source, kind, id FROM source_events
WHERE run IN (SELECT id FROM members)
UNION
SELECT created_revision, 'source', run, '', '', id FROM sources
WHERE run IN (SELECT id FROM members)
UNION
SELECT cutoff, 'source', run, '', '', id FROM sources
WHERE run IN (SELECT id FROM members) AND cutoff IS NOT NULL
UNION
SELECT revision, 'context', run, '', '', id FROM contexts
WHERE run IN (SELECT id FROM members)
UNION
SELECT revision, 'relationship', run, '', '', id FROM relationships
WHERE run IN (SELECT id FROM members)
UNION
SELECT created_revision, 'target', run, '', '', id FROM targets
WHERE run IN (SELECT id FROM members)
UNION
SELECT h.revision, 'entry', '', '', '', h.entry FROM knowledge_heads h
WHERE h.key IN (
    SELECT old.key FROM knowledge_heads old
    WHERE old.entry IN (SELECT id FROM entries)
       OR old.entry IN (SELECT json_extract(body, '$.arguments.measurement.definition.id') FROM controls)
)
