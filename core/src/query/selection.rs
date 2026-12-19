use super::*;
use crate::records::SourceStatus;

impl Project {
    /// stream one schema in publication order. the callback receives the encoded
    /// size so a calculation can share its input budget across multiple sources.
    /// discard any accumulated answer on error, including interruption.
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
        let status = {
            let mut db = self.reader(&budget)?;
            let tx = db.transaction()?;
            checked_view(&tx, Some(view))?;
            SourceStatus::read(&tx, &run.id, source, Some(view))?
        };
        self.scan_pages(run, Some(source), Some(schema), view, |_, record, bytes| {
            budget.check()?;
            visit(record, bytes)
        })?;
        budget.check()?;
        Ok(status)
    }

    pub fn profile_source(
        &self,
        run: &Reference,
        source: &str,
        schema: &str,
        view: u64,
        mut visit: impl FnMut(Record, usize) -> Result<()>,
    ) -> Result<SourceStatus> {
        self.check_reference(run)?;
        let status = {
            let mut reader = self.reader(&QueryControl::default().budget()?)?;
            let tx = reader.transaction()?;
            checked_view(&tx, Some(view))?;
            SourceStatus::read(&tx, &run.id, source, Some(view))?
        };
        self.scan_pages(run, Some(source), Some(schema), view, |_, r, n| visit(r, n))?;
        Ok(status)
    }
}

impl Project {
    /// walk a pinned revision without keeping a database snapshot across the full
    /// scan. each callback owns a single record. a concurrent append always has a
    /// later revision, so the sequence cursor has no moving tail.
    pub fn scan_profile<E: From<Error>>(
        &self,
        run: &Reference,
        source: Option<&str>,
        schema: Option<&str>,
        view: u64,
        mut visit: impl FnMut(&str, Record) -> std::result::Result<(), E>,
    ) -> std::result::Result<(), E> {
        self.scan_pages(run, source, schema, view, |id, row, _| visit(id, row))
    }
    fn scan_pages<E: From<Error>>(
        &self,
        run: &Reference,
        source: Option<&str>,
        schema: Option<&str>,
        view: u64,
        mut visit: impl FnMut(&str, Record, usize) -> std::result::Result<(), E>,
    ) -> std::result::Result<(), E> {
        self.check_reference(run)?;
        let mut after = 0i64;
        loop {
            let mut page = Vec::new();
            let mut bytes = 0;
            let mut exhausted = false;
            {
                let budget = QueryControl::default().budget()?;
                let mut reader = self.reader(&budget)?;
                let tx = reader.transaction()?;
                checked_view(&tx, Some(view))?;
                let sql = if source.is_some() {
                    "SELECT seq,source,case when (?5 IS NULL OR schema_name=?5) then body end FROM records INDEXED BY records_source WHERE run=?1 AND source=?2 AND seq>?3 AND revision<=?4 ORDER BY seq"
                } else {
                    "SELECT seq,source,case when (?5 IS NULL OR schema_name=?5) then body end FROM records INDEXED BY records_run WHERE run=?1 AND ?2 IS NULL AND seq>?3 AND revision<=?4 ORDER BY seq"
                };
                let mut st = tx.prepare(sql).map_err(Error::from)?;
                let mut rows = st
                    .query(params![run.id, source, after, view, schema])
                    .map_err(Error::from)?;
                let mut scanned = 0;
                while bytes < 4 * 1024 * 1024 && scanned < 4096 {
                    scanned += 1;
                    let Some(row) = rows.next().map_err(|e| query_error(e.into()))? else {
                        exhausted = true;
                        break;
                    };
                    after = row.get(0).map_err(Error::from)?;
                    let Some(body): Option<String> = row.get(2).map_err(Error::from)? else {
                        continue;
                    };
                    bytes += body.len();
                    page.push((row.get::<_, String>(1).map_err(Error::from)?, body));
                }
            }
            for (id, body) in page {
                visit(
                    &id,
                    serde_json::from_str(&body).map_err(Error::from)?,
                    body.len(),
                )?;
            }
            if exhausted {
                return Ok(());
            }
        }
    }
}
