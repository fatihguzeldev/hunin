use super::{
    Backend, Capture, ProcessResources, check_cancelled,
    cleanup::{CaptureFailure, abort_capture},
    publish,
};
use crate::{Error, inputs::file_digest};
use hunin_core::{
    control::{Controller, RequestId, RequestOutcome},
    execution::PreparedProcess,
    project::Project,
    records::SourceHandle,
};
use hunin_platforms::read_resources;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
    time::{Duration, Instant},
};

struct Preparation {
    controller: Controller,
    request: RequestId,
    generation: i64,
    process: Option<PreparedProcess>,
    area: Option<tempfile::TempDir>,
    retained_area: Option<PathBuf>,
    sources: Vec<SourceHandle>,
    reason: String,
    published: bool,
}

impl Drop for Preparation {
    fn drop(&mut self) {
        if !self.published {
            let _ = abort_capture(
                &self.controller,
                &self.request,
                self.generation,
                self.process.as_mut(),
                &self.sources,
                (&mut self.area, &mut self.retained_area),
                CaptureFailure {
                    reason: &self.reason,
                    input: None,
                },
            );
        }
    }
}

pub(crate) fn prepare_capture(
    project: Project,
    controller: &Controller,
    dispatched: &RequestOutcome,
    stop: Option<Arc<AtomicBool>>,
    artifacts: Vec<(&str, PathBuf)>,
    prepare: impl FnOnce(&Path) -> Result<Backend, Error>,
) -> Result<Capture, Error> {
    let request = &dispatched.request;
    let run = &dispatched.run;
    let generation = dispatched.generation;
    let mut preparation = Preparation {
        controller: controller.clone(),
        request: request.clone(),
        generation,
        process: None,
        area: None,
        retained_area: None,
        sources: Vec::new(),
        reason: "capture preparation ended before publication".into(),
        published: false,
    };
    let result: Result<Capture, Error> = (|| {
        let area = tempfile::Builder::new()
            .prefix("capture-")
            .tempdir_in(project.directory().join("tmp"))?;
        let path = area.path().to_owned();
        controller.bind_capture_directory(request, &path)?;
        preparation.area = Some(area);
        let mut hashes = BTreeMap::new();
        for (name, path) in artifacts {
            hashes.insert(name, file_digest(&path)?);
        }
        let mut backend = prepare(&path)?;
        let custom_schemas = dispatched
            .arguments
            .get("schemas")
            .or_else(|| dispatched.arguments["measurement"].get("custom_schemas"))
            .map(hunin_core::records::CustomSchemas::parse)
            .transpose()?
            .unwrap_or_default();
        backend.configure_custom(&custom_schemas)?;
        check_cancelled(&stop)?;
        preparation.process = Some(
            hunin_platforms::native::control::spawn_prepared_with_environment(
                backend.launch(),
                hunin_platforms::native::control::OwnedScope::ProcessGroup,
                dispatched.arguments.get("measurement").is_none(),
            )?,
        );
        let process = preparation.process.as_mut().expect("launched process");
        let ready_by = Instant::now() + Duration::from_secs(10);
        loop {
            check_cancelled(&stop)?;
            let remaining = ready_by.saturating_duration_since(Instant::now());
            let wait = if stop.is_some() {
                remaining.min(Duration::from_millis(50))
            } else {
                remaining
            };
            match process.await_ready(wait) {
                Err(hunin_core::execution::ExecutionError::Deadline(_)) if wait < remaining => {
                    continue;
                }
                result => {
                    result?;
                    break;
                }
            }
        }
        check_cancelled(&stop)?;
        let (instances, mut warnings, population) = backend.instances(process.id())?;
        let prefix = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(
                &json!({"caller":request.caller,"id":request.id})
            )?)
        );
        let mut resources = Vec::new();
        for (index, instance) in instances.into_iter().enumerate() {
            let first = match read_resources(&instance) {
                Ok(first) => first,
                Err(error) if index != 0 => {
                    warnings.push(format!(
                        "pre-work resource process {}: {error}",
                        instance.pid
                    ));
                    continue;
                }
                Err(error) => return Err(error.into()),
            };
            let target_id = if index == 0 {
                format!("target-{prefix}")
            } else {
                format!("target-{prefix}-{}", instance.pid)
            };
            let target = project.register_target(
                run,
                &target_id,
                serde_json::to_value(&instance)?,
                backend.owns_resources(),
            )?;
            let source_id = if index == 0 {
                format!("resources-{prefix}")
            } else {
                format!("resources-{prefix}-{}", instance.pid)
            };
            let source = project.register_capture_source(
                run,
                hunin_platforms::recording::resource_definition(&source_id, target.clone(), &first),
                request,
            )?;
            preparation.sources.push(source.clone());
            source.append(&[first.to_record("0", &target.id)?])?;
            source.ready(json!({"first_acquisition":first.acquired,"scope":"one process instance, all threads, excluding children"}))?;
            resources.push(ProcessResources::new(target, instance, source, first));
        }
        let target = resources
            .first()
            .ok_or(Error::Invalid("capture has no readable primary target"))?
            .target
            .clone();
        let (mut definition, initial_records) =
            backend.arm(&format!("code-{prefix}"), &target, &resources[0].instance)?;
        let metadata = definition
            .metadata
            .as_object_mut()
            .ok_or(Error::Invalid("source metadata must be an object"))?;
        metadata.insert("preparation_artifacts".into(),json!({"sha256":hashes,"meaning":"input snapshots before preparation and target launch"}));
        metadata.insert("resource_population".into(), population);
        if !custom_schemas.is_empty() {
            definition = definition.with_custom_schemas(custom_schemas.clone())?;
        }
        let code = project.register_capture_source(run, definition, request)?;
        preparation.sources.push(code.clone());
        publish(
            &code,
            &initial_records,
            "initial",
            Instant::now() + Duration::from_secs(30),
        )?;
        code.ready(json!({"basis":"collector armed before work release","scope":"declared source population; child stream schemas can become available at stop"}))?;
        preparation.published = true;
        Ok(Capture {
            stop,
            project,
            controller: controller.clone(),
            request: request.clone(),
            generation,
            target,
            process: preparation.process.take().expect("prepared process"),
            backend,
            area: preparation.area.take(),
            resources,
            code,
            custom_schemas,
            derived_sources: Vec::new(),
            population_complete: warnings.is_empty(),
            warnings,
            released: false,
            finalized: false,
            cleanup_confirmed: false,
            import_complete: false,
            retained_area: None,
        })
    })();
    if let Err(error) = &result {
        preparation.reason = error.to_string();
    }
    result
}
