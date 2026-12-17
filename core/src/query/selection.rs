use super::*;
use crate::records::SourceStatus;

impl Project {
    /// Stream one schema in publication order. The callback receives the encoded
    /// size so a calculation can share its input budget across multiple sources.
    /// Discard any accumulated answer on error, including interruption.
    pub fn visit_source(
        &self,
        run: &Reference,
        source: &str,
        schema: &str,
        view: u64,
        control: &QueryControl,
        mut visit: impl FnMut(Record, usize) -> Result<()>,
    ) -> Result<SourceStatus> {
        self.check_reference(run)?;
        let budget = control.budget()?;
        let mut db = self.reader(&budget)?;
        let tx = db.transaction()?;
        checked_view(&tx, Some(view))?;
        let (definition, cutoff, outcome, ready, gap_count) = tx
            .query_row(
                "SELECT definition, CASE WHEN cutoff<=?3 THEN cutoff END,
                    CASE WHEN cutoff<=?3 THEN outcome END,
                    EXISTS(SELECT 1 FROM source_events WHERE run=?1 AND source=?2
                        AND kind='ready' AND revision<=?3),
                    (SELECT count(*) FROM source_events WHERE run=?1 AND source=?2
                        AND kind='gap' AND revision<=?3)
                 FROM sources WHERE run=?1 AND id=?2 AND created_revision<=?3",
                params![run.id, source, view],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<u64>>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get(3)?,
                        r.get(4)?,
                    ))
                },
            )
            .optional()?
            .ok_or_else(|| Error::NotFound(format!("source {source} at view {view}")))?;
        let status = SourceStatus {
            definition: serde_json::from_str(&definition)?,
            ready,
            gap_count,
            cutoff,
            closed: cutoff.is_some(),
            outcome: outcome.as_deref().map(serde_json::from_str).transpose()?,
        };
        let mut statement = tx.prepare(
            "SELECT body FROM records WHERE run=?1 AND source=?2
             AND schema_name=?3 AND revision<=?4 ORDER BY seq",
        )?;
        let mut rows = statement.query(params![run.id, source, schema, view])?;
        while let Some(row) = rows.next().map_err(|e| query_error(e.into()))? {
            budget.check()?;
            let body = row
                .get_ref(0)?
                .as_str()
                .map_err(|_| Error::Invalid("invalid record body".into()))?;
            visit(serde_json::from_str(body)?, body.len())?;
        }
        budget.check()?;
        Ok(status)
    }
}
