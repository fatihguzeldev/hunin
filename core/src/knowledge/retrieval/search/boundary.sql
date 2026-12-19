(
    h.kind = 'run' AND h.id = ?6 AND ?7 IS NULL
    OR h.run = ?6
       AND (?7 IS NULL OR h.source = ?7 OR h.kind = 'source' AND h.id = ?7)
       AND (?8 IS NULL OR h.kind = 'record' AND EXISTS (
           SELECT 1 FROM records r
           WHERE r.run = ?6 AND r.source = ?7 AND r.id = h.id
             AND r.schema_name = ?8 AND r.schema_version = ?9
       ))
    OR h.kind = 'entry' AND EXISTS (
        SELECT 1 FROM knowledge_edges x
        WHERE x.entry = h.id AND (
            x.kind = 'run' AND x.id = ?6 AND ?7 IS NULL
            OR x.run = ?6
               AND (?7 IS NULL OR x.source = ?7 OR x.kind = 'source' AND x.id = ?7)
               AND (?8 IS NULL OR x.kind = 'record' AND EXISTS (
                   SELECT 1 FROM records r
                   WHERE r.run = ?6 AND r.source = ?7 AND r.id = x.id
                     AND r.schema_name = ?8 AND r.schema_version = ?9
               ))
        )
    )
)
