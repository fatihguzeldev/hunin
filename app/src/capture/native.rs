//! native workloads use the prepared stdin/stdout gates. on macos an instrumented
//! build flushes llvm counters before acknowledging readiness and completion.
use super::{
    BeginCapture,
    backend::{Backend, Extracted},
    begin::begin_with,
};
use crate::Error;
use hunin_core::{
    control::RequestId,
    execution::{ExecutionOutcome, PreparedLaunch},
    project::{Project, Reference, TargetRef},
    records::{FieldSchema, FieldType, Record, RecordSchema, SourceDefinition},
};
use hunin_platforms::{ProcessInstance, native::Language};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

/// the application owns its arguments, working directory and workload completion signal.
/// on macos the llvm tools must match the instrumented build. on windows supply
/// the matching pdb. linux uses the executable's elf build id and debug symbols.
pub struct NativeCapturePlan {
    pub request: RequestId,
    pub run: Reference,
    pub language: Language,
    pub launch: PreparedLaunch,
    pub conditions: Value,
    #[cfg(target_os = "macos")]
    pub llvm_profdata: PathBuf,
    #[cfg(target_os = "macos")]
    pub llvm_cov: PathBuf,
    #[cfg(windows)]
    pub pdb: PathBuf,
}

/// capture a prepared native application with the platform's code and resource collectors.
/// the application signals readiness on stdout, waits for `HUNIN_GO` on stdin,
/// signals completion and waits for `HUNIN_EXIT`. trusted drivers may use the
/// legacy `HUNIN_READY` and `HUNIN_WORK_COMPLETE` lines. nonce-aware drivers
/// select `nonce-lines-v1` using `HUNIN_CONTROL_PROTOCOL` on their launch.
pub fn begin_native(project: Project, plan: NativeCapturePlan) -> Result<BeginCapture, Error> {
    if !plan.launch.program.is_absolute() || !plan.launch.directory.is_absolute() {
        return Err(Error::Invalid(
            "native capture needs absolute executable and working directory paths",
        ));
    }
    #[cfg(windows)]
    if !plan.pdb.is_absolute() {
        return Err(Error::Invalid("native capture needs an absolute PDB path"));
    }
    #[cfg(target_os = "macos")]
    let collector =
        json!({"method":"llvm coverage","profdata":plan.llvm_profdata,"cov":plan.llvm_cov});
    #[cfg(target_os = "linux")]
    let collector = json!({"method":"perf_event_open","frequency_hz":99});
    #[cfg(windows)]
    let collector = json!({"method":"ETW sampled profile","pdb":plan.pdb});
    let intent = json!({
        "native": plan.language,
        "collector": collector,
        "executable": plan.launch.program,
        "arguments": plan.launch.args,
        "working_directory": plan.launch.directory,
        "environment": plan.launch.environment,
        "stdout_limit": plan.launch.stdout_limit,
        "conditions": plan.conditions,
        "ownership": "new process group or job and its launched descendants"
    });
    let artifacts = vec![("executable", plan.launch.program.clone())];
    #[cfg(windows)]
    let artifacts = {
        let mut artifacts = artifacts;
        artifacts.push(("pdb", plan.pdb.clone()));
        artifacts
    };
    let request = plan.request.clone();
    let run = plan.run.clone();
    begin_with(project, &request, &run, intent, artifacts, |area| {
        Ok(Backend::Native(Box::new(Native::prepare(plan, area)?)))
    })
}

pub(crate) struct Native {
    pub launch: PreparedLaunch,
    pub(super) stop: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    area: PathBuf,
    #[cfg(not(target_os = "macos"))]
    language: Language,
    #[cfg(target_os = "macos")]
    coverage: hunin_platforms::native::coverage::CoverageBuild,
    #[cfg(target_os = "macos")]
    raw: PathBuf,
    #[cfg(windows)]
    etl: Option<PathBuf>,
    #[cfg(target_os = "linux")]
    collector: Option<hunin_platforms::native::perf::PerfCollector>,
    #[cfg(windows)]
    collector: Option<hunin_platforms::native::windows::EtwRecording>,
    #[cfg(windows)]
    pdb: PathBuf,
}

impl Native {
    fn prepare(plan: NativeCapturePlan, area: &Path) -> Result<Self, Error> {
        #[cfg(target_os = "macos")]
        let (launch, coverage, raw) = {
            let coverage = hunin_platforms::native::coverage::CoverageBuild::bind(
                &plan.launch.program,
                plan.language,
                &plan.llvm_profdata,
                &plan.llvm_cov,
                area,
            )?;
            let raw = area.join("coverage.profraw");
            let mut launch = plan.launch;
            if launch
                .environment
                .insert(
                    "LLVM_PROFILE_FILE".into(),
                    raw.to_string_lossy().into_owned(),
                )
                .is_some()
            {
                return Err(Error::Invalid("LLVM_PROFILE_FILE belongs to the capture"));
            }
            (launch, coverage, raw)
        };
        #[cfg(not(target_os = "macos"))]
        let launch = plan.launch;
        Ok(Self {
            launch,
            stop: None,
            area: area.to_owned(),
            #[cfg(not(target_os = "macos"))]
            language: plan.language,
            #[cfg(target_os = "macos")]
            coverage,
            #[cfg(target_os = "macos")]
            raw,
            #[cfg(windows)]
            etl: None,
            #[cfg(not(target_os = "macos"))]
            collector: None,
            #[cfg(windows)]
            pdb: plan.pdb,
        })
    }
    pub fn recording(&self) -> Option<&Path> {
        #[cfg(target_os = "macos")]
        {
            Some(&self.raw)
        }
        #[cfg(windows)]
        {
            self.etl.as_deref()
        }
        #[cfg(target_os = "linux")]
        {
            None
        }
    }
    pub fn arm(
        &mut self,
        id: &str,
        target: &TargetRef,
        _instance: &ProcessInstance,
    ) -> Result<(SourceDefinition, Option<hunin_core::records::Spool>), Error> {
        #[cfg(target_os = "macos")]
        let (mut definition, initial) = {
            let (before, spill) = self.coverage.stage_owned_capture(
                &self.raw,
                "before",
                &self.area,
                &target.id,
                self.stop.as_deref(),
            )?;
            (before.definition(id, target.clone()), Some(spill))
        };
        #[cfg(target_os = "linux")]
        let (mut definition, initial) = {
            let collector = hunin_platforms::native::perf::PerfCollector::stream(
                _instance,
                self.language,
                99,
                128,
                &self.area,
            )?;
            let definition = collector.definition(id, target.clone());
            self.collector = Some(collector);
            (definition, None)
        };
        #[cfg(windows)]
        let (mut definition, initial) = {
            let collector =
                hunin_platforms::native::windows::EtwRecording::start(_instance, &self.area)?;
            let definition = collector.definition(id, target.clone())?;
            self.etl = Some(collector.path.clone());
            self.collector = Some(collector);
            (definition, None)
        };
        definition.schemas.push(RecordSchema {
            name: "native.exit".into(),
            version: 1,
            description: "owned application exit following the work acknowledgment".into(),
            fields: BTreeMap::from([(
                "outcome".into(),
                FieldSchema {
                    kind: FieldType::String,
                    required: true,
                    unit: None,
                    meaning: "application outcome from the process exit status".into(),
                },
            )]),
        });
        Ok((definition, initial))
    }
    pub fn drain(&mut self) -> Result<(), Error> {
        #[cfg(target_os = "linux")]
        if let Some(collector) = &mut self.collector {
            collector.drain()?;
        }
        Ok(())
    }
    pub fn disarm(&mut self) {
        #[cfg(not(target_os = "macos"))]
        drop(self.collector.take());
    }
    pub fn extract(&mut self, subject: &str) -> Result<Extracted, Error> {
        #[cfg(target_os = "macos")]
        let (records, spill, complete, warnings) = {
            let (_, spill) = self.coverage.stage_owned_capture(
                &self.raw,
                "after",
                &self.area,
                subject,
                self.stop.as_deref(),
            )?;
            (Vec::new(), Some(spill), true, vec![])
        };
        #[cfg(not(target_os = "macos"))]
        let (records, spill, complete, warnings) = {
            let collector = self
                .collector
                .take()
                .ok_or(Error::Invalid("native source not armed"))?;
            #[cfg(target_os = "linux")]
            let pid = collector.target().pid;
            #[cfg(target_os = "linux")]
            let mut recording = collector.stop_streamed(self.stop.as_deref())?;
            #[cfg(windows)]
            let pid = collector.target.pid;
            #[cfg(windows)]
            let mut recording = collector.stop_streamed(self.language, self.stop.as_deref())?;
            recording.resolve(&self.area, self.stop.as_deref(), |profile| {
                #[cfg(target_os = "linux")]
                {
                    hunin_platforms::native::symbols::resolve_elf_profile(
                        profile,
                        &self.launch.program,
                        &self.area,
                    )
                }
                #[cfg(windows)]
                {
                    hunin_platforms::native::windows::resolve_pdb_profile(
                        profile,
                        &self.launch.program,
                        &self.pdb,
                    )
                }
            })?;
            let (spool, observed_target) =
                recording.stage(&self.area, subject, pid, self.stop.as_deref())?;
            let profile = recording.profile;
            #[cfg(target_os = "linux")]
            let loss_free =
                profile.metadata["lost_records"] == 0 && profile.metadata["sample_loss"] == false;
            #[cfg(windows)]
            let loss_free = profile.metadata["etl_header"]["finalized"] == true
                && profile.metadata["etl_header"]["events_lost"] == 0
                && profile.metadata["etl_header"]["buffers_lost"] == 0
                && profile.metadata["etw_events_lost"] == 0
                && profile.metadata["etw_log_buffers_lost"] == 0;
            let complete = observed_target
                && loss_free
                && profile.metadata["symbol_resolution_incomplete"] != true
                && profile.metadata["dropped_samples"].is_null();
            let mut warnings = profile.issues;
            if !observed_target {
                warnings.push("no native code samples for the selected process".into());
            }
            (Vec::new(), Some(spool), complete, warnings)
        };
        Ok(Extracted {
            spill,
            custom: None,
            records,
            capture_complete: complete,
            warnings,
            metadata: json!({"capture":"prepared native workload"}),
            streams: vec![],
        })
    }
}

pub(crate) fn exit_record(subject: &str, execution: &ExecutionOutcome) -> Record {
    Record {
        id: "application-exit".into(),
        schema: "native.exit".into(),
        schema_version: 1,
        subject: subject.into(),
        time: None,
        function: None,
        location: None,
        operation: None,
        payload: json!({
            "outcome": if execution.success { "completed" } else { "application_failed" },
            "exit_code": execution.exit_code,
            "stdout_truncated": execution.stdout_truncated,
            "stderr_truncated": execution.stderr_truncated
        }),
    }
}
