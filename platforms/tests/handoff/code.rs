#[cfg(target_os = "macos")]
use super::toolchain;
use hunin_core::{
    project::{Project, Reference, TargetRef},
    records::{Record, SourceHandle},
};
#[cfg(target_os = "macos")]
use hunin_platforms::native::coverage::CoverageBuild;
use hunin_platforms::{ProcessInstance, native::Language};
use serde_json::json;
use std::path::{Path, PathBuf};

fn append(source: &SourceHandle, records: &[Record]) {
    for chunk in records.chunks(32) {
        source.append(chunk).unwrap();
    }
}

pub(super) struct Code {
    source: SourceHandle,
    #[cfg(target_os = "macos")]
    build: CoverageBuild,
    #[cfg(target_os = "macos")]
    raw: PathBuf,
    #[cfg(target_os = "linux")]
    profiler: hunin_platforms::native::perf::PerfCollector,
    #[cfg(windows)]
    profiler: hunin_platforms::native::windows::EtwRecording,
    binary: PathBuf,
}

impl Code {
    pub(super) fn start(
        project: &Project,
        run: &Reference,
        target: TargetRef,
        instance: &ProcessInstance,
        binary: &Path,
        area: &Path,
    ) -> Self {
        let id = format!("{}-code", target.id);
        #[cfg(target_os = "macos")]
        {
            let _ = instance;
            let raw = area.join(format!("{}.profraw", target.id));
            let (profdata, cov) = toolchain::coverage_tools(Language::Rust, area);
            let build = CoverageBuild::bind(binary, Language::Rust, &profdata, &cov, area).unwrap();
            let before = build.export_owned_capture(&raw, "before", area).unwrap();
            let records = before.records(&target.id);
            for function in ["thread_work", "process_work"] {
                assert!(
                    records.iter().any(|record| {
                        record
                            .function
                            .as_ref()
                            .is_some_and(|name| name.contains(function))
                            && record.schema.ends_with(".function")
                            && record.payload["count"] == 0
                    }),
                    "expected zero work for {function} before release"
                );
            }
            let source = project
                .register_source(run, before.definition(&id, target.clone()))
                .unwrap();
            append(&source, &records);
            source.ready(json!({
                "basis": "same binary hash and zero work counters before GO",
                "aggregate_scope": "one process including its threads; no cross-process time alignment"
            })).unwrap();
            Self {
                source,
                build,
                raw,
                binary: binary.into(),
            }
        }
        #[cfg(target_os = "linux")]
        {
            let _ = area;
            let profiler = hunin_platforms::native::perf::PerfCollector::start(
                instance,
                Language::Rust,
                99,
                100000,
                128,
            )
            .unwrap();
            let source = project
                .register_source(run, profiler.definition(&id, target))
                .unwrap();
            source
                .ready(json!({"basis":"all selected thread/cpu events enabled before GO"}))
                .unwrap();
            Self {
                source,
                profiler,
                binary: binary.into(),
            }
        }
        #[cfg(windows)]
        {
            let profiler =
                hunin_platforms::native::windows::EtwRecording::start(instance, area).unwrap();
            let source = project
                .register_source(run, profiler.definition(&id, target).unwrap())
                .unwrap();
            source
                .ready(json!({"basis":"owned ETW session and stack tracing enabled before GO"}))
                .unwrap();
            Self {
                source,
                profiler,
                binary: binary.into(),
            }
        }
    }
    pub(super) fn poll(&mut self) {
        #[cfg(target_os = "linux")]
        self.profiler.drain().unwrap();
    }
    pub(super) fn finish(self, subject: &str, area: &Path) -> (SourceHandle, Vec<Record>) {
        #[cfg(target_os = "macos")]
        let records = {
            let _ = &self.binary;
            self.build
                .export_owned_capture(&self.raw, "after", area)
                .unwrap()
                .records(subject)
        };
        #[cfg(target_os = "linux")]
        let records = {
            let mut profile = self.profiler.stop().unwrap();

            hunin_platforms::native::symbols::resolve_elf_profile(&mut profile, &self.binary, area)
                .unwrap();
            profile.records(subject).unwrap()
        };
        #[cfg(windows)]
        let records = {
            let _ = area;
            let mut profile = self.profiler.stop(Language::Rust).unwrap();
            hunin_platforms::native::windows::resolve_pdb_profile(
                &mut profile,
                &self.binary,
                &self.binary.with_extension("pdb"),
            )
            .unwrap();
            profile.records(subject).unwrap()
        };
        append(&self.source, &records);
        self.source.close(json!({"complete":true})).unwrap();
        (self.source, records)
    }
}

pub(super) fn find<'a>(records: &'a [Record], name: &str) -> &'a Record {
    records
        .iter()
        .find(|record| {
            record
                .function
                .as_ref()
                .is_some_and(|function| function.contains(name))
                && record
                    .location
                    .as_ref()
                    .is_some_and(|location| location.contains("handoff.rs"))
                && (!cfg!(target_os = "macos") || record.id.starts_with("after-"))
                && (!record.schema.ends_with(".region")
                    || record.payload["count"].as_u64().unwrap() > 0)
        })
        .unwrap_or_else(|| {
            panic!(
                "{name} not resolved; actual functions: {:?}",
                records
                    .iter()
                    .filter_map(|record| record.function.as_ref())
                    .collect::<std::collections::BTreeSet<_>>()
            )
        })
}
