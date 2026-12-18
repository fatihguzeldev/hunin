use super::Result;
use hunin_core::{
    control::Controller,
    project::Project,
    query::{Query, QueryLimits},
    records::{Record, SourceHandle},
};
use serde_json::Value;

pub(super) struct Profile {
    pub source: SourceHandle,
    pub view: u64,
}
impl Profile {
    pub fn open(project: &Project, run: &str, runtime: &str) -> Result<(Self, Value)> {
        let run = project.reference(run);
        let launch = Controller::new(project.clone()).launch_for_run(&run)?;
        if launch.arguments["runtime"] != runtime
            || !matches!(launch.state.as_str(), "succeeded" | "failed")
        {
            return Err("select a finalized capture for this runtime".into());
        }
        let result = launch.result.ok_or("missing capture result")?;
        let source = project.source(
            &run,
            result["collection_source"]
                .as_str()
                .ok_or("missing profile source")?,
        )?;
        Ok((
            Self {
                source,
                view: project.revision()?,
            },
            result,
        ))
    }

    pub fn record(&self, id: impl Into<String>) -> Result<Record> {
        Ok(self
            .source
            .project()
            .record(&self.source.record_ref(id), Some(self.view))?)
    }

    pub fn scan<'a>(
        &self,
        schema: impl Into<Option<&'a str>>,
        mut visit: impl FnMut(Record) -> Result<()>,
    ) -> Result<()> {
        let source = &self.source;
        let mut query = Query::new(source.run());
        query.source = Some(source.id().to_owned());
        query.schema = schema.into().map(str::to_owned);
        let mut cursor = None;
        let mut budget = hunin_runtimes::Limits::default();
        loop {
            let page = source.project().query_at(
                &query,
                QueryLimits::default(),
                self.view,
                None,
                cursor.as_ref(),
            )?;
            for entry in page.records {
                if budget.max_records == 0 || entry.value.bytes > budget.max_output_bytes {
                    return Err("profile exceeds the runtime record or byte budget".into());
                }
                budget.max_records -= 1;
                budget.max_output_bytes -= entry.value.bytes;
                let record = match entry.record {
                    Some(record) => record,
                    None => source
                        .project()
                        .record(&entry.reference, Some(page.revision))?,
                };
                visit(record)?;
            }
            cursor = page.continuation;
            if cursor.is_none() {
                return Ok(());
            }
        }
    }
}
