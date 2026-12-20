//! a prepared capture owns one launch generation until finalization or cancellation.
mod backend;
mod begin;
mod cleanup;
mod delivery;
mod evidence;
mod finish;
mod native;
mod prepare;
mod replay;
mod resources;
pub(crate) use replay::replay;
mod retention;

pub(crate) use backend::Backend;
pub use backend::BrowserCapturePlan;
pub use begin::{CapturePlan, CaptureTarget, RuntimeCapturePlan, begin};
pub(crate) use cleanup::cleanup_area;
pub(crate) use delivery::publish_spool;
pub use native::NativeCapturePlan;
pub(crate) use prepare::prepare_capture;

use crate::Error;
use hunin_core::{
    control::{Controller, RequestId, RequestOutcome},
    execution::PreparedProcess,
    project::{Project, TargetRef},
    records::SourceHandle,
};
use resources::ProcessResources;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

pub enum BeginCapture {
    Started(Box<Capture>),
    Existing(Box<RequestOutcome>),
}

// the source keeps full diagnostics. bound the launch receipt so repeated
// warnings cannot prevent persistence of the actual application outcome.
pub(crate) fn bound_warnings(warnings: &mut Vec<String>) {
    if warnings.len() > 32 {
        let omitted = warnings.len() - 32;
        warnings.truncate(32);
        warnings.push(format!("{omitted} more warnings"));
    }
    for warning in warnings {
        warning.truncate(warning.floor_char_boundary(2048));
    }
}

pub struct CaptureReport {
    pub request: RequestOutcome,
    pub target: TargetRef,
    pub targets: Vec<TargetRef>,
    pub collection_source: String,
    pub resource_sources: Vec<String>,
    pub code_sources: Vec<String>,
    pub application: Value,
    pub elapsed_ns: Option<String>,
    pub cpu_ns: String,
    pub collection_complete: bool,
    pub application_success: bool,
    pub resource_observations: usize,
    pub code_records: usize,
    pub warnings: Vec<String>,
}

pub struct Capture {
    timing: Value,
    grant: crate::capacity::Grant,
    stop: Option<Arc<AtomicBool>>,
    project: Project,
    controller: Controller,
    request: RequestId,
    generation: i64,
    target: TargetRef,
    process: PreparedProcess,
    backend: Backend,
    area: Option<tempfile::TempDir>,
    resources: Vec<ProcessResources>,
    code: SourceHandle,
    custom_schemas: hunin_core::records::CustomSchemas,
    derived_sources: Vec<SourceHandle>,
    warnings: Vec<String>,
    released: bool,
    finalized: bool,
    cleanup_confirmed: bool,
    import_complete: bool,
    retained_area: Option<PathBuf>,
    population_complete: bool,
}

pub(crate) fn check_cancelled(stop: &Option<Arc<AtomicBool>>) -> Result<(), Error> {
    if stop.as_ref().is_some_and(|s| s.load(Ordering::Acquire)) {
        return Err(Error::Invalid("owner cancelled measurement"));
    }
    Ok(())
}

impl Capture {
    pub fn project(&self) -> &Project {
        &self.project
    }

    pub fn target(&self) -> &TargetRef {
        &self.target
    }

    pub fn resource_source(&self) -> &SourceHandle {
        &self.resources[0].source
    }

    pub fn resource_sources(&self) -> impl Iterator<Item = &SourceHandle> {
        self.resources.iter().map(|resource| &resource.source)
    }

    pub fn collection_source(&self) -> &SourceHandle {
        &self.code
    }

    fn owned_sources(&self) -> Vec<SourceHandle> {
        self.resources
            .iter()
            .map(|resource| resource.source.clone())
            .chain(std::iter::once(self.code.clone()))
            .chain(self.derived_sources.iter().cloned())
            .collect()
    }

    pub(crate) fn is_released(&self) -> bool {
        self.released
    }

    pub fn release(&mut self) -> Result<(), Error> {
        let request = self.controller.lookup(&self.request)?;
        let state = self.controller.run_state(&self.code.run())?;
        if self.finalized
            || request.state != "dispatched"
            || request.generation != self.generation
            || !state["terminal"].is_null()
            || state["generation"] != self.generation
        {
            return Err(hunin_core::project::Error::Conflict(
                "capture no longer has an active launch generation".into(),
            )
            .into());
        }
        for source in self.owned_sources() {
            let status = source.status()?;
            if !status.ready || status.closed {
                return Err(Error::Invalid(
                    "work requires open ready observation sources",
                ));
            }
        }
        check_cancelled(&self.stop)?;
        self.process.release()?;
        self.released = true;
        Ok(())
    }

    pub fn sample(&mut self) -> Result<(), Error> {
        if let Backend::Native(source) = &mut self.backend {
            source.drain()?;
        }
        for resource in &mut self.resources {
            if let Some(warning) = resource.sample()? {
                self.warnings.push(warning);
            }
        }
        Ok(())
    }
}
