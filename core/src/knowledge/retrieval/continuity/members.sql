WITH includes AS (
    SELECT l.kind, l.run, l.source, l.id, e.revision
    FROM knowledge_entries e
    JOIN knowledge_edges l ON l.entry = e.id AND l.role = 'on'
    WHERE e.home = ?1 AND e.kind = 'association' AND e.revision <= ?2
      AND json_extract(e.body, '$.body.relation') = 'includes'
      AND NOT coalesce(json_extract(e.body, '$.withdrawn'), 0)
      AND NOT EXISTS (
          SELECT 1
          FROM knowledge_edges p
          JOIN knowledge_entries n ON n.id = p.entry
          WHERE p.role = 'replaces' AND p.kind = 'entry' AND p.id = e.id AND n.revision <= ?2
      )
),
members AS (
    SELECT id, created_revision FROM runs
    WHERE created_revision <= ?2
      AND (investigation = ?1 OR id IN (SELECT id FROM includes WHERE kind = 'run'))
),
entries AS (
    SELECT * FROM knowledge_entries e
    WHERE e.revision <= ?2
      AND (e.home = ?1 OR e.id IN (SELECT id FROM includes WHERE kind = 'entry'))
),
effective AS (
    SELECT * FROM entries e
    WHERE NOT coalesce(json_extract(e.body, '$.withdrawn'), 0)
      AND NOT EXISTS (
          SELECT 1
          FROM knowledge_edges p
          JOIN knowledge_entries n ON n.id = p.entry
          WHERE p.role = 'replaces' AND p.kind = 'entry' AND p.id = e.id AND n.revision <= ?2
      )
),
controls AS (
    SELECT * FROM knowledge_controls
    WHERE revision <= ?2 AND json_extract(body, '$.run_id') IN (SELECT id FROM members)
)
