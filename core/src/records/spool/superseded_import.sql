SELECT EXISTS (
    SELECT 1
    FROM source_events e
    JOIN sources s ON s.run = e.run AND s.id = 'replay-' || json_extract(e.body, '$.id')
    WHERE e.run = ?1 AND e.kind = 'seal' AND e.id = 'profile' AND e.revision <= ?3
      AND (
          (e.source = ?2 AND s.cutoff <= ?3 AND json_extract(s.outcome, '$.profile_import_complete') = 1)
          OR (s.id = ?2 AND (s.cutoff IS NULL OR s.cutoff > ?3))
      )
);
