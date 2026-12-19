(
    EXISTS (
        SELECT 1 FROM runs r
        WHERE r.id = CASE h.kind WHEN 'run' THEN h.id ELSE h.run END
          AND r.investigation = ?10
    )
    OR h.kind = 'entry' AND EXISTS (
        SELECT 1 FROM knowledge_entries e
        WHERE e.id = h.id AND e.home = ?10
    )
    OR EXISTS (
        SELECT 1 FROM assoc a
        WHERE a.relation = 'includes' AND a.home = ?10
          AND (a.kind, a.run, a.source, a.id) = (h.kind, h.run, h.source, h.id)
    )
)
