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
        let status = SourceStatus::read(&tx, &run.id, source, Some(view))?;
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
