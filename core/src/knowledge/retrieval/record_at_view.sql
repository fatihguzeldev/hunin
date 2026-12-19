SELECT
    seq, body_bytes, revision, subject, function, operation, location, schema_name, schema_version,
    CASE WHEN body_bytes <= ?5 THEN body END AS inline_body,
    CASE
        WHEN body_bytes > ?5 AND json_type(body, '$.payload.file') = 'text'
            AND length(CAST(json_extract(body, '$.payload.file') AS BLOB)) <= 512
        THEN json_extract(body, '$.payload.file')
    END AS file,
    CASE
        WHEN body_bytes > ?5 AND schema_name = 'sdk.event'
            AND json_type(body, '$.payload.name') = 'text'
            AND length(CAST(json_extract(body, '$.payload.name') AS BLOB)) <= 512
        THEN json_extract(body, '$.payload.name')
    END AS name
FROM records
WHERE run = ?1 AND source = ?2 AND id = ?3 AND revision <= ?4;
