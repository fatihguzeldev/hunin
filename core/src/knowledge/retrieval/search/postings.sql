SELECT revision, kind, run, source, '', id
FROM search_postings p
WHERE generation = ?3 AND tag = ?4 AND key = ?5 AND revision <= ?1
  AND (kind != 'run' OR NOT EXISTS (
      SELECT 1 FROM search_postings x
      WHERE x.generation = ?3 AND x.kind = 'run'
        AND x.run = '' AND x.source = '' AND x.id = p.id AND x.tag = ?4 AND x.key = ?5
        AND x.revision > p.revision AND x.revision <= ?1
  ))
