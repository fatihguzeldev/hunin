SELECT revision, 'entry', '', '', '', id
FROM effective
WHERE (kind = 'question' AND json_extract(body, '$.body.state') = 'open')
   OR (kind = 'selection' AND (
       json_extract(body, '$.body.result.coverage') != 'complete'
       OR EXISTS (
           SELECT 1 FROM json_each(body, '$.body.checks') c
           WHERE coalesce(json_extract(c.value, '$.outcome'), 'unknown') != 'passed'
       )
   ))
