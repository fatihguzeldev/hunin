use super::Result;
use hunin_core::{
    control::Controller,
    project::Project,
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
}
