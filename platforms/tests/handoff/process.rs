use super::code::Code;
use hunin_core::{
    project::{Project, Reference, TargetRef},
    records::SourceHandle,
};
use hunin_platforms::{ProcessInstance, ResourceSnapshot, read_resources};
use serde_json::json;
use std::path::Path;

pub(super) struct MeasuredProcess<'a> {
    name: &'a str,
    instance: &'a ProcessInstance,
    target: TargetRef,
    first: ResourceSnapshot,
    source: SourceHandle,
}

impl<'a> MeasuredProcess<'a> {
    pub(super) fn start(
        project: &Project,
        run: &Reference,
        name: &'a str,
        instance: &'a ProcessInstance,
    ) -> Self {
        let target = project
            .register_target(run, name, serde_json::to_value(instance).unwrap(), true)
            .unwrap();
        let snapshot = read_resources(instance).unwrap();
        let source = project
            .register_source(
                run,
                hunin_platforms::recording::resource_definition(
                    &format!("{name}-resources"),
                    target.clone(),
                    &snapshot,
                ),
            )
            .unwrap();
        source
            .append(&[snapshot.to_record("0", name).unwrap()])
            .unwrap();
        source
            .ready(json!({"before_go":true,"instance":instance}))
            .unwrap();
        Self {
            name,
            instance,
            target,
            first: snapshot,
            source,
        }
    }

    pub(super) fn start_code(
        &self,
        project: &Project,
        run: &Reference,
        binary: &Path,
        area: &Path,
    ) -> Code {
        Code::start(
            project,
            run,
            self.target.clone(),
            self.instance,
            binary,
            area,
        )
    }

    pub(super) fn sample(&self, number: usize) {
        let reading = read_resources(self.instance).unwrap();
        self.source
            .append(&[reading.to_record(&number.to_string(), self.name).unwrap()])
            .unwrap();
    }

    pub(super) fn finish(self) {
        let last = read_resources(self.instance).unwrap();
        let cpu = |snapshot: &ResourceSnapshot| {
            snapshot.user_cpu.nanoseconds().unwrap() + snapshot.system_cpu.nanoseconds().unwrap()
        };
        assert!(
            cpu(&last) > cpu(&self.first),
            "{} made no cpu progress",
            self.name
        );
        self.source
            .append(&[last.to_record("final", self.name).unwrap()])
            .unwrap();
        self.source
            .close(json!({
                "complete": true,
                "scope": "one process all threads; no exclusive attribution to linked operation"
            }))
            .unwrap();
    }
}
