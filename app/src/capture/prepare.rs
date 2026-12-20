use super::{
    Backend, Capture, ProcessResources, check_cancelled,
    cleanup::{CaptureFailure, abort_capture},
    publish_spool,
};
use crate::{Error, inputs::file_digest};
use hunin_core::{
    control::{Controller, RequestOutcome},
    execution::PreparedProcess,
    project::Project,
    records::{SourceDefinition, SourceHandle},
};
use hunin_platforms::{ProcessInstance, read_resources};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
    time::{Duration, Instant},
};

struct Preparation<'a> {
    controller: &'a Controller,
    dispatch: &'a RequestOutcome,
    process: Option<PreparedProcess>,
    area: Option<tempfile::TempDir>,
    retained_area: Option<PathBuf>,
    sources: Vec<SourceHandle>,
    reason: String,
    published: bool,
}

impl Drop for Preparation<'_> {
    fn drop(&mut self) {
        if !self.published {
            let _ = abort_capture(
                self.controller,
                &self.dispatch.request,
                self.dispatch.generation,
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
    let preparing = Instant::now();
    let request = &dispatched.request;
    let generation = dispatched.generation;
    let mut preparation = Preparation {
        controller,
        dispatch: dispatched,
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
        for (name, path) in &artifacts {
            check_cancelled(&stop)?;
            hashes.insert(*name, file_digest(path)?);
        }
        let grant = crate::capacity::Grant::acquire()?;
        crate::capacity::check_space(&path)?;
        check_cancelled(&stop)?;
        let mut backend = prepare(&path)?;
        check_cancelled(&stop)?;
        let mut timing = json!({});
        if let Backend::Runtime(runtime) = &backend
            && let Some(snapshot) = &runtime.compiled_source_sha256
        {
            if hashes.get("workload") != Some(snapshot) {
                return Err(Error::Invalid("workload changed before compilation"));
            }
            for (name, input) in &artifacts {
                if hashes[name] != file_digest(input)? {
                    return Err(Error::Invalid("capture inputs changed during compilation"));
                }
            }
            let mut compiled = BTreeMap::new();
            for (name, artifact) in runtime.compiled_artifacts() {
                compiled.insert(name, file_digest(&artifact)?);
            }
            timing["compiled_artifacts_sha256"] = json!(compiled);
            timing["cache"] = json!(runtime.cache_status);
            timing["compiled_source_sha256"] = json!(snapshot);
        }
        if let Backend::Probe(probe) = &backend
            && let Some(entry) = &probe.compiled_entry
        {
            for (role, path) in &artifacts {
                if hashes[role] != file_digest(path)? {
                    return Err(Error::Invalid("probe inputs changed during compilation"));
                }
            }
            timing["compiled_artifacts_sha256"] = json!({"entry":file_digest(entry)?});
            timing["compiled_source_sha256"] = json!(hashes["workload"]);
        }
        if let Backend::Native(native) = &mut backend {
            native.stop = stop.clone();
        }
        let custom_schemas = dispatched
            .arguments
            .get("schemas")
            .or_else(|| dispatched.arguments["measurement"].get("custom_schemas"))
            .map(hunin_core::records::CustomSchemas::parse)
            .transpose()?
            .unwrap_or_default();
        backend.configure_custom(&custom_schemas)?;
        check_cancelled(&stop)?;
        let spawning = Instant::now();
        timing["preparation_ms"] = json!((spawning - preparing).as_millis());
        preparation.process = Some(
            hunin_platforms::process::control::spawn_prepared_with_environment(
                backend.launch(),
                hunin_platforms::process::control::OwnedScope::ProcessGroup,
                dispatched.arguments.get("measurement").is_none()
                    && !backend.launch().environment.contains_key("HUNIN_PROJECT"),
            )?,
        );
        let process = preparation.process.as_mut().expect("launched process");
        let gate = await_readiness(process, &stop, spawning)?;
        timing["startup_ms"] = json!(gate.startup.saturating_duration_since(spawning).as_millis());
        if let Some(start) = process.startup_at() {
            timing["collector_setup_ms"] =
                json!(gate.ready.saturating_duration_since(start).as_millis());
        }
        check_cancelled(&stop)?;
        let (instances, mut warnings, population) = backend.instances(process.id())?;
        let prefix = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(
                &json!({"caller":request.caller,"id":request.id})
            )?)
        );
        let resources = preparation.register_resources(
            &project,
            instances,
            backend.owns_resources(),
            &prefix,
            &mut warnings,
        )?;
        let target = resources
            .first()
            .ok_or(Error::Invalid("capture has no readable primary target"))?
            .target
            .clone();
        check_cancelled(&stop)?;
        let (mut definition, initial_records) =
            backend.arm(&format!("code-{prefix}"), &target, &resources[0].instance)?;
        let metadata = definition
            .metadata
            .as_object_mut()
            .ok_or(Error::Invalid("source metadata must be an object"))?;
        metadata.insert(
            "preparation_artifacts".into(),
            json!({
                "sha256": hashes,
                "meaning": "input snapshots before preparation and target launch"
            }),
        );
        metadata.insert("preparation".into(), timing.clone());
        metadata.insert("resource_population".into(), population);
        if !custom_schemas.is_empty() {
            definition = definition.with_custom_schemas(custom_schemas.clone())?;
        }
        let code = preparation.register(&project, definition)?;
        if let Some(mut records) = initial_records {
            publish_spool(&code, &mut records, &[], "initial", stop.as_deref())?;
        }
        check_cancelled(&stop)?;
        gate.check_registration(Instant::now())?;
        timing["registration_ms"] = json!(gate.ready.elapsed().as_millis());
        let basis = match backend {
            Backend::Probe(_) => {
                "sdk helper waiting for release; workload instrumentation starts inside the run"
            }
            Backend::Native(_) => "target held and native collector armed before work release",
            _ => "helper acknowledged setup and sources registered before work release",
        };
        code.ready(json!({
            "basis": basis, "preparation": timing,
            "scope": "declared source population; child stream schemas can become available at stop"
        }))?;
        check_cancelled(&stop)?;
        preparation.published = true;
        Ok(Capture {
            timing,
            grant,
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

impl Preparation<'_> {
    // enroll the source in rollback before any record or readiness write can fail.
    fn register(
        &mut self,
        project: &Project,
        definition: SourceDefinition,
    ) -> Result<SourceHandle, Error> {
        let source = project.register_capture_source(
            &self.dispatch.run,
            definition,
            &self.dispatch.request,
        )?;
        self.sources.push(source.clone());
        Ok(source)
    }

    fn register_resources(
        &mut self,
        project: &Project,
        instances: Vec<ProcessInstance>,
        owned: bool,
        prefix: &str,
        warnings: &mut Vec<String>,
    ) -> Result<Vec<ProcessResources>, Error> {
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
            let identifier = |role: &str| {
                if index == 0 {
                    format!("{role}-{prefix}")
                } else {
                    format!("{role}-{prefix}-{}", instance.pid)
                }
            };
            let target = project.register_target(
                &self.dispatch.run,
                &identifier("target"),
                serde_json::to_value(&instance)?,
                owned,
            )?;
            let definition = hunin_platforms::recording::resource_definition(
                &identifier("resources"),
                target.clone(),
                &first,
            );
            let source = self.register(project, definition)?;
            source.append(&[first.to_record("0", &target.id)?])?;
            source.ready(json!({
                "first_acquisition": first.acquired,
                "scope": "one process instance, all threads, excluding children"
            }))?;
            resources.push(ProcessResources::new(target, instance, source, first));
        }
        Ok(resources)
    }
}

const STARTUP: Duration = Duration::from_secs(60);
const READINESS: Duration = Duration::from_secs(10);

struct Gate {
    startup: Instant,
    ready: Instant,
}
impl Gate {
    fn validate(spawning: Instant, start: Option<Instant>, ready: Instant) -> Result<Self, Error> {
        // a single marker is a release gate, not evidence of a profiler.
        let startup = start.unwrap_or(ready);
        if startup > spawning + STARTUP {
            return Err(Error::Invalid("runtime startup deadline exceeded"));
        }
        if ready > startup + READINESS {
            return Err(Error::Invalid("source readiness deadline exceeded"));
        }
        Ok(Self { startup, ready })
    }

    fn check_registration(&self, now: Instant) -> Result<(), Error> {
        if now > self.ready + READINESS {
            return Err(Error::Invalid("source registration deadline exceeded"));
        }
        Ok(())
    }
}

fn await_readiness(
    process: &mut PreparedProcess,
    stop: &Option<Arc<AtomicBool>>,
    spawning: Instant,
) -> Result<Gate, Error> {
    let startup_deadline = spawning + STARTUP;
    wait_for_gate(stop, startup_deadline, |wait| process.await_start(wait))?;
    let deadline = process
        .startup_at()
        .map_or(startup_deadline, |at| at + READINESS);
    let result = wait_for_gate(stop, deadline, |wait| process.await_ready(wait));
    if process.startup_at().is_none()
        && matches!(
            result,
            Err(Error::Execution(
                hunin_core::execution::ExecutionError::Deadline(_)
            ))
        )
    {
        return Err(Error::Invalid("runtime startup deadline exceeded"));
    }
    result?;
    Gate::validate(
        spawning,
        process.startup_at(),
        process.ready_at().expect("acknowledged release gate"),
    )
}

fn wait_for_gate(
    stop: &Option<Arc<AtomicBool>>,
    ready_by: Instant,
    mut wait_for: impl FnMut(Duration) -> Result<(), hunin_core::execution::ExecutionError>,
) -> Result<(), Error> {
    loop {
        check_cancelled(stop)?;
        let remaining = ready_by.saturating_duration_since(Instant::now());
        let wait = if stop.is_some() {
            remaining.min(Duration::from_millis(50))
        } else {
            remaining
        };
        match wait_for(wait) {
            Err(hunin_core::execution::ExecutionError::Deadline(_)) if wait < remaining => {
                continue;
            }
            result => {
                result?;
                break;
            }
        }
    }
    check_cancelled(stop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_and_profiler_have_independent_absolute_deadlines() {
        let t = Instant::now();
        let cold = t + Duration::from_millis(34700);
        let ready = cold + READINESS;
        let gate = Gate::validate(t, Some(cold), ready).unwrap();
        assert!(gate.check_registration(ready + READINESS).is_ok());
        assert!(
            gate.check_registration(ready + READINESS + Duration::from_millis(1))
                .is_err()
        );
        assert!(Gate::validate(t, Some(cold), ready + Duration::from_millis(1)).is_err());
        assert!(Gate::validate(t, None, cold).is_ok());
        let late = t + STARTUP + Duration::from_millis(1);
        assert!(Gate::validate(t, None, late).is_err());
        assert!(Gate::validate(t, Some(late), late).is_err());
    }

    #[test]
    fn cancellation_interrupts_the_startup_wait_without_retrying() {
        let cancelled = Arc::new(AtomicBool::new(false));
        let mut polls = 0;
        let result = wait_for_gate(&Some(cancelled.clone()), Instant::now() + STARTUP, |wait| {
            polls += 1;
            assert!(wait <= Duration::from_millis(50));
            cancelled.store(true, std::sync::atomic::Ordering::Release);
            Err(hunin_core::execution::ExecutionError::Deadline("waiting"))
        });
        assert!(matches!(
            result,
            Err(Error::Invalid("owner cancelled measurement"))
        ));
        assert_eq!(polls, 1);
    }
}
