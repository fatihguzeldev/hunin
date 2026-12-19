use super::{Binding, Host, Plan, Result, decoder::IMPORT_TIMEOUT, ensure};
use crate::{
    CapturePlan, Error,
    capture::{Backend, prepare_capture},
    knowledge::artifact::artifact_bytes,
    measurements::{finish_launch, owner::Background},
    probe::Collector,
};
use hunin_core::{
    control::{
        Controller, Investigation, NewRun, RequestOutcome, RunIntent, RunRequest, Submission,
    },
    project::Error as CoreError,
};
use serde::Serialize;
use serde_json::{Value, json};
use std::time::Duration;

#[derive(Serialize)]
pub struct Invocation {
    pub definition: Value,
    pub case: String,
    pub binding_revision: String,
    pub investigation: Investigation,
    pub artifact: Option<Value>,
}

impl Host<'_> {
    pub fn invoke(&self, id: &str, request: &Invocation) -> Result<RequestOutcome> {
        let output = self.run(id, request, None)?;
        self.store
            .authorize(&json!({"kind":"run","id":output.run.id}))?;
        Ok(output)
    }

    pub(in crate::measurements) fn run(
        &self,
        id: &str,
        request: &Invocation,
        owner: Option<&Background>,
    ) -> Result<RequestOutcome> {
        self.check()?;
        let project = self.store.project();
        let key = json!({"kind":"request","id":id});
        self.store.authorize(&key)?;
        self.store.authorize(&request.definition)?;
        if let Some(artifact) = &request.artifact {
            self.store.authorize(artifact)?;
        }
        if let Investigation::Existing(home) = &request.investigation {
            self.store
                .authorize(&json!({"kind":"investigation","id":home.id}))?;
        }
        let controller = Controller::new(project.clone());
        let replay = || -> Result<Option<RequestOutcome>> {
            match controller.lookup_request(id) {
                Ok(prior)
                    if prior.arguments["measurement"]["intent"] == json!(request)
                        && prior.arguments["measurement"]["background"] == owner.is_some() =>
                {
                    self.store
                        .authorize(&json!({"kind":"run","id":prior.run.id}))?;
                    Ok(Some(prior))
                }
                Ok(_) => Err(CoreError::Conflict("different measurement intent".into()).into()),
                Err(CoreError::NotFound(_)) => Ok(None),
                Err(e) => Err(e.into()),
            }
        };
        if let Some(prior) = replay()? {
            return Ok(prior);
        }
        let prepare = || -> Result<_> {
            ensure(self.execute, "execution denied")?;
            let b = self.binding(&request.definition, &request.case)?;
            ensure(b.revision() == request.binding_revision, "stale binding")?;
            b.verify()?;
            let input = match (&b.grant.plan, &request.artifact) {
                (Plan::Import(decoder), Some(reference)) => {
                    ensure(self.artifact == Some(reference), "unauthorized artifact")?;
                    self.store.authorize(reference)?;
                    let body = self.store.resolve(reference)?;
                    ensure(body["body"]["format"] == decoder.format, "artifact format")?;
                    Some((
                        artifact_bytes(self.store, reference)?,
                        body["body"]["mode"] == "retained",
                    ))
                }
                (Plan::Import(_), None) | (_, Some(_)) => {
                    return Err(Error::Invalid("import requires exactly one artifact"));
                }
                _ => None,
            };
            Ok((b, input))
        };
        let (b, input) = match prepare() {
            Ok(v) => v,
            Err(e) => return replay()?.ok_or(e),
        };
        let mut arguments = b.arguments(request);
        arguments["measurement"]["background"] = json!(owner.is_some());
        let conditions = arguments["measurement"]["conditions"].clone();
        self.store.authorize(&key)?;
        let submission = controller.submit(RunRequest {
            project: self.project.clone(),
            request_id: Some(id.into()),
            intent: RunIntent::Capture {
                run: NewRun {
                    investigation: request.investigation.clone(),
                    label: Some(request.case.clone()),
                    conditions,
                },
                arguments,
            },
        })?;
        let Submission::Accepted(accepted) = submission else {
            unreachable!("request supplied")
        };
        if !accepted.newly_accepted {
            return Ok(accepted.outcome);
        }
        let run_ref = json!({"kind":"run","id":accepted.outcome.run.id});
        let authorized = self.store.authorize(&run_ref);
        let stop = owner
            .filter(|_| authorized.is_ok())
            .map(|owner| owner.accept(&accepted.outcome));
        let dispatched = controller.dispatch(&accepted.outcome.request)?;
        if authorized.is_err()
            || self.store.authorize(&key).is_err()
            || request
                .artifact
                .as_ref()
                .is_some_and(|r| self.store.authorize(r).is_err())
            || b.verify().is_err()
        {
            return finish_launch(
                &controller,
                &dispatched,
                false,
                json!({"reason":"binding changed before execution","collection_complete":false,"cleanup_pending":false}),
            );
        }
        if controller.lookup(&dispatched.request)?.state != "dispatched" {
            return finish_launch(
                &controller,
                &dispatched,
                false,
                json!({"reason":"launch fenced before execution","collection_complete":false,"cleanup_pending":false}),
            );
        }
        match &b.grant.plan {
            Plan::Probe(plan) => {
                let driver = &b.descriptor["driver"];
                let mode = if driver["kind"] == "capture" {
                    Collector::Browser
                } else {
                    serde_json::from_value(driver["collector"].clone())?
                };
                plan.execute(
                    project,
                    &controller,
                    &dispatched,
                    stop,
                    mode,
                    driver["function"].as_str(),
                )
            }
            Plan::Native(plan) => plan.execute(project, &controller, &dispatched, stop, |_| {}),
            Plan::Capture {
                runtime,
                executable,
                workload,
                xdebug_extension,
            } => {
                let plan = CapturePlan {
                    request: dispatched.request.clone(),
                    run: dispatched.run.clone(),
                    runtime: runtime.to_owned(),
                    executable: executable.clone(),
                    workload: workload.clone(),
                    conditions: json!({}),
                    environment: Default::default(),
                    read_paths: vec![],
                    write_paths: vec![],
                    xdebug_extension: xdebug_extension.clone(),
                };
                let mut paths = vec![
                    ("executable", executable.clone()),
                    ("workload", workload.clone()),
                ];
                if let Some(p) = xdebug_extension {
                    paths.push(("xdebug", p.clone()));
                }
                let mut capture = prepare_capture(
                    project.clone(),
                    &controller,
                    &dispatched,
                    stop.clone(),
                    paths,
                    |area| Backend::project_runtime(project, &plan, area, None, stop),
                )?;
                capture.release()?;
                Ok(capture.finish(Duration::from_secs(60))?.request)
            }
            Plan::Import(decoder) => decoder.import(
                project,
                &controller,
                &dispatched,
                input.unwrap(),
                &stop,
                IMPORT_TIMEOUT,
            ),
        }
    }
}

impl Binding {
    fn arguments(&self, request: &Invocation) -> Value {
        let mut measurement = self.descriptor.clone();
        measurement["intent"] = json!(request);
        measurement["definition"] = request.definition.clone();
        let facts:Vec<Value>=measurement["conditions"].as_object().unwrap().iter().map(|(key,value)|{
            let mut fact=json!({"key":key,"value":value,"basis":"declared","source":{"declaration":true}});
            if measurement["verified"].get(key).is_some(){
                fact["basis"]=json!("observed");
                fact["source"]=json!({"method":"file-sha256/1","role":key});
            }
            fact
        }).collect();
        measurement["preparation"] = json!({"subject":{"kind":"operation","key":measurement["operation"]},"case":request.case,"definition":request.definition,"point":"preparation","facts":facts,"missing":[]});
        let mut args = match &self.grant.plan {
            Plan::Probe(probe) => {
                json!({"sdk":1,"plan":{"runtime":probe.runtime,"profile":probe.profile},"collector":measurement["driver"]["collector"],"function":measurement["driver"]["function"]})
            }
            Plan::Native(plan) => json!({"native_command":1,"language":plan.language}),
            Plan::Capture { runtime, .. } => json!({"runtime":format!("{runtime:?}")}),
            Plan::Import(_) => json!({"import":1}),
        };
        args["input"] = json!(request.case);
        args["selectors"] = self.entry["selectors"].clone();
        args["measurement"] = measurement;
        args
    }
}
