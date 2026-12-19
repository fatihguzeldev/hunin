SELECT revision, 'entry', '', '', '', id FROM effective
WHERE kind NOT IN ('decision', 'question')
UNION
SELECT created_revision, 'run', '', '', '', id FROM members
UNION
SELECT revision, 'record', run, source, '', id FROM records
WHERE run IN (SELECT id FROM members) AND revision <= ?2
UNION
SELECT revision, kind, run, source, '', id FROM includes
WHERE kind NOT IN ('entry', 'run', 'request', 'source_event')
