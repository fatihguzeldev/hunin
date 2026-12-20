//! the host binds a trusted workload. a request selects measurement inputs,
//! never a command. retries resolve before touching any runtime or probe files.
mod collector;
pub use collector::Collector;

use crate::{Error, capture::prepare_capture};
use hunin_core::{
    control::{
        Controller, Investigation, NewRun, RequestOutcome, RunIntent, RunRequest, Submission,
    },
    project::{Project, ProjectBinding},
    query::{Continuation, FieldFilter, Query, QueryLimits},
    records::{CustomSchemas, SourceDefinition},
};
use hunin_runtimes::{
    browser::BrowserKind,
    sdk::{self, Runtime},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{path::PathBuf, time::Duration};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Browser {
    pub kind: BrowserKind,
    pub executable: PathBuf,
    pub driver: Option<PathBuf>,
    #[cfg(target_os = "macos")]
    #[serde(default)]
    pub safari_scripts: Vec<PathBuf>,
    #[cfg(target_os = "macos")]
    pub babel_root: Option<PathBuf>,
    #[cfg(target_os = "macos")]
    pub babel_node: Option<PathBuf>,
}

impl Browser {
    pub(crate) fn files(&self) -> impl Iterator<Item = &PathBuf> {
        let files = std::iter::once(&self.executable).chain(&self.driver);
        #[cfg(target_os = "macos")]
        let files = files.chain(&self.babel_node).chain(&self.safari_scripts);
        files
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProbePlan {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<Box<hunin_runtimes::context::Context>>,
    pub browser: Option<Browser>,
    pub runtime: Runtime,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub xdebug_extension: Option<PathBuf>,
    #[serde(default)]
    pub profile: bool,
    pub executable: PathBuf,
    pub workload: PathBuf,
}

/// trusted host observations for a one-off probe. paths and environment are not
/// retained as evidence of build or fixture identity.
pub struct ProbeInput {
    pub input: String,
    pub collector: Option<Collector>,
    pub function: Option<String>,
    pub selectors: Vec<Value>,
    pub verified: std::collections::BTreeMap<String, Value>,
}

impl ProbePlan {
    pub fn measure(
        &self,
        project: &Project,
        binding: ProjectBinding,
        request_id: String,
        input: String,
    ) -> Result<RequestOutcome, Error> {
        self.measure_with(project, binding, request_id, input, None, None)
    }

    pub fn measure_with(
        &self,
        project: &Project,
        binding: ProjectBinding,
        request_id: String,
        input: String,
        requested: Option<Collector>,
        function: Option<String>,
    ) -> Result<RequestOutcome, Error> {
        self.measure_input(
            project,
            binding,
            request_id,
            ProbeInput {
                input,
                collector: requested,
                function,
                selectors: vec![],
                verified: Default::default(),
            },
        )
    }

    pub fn measure_input(
        &self,
        project: &Project,
        binding: ProjectBinding,
        request_id: String,
        observation: ProbeInput,
    ) -> Result<RequestOutcome, Error> {
        self.measure_custom(project, binding, request_id, observation, Value::Null)
    }

    /// validate declarations before accepting the request or preparing a process.
    pub fn validate_schemas(
        &self,
        collector: Collector,
        schemas: &Value,
    ) -> Result<CustomSchemas, Error> {
        #[cfg(target_os = "macos")]
        if self
            .browser
            .as_ref()
            .is_some_and(|browser| browser.kind == BrowserKind::Safari)
        {
            return Err(Error::Invalid(
                "inline SDK probes are unsupported on Safari",
            ));
        }
        let schemas = CustomSchemas::parse(schemas)?;
        SourceDefinition {
            id: "probe".into(),
            target: None,
            schemas: self.schemas(collector, true),
            clocks: vec![],
            interpretation: "sdk-v1".into(),
            metadata: json!({}),
        }
        .with_custom_schemas(schemas.clone())?;
        Ok(schemas)
    }

    pub fn measure_custom(
        &self,
        project: &Project,
        binding: ProjectBinding,
        request_id: String,
        observation: ProbeInput,
        intent: Value,
    ) -> Result<RequestOutcome, Error> {
        if intent["release"] == "manual" {
            return Err(Error::Invalid(
                "manual release requires a live control owner",
            ));
        }
        let collector = self.select(observation.collector, observation.function.as_deref())?;
        let function = observation.function.clone();
        let accepted = self.submit_custom(project, binding, request_id, observation, intent)?;
        if !accepted.newly_accepted {
            return Ok(accepted.outcome);
        }
        let controller = Controller::new(project.clone());
        let dispatched = controller.dispatch(&accepted.outcome.request)?;
        self.execute(
            project,
            &controller,
            &dispatched,
            None,
            collector,
            function.as_deref(),
        )
    }

    pub(crate) fn submit_custom(
        &self,
        project: &Project,
        binding: ProjectBinding,
        request_id: String,
        observation: ProbeInput,
        intent: Value,
    ) -> Result<hunin_core::control::AcceptedRequest, Error> {
        let controller = Controller::new(project.clone());
        let intent = self.launch_intent(project, observation, intent)?;
        let submission = controller.submit(RunRequest {
            project: binding,
            request_id: Some(request_id),
            intent,
        })?;
        let Submission::Accepted(accepted) = submission else {
            unreachable!("request supplied")
        };
        Ok(accepted)
    }

    pub(crate) fn launch_intent(
        &self,
        project: &Project,
        observation: ProbeInput,
        mut intent: Value,
    ) -> Result<RunIntent, Error> {
        let ProbeInput {
            input,
            collector: requested,
            function,
            selectors,
            verified,
        } = observation;
        let collector = self.select(requested, function.as_deref())?;
        if !self.executable.is_absolute()
            || !self.workload.is_absolute()
            || input.trim().is_empty()
            || input.len() > 256
        {
            return Err(Error::Invalid(
                "expected absolute probe paths and a 1..256 byte input identity",
            ));
        }
        if self.runtime == Runtime::Executable
            && self.workload != self.executable
            && self
                .context
                .as_ref()
                .is_none_or(|cx| cx.compiler.as_ref() != Some(&self.executable))
        {
            return Err(Error::Invalid("compiled probe must match its executable"));
        }
        // keep the original request identity for clients which omit both options.
        let mut arguments = json!({
            "sdk":1,"plan":self,"input":input,
            "scope":"one prepared process, resources and project instrumentation"
        });
        if let Some(cx) = &self.context {
            if cx
                .executable
                .as_ref()
                .is_some_and(|p| p != &self.executable)
                || cx
                    .xdebug_extension
                    .as_ref()
                    .is_some_and(|p| Some(p) != self.xdebug_extension.as_ref())
            {
                return Err(Error::Invalid("probe and context use different tools"));
            }
            arguments["plan"] = json!({"runtime":self.runtime,"profile":self.profile});
            if intent.is_null() {
                // a direct host request has no binding or named workspace identity.
                arguments["plan_sha256"] = json!(format!(
                    "{:x}",
                    <sha2::Sha256 as sha2::Digest>::digest(serde_json::to_vec(self)?)
                ));
            }
            arguments["context_sha256"] = json!(crate::inputs::context_digest(cx)?);
        }
        if ["schemas", "quantities", "checks"]
            .iter()
            .any(|k| intent.get(k).is_some())
        {
            crate::measurements::validate_probe_outputs(self, collector, &intent)?;
        }
        if let Some(declarations) = intent.get("schemas") {
            let schemas = self.validate_schemas(collector, declarations)?;
            arguments["schemas"] = schemas.declarations();
            intent["schemas"] = arguments["schemas"].clone();
        }
        if !intent.is_null() {
            if !intent.is_object() {
                return Err(Error::Invalid("expected probe intent object"));
            }
            arguments["intent"] = intent;
        }
        let mut conditions = json!({"input":input,"profile":collector!=Collector::Metrics});
        if let Some(identity) = arguments.get("context_sha256") {
            conditions["context_sha256"] = identity.clone();
        }
        if requested.is_some() || function.is_some() {
            arguments["collector"] = json!(collector);
            arguments["function"] = json!(function);
            conditions["collector"] = json!(collector);
            if collector == Collector::Monitor {
                conditions["function"] = json!(function);
            }
        }
        if selectors.len() > 16 {
            return Err(Error::Invalid("selector limit"));
        }
        for (n, s) in selectors.iter().enumerate() {
            hunin_core::knowledge::retrieval::validate_selector(s)?;
            if selectors[..n].contains(s) {
                return Err(Error::Invalid("duplicate selector"));
            }
        }
        if let Some(subject) = selectors.first() {
            let mut facts = vec![];
            for (key, value) in &verified {
                if !crate::measurements::condition_key(key)
                    || !crate::measurements::condition_value(value)
                    || value.get("sha256").is_none()
                {
                    return Err(Error::Invalid("expected verified file digest"));
                }
                facts.push(json!({"key":key,"value":value,"basis":"observed","source":{"method":"file-sha256/1","role":key}}));
            }
            arguments["selectors"] = json!(selectors);
            conditions["selectors"] = json!(selectors);
            conditions["verified"] = json!(verified);
            arguments["preparation"] =
                json!({"subject":subject,"point":"preparation","facts":facts,"missing":[]});
        } else if !verified.is_empty() {
            return Err(Error::Invalid("observations require a subject"));
        }
        let intent = if let Some(run) = arguments["intent"].get("run") {
            if arguments["intent"].get("investigation").is_some() {
                return Err(Error::Invalid(
                    "existing run cannot select an investigation",
                ));
            }
            RunIntent::Launch {
                run: project.reference(run.as_str().ok_or(Error::Invalid("existing run id"))?),
                arguments,
            }
        } else {
            let investigation = match arguments["intent"].get("investigation") {
                Some(Value::String(id)) => Investigation::Existing(project.reference(id)),
                Some(value) => serde_json::from_value(value.clone())?,
                None => Investigation::New {
                    name: "SDK measurement".into(),
                    metadata: json!({}),
                },
            };
            RunIntent::Capture {
                run: NewRun {
                    investigation,
                    label: Some(input),
                    conditions,
                },
                arguments,
            }
        };
        Ok(intent)
    }

    pub(crate) fn execute(
        &self,
        project: &Project,
        controller: &Controller,
        dispatched: &RequestOutcome,
        stop: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
        collector: Collector,
        function: Option<&str>,
    ) -> Result<RequestOutcome, Error> {
        let mut capture =
            self.prepare_sdk(project, controller, dispatched, stop, collector, function)?;
        capture.release()?;
        Ok(capture
            .finish_for(Duration::from_secs(60), function)?
            .request)
    }

    pub(crate) fn prepare_sdk(
        &self,
        project: &Project,
        controller: &Controller,
        dispatched: &RequestOutcome,
        stop: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
        collector: Collector,
        function: Option<&str>,
    ) -> Result<crate::Capture, Error> {
        if let Some(browser) = &self.browser {
            let plan = crate::BrowserCapturePlan {
                kind: browser.kind,
                browser: browser.executable.clone(),
                node: self.executable.clone(),
                driver: browser.driver.clone(),
                driver_script: None,
                workload: self.workload.clone(),
                conditions: json!({}),
                environment: Default::default(),
                read_paths: vec![],
                write_paths: vec![],
                #[cfg(target_os = "macos")]
                safari_scripts: browser.safari_scripts.clone(),
                #[cfg(target_os = "macos")]
                babel_root: browser.babel_root.clone(),
                #[cfg(target_os = "macos")]
                babel_node: browser.babel_node.clone(),
            };
            return crate::CaptureTarget::Browser(plan).prepare_in(
                project,
                controller,
                dispatched,
                stop,
                self.context.as_deref(),
            );
        }
        let mut artifacts = vec![("workload", self.workload.clone())];
        if self.runtime != Runtime::Executable {
            artifacts.push(("executable", self.executable.clone()));
        }
        if matches!(collector, Collector::Monitor | Collector::Costs)
            && let Some(path) = &self.xdebug_extension
        {
            artifacts.push(("xdebug", path.clone()));
        }
        prepare_capture(
            project.clone(),
            controller,
            dispatched,
            stop.clone(),
            artifacts,
            |area| {
                let backend = self.prepare_runtime(collector, function, area, stop.as_deref())?;
                if let Some(cx) = &self.context
                    && cx.compiler.is_some()
                    && dispatched.arguments["context_sha256"] != crate::inputs::context_digest(cx)?
                {
                    return Err(Error::Invalid("context inputs changed during compilation"));
                }
                Ok(backend)
            },
        )
    }
}

pub fn read(
    project: &Project,
    run: &str,
    name: Option<&str>,
    cursor: Option<&Continuation>,
) -> Result<Value, Error> {
    let reference = project.reference(run);
    let launch = Controller::new(project.clone()).launch_for_run(&reference)?;
    if launch.arguments["native_command"] == 1 {
        if name.is_some() || cursor.is_some() {
            return Err(Error::Invalid("use records to query a native profile"));
        }
        let mut response = launch.result.unwrap_or_else(|| json!({}));
        response["request_id"] = json!(launch.request.id);
        response["run"] = json!(run);
        response["state"] = json!(launch.state);
        response["input"] = launch.arguments["input"].clone();
        response["profile"] = json!(true);
        response["capture_elapsed_ns"] = response["elapsed_ns"].clone();
        response["profile_pending"] = json!(launch.state == "dispatched");
        return Ok(response);
    }
    if launch.arguments["sdk"] != 1 {
        return Err(Error::Invalid("expected an SDK run"));
    }
    let mut response = json!({"request_id":launch.request.id,"run":run,"state":launch.state});
    let Some(result) = launch.result else {
        return Ok(response);
    };
    let Some(source) = result["collection_source"].as_str() else {
        response["failure"] = result;
        return Ok(response);
    };
    let report = project
        .record(
            &serde_json::from_value(result["application_report"].clone())?,
            None,
        )?
        .payload;
    let mut query = Query::new(reference);
    query.source = Some(source.to_owned());
    query.schema = Some("sdk.event".into());
    if let Some(name) = name {
        query.fields.push(FieldFilter {
            name: "name".into(),
            value: json!(name),
        });
    }
    let page = project.query(
        &query,
        QueryLimits {
            max_rows: 64,
            max_bytes: 64 * 1024,
        },
        cursor,
    )?;
    let mut events = vec![];
    for entry in page.records {
        let record = match entry.record {
            Some(record) => record,
            None => project.record(&entry.reference, Some(page.revision))?,
        };
        events.push(json!({"id":record.id,"measurement":record.payload}));
    }
    response["report"] = json!({
        "outcome":report["outcome"],"output":report["output"],
        "events":report["events"],"duration_ns":report["duration_ns"],
        "dropped":report["dropped"],
    });
    response["profile"] = match launch.arguments["collector"].as_str() {
        Some(mode) => json!(mode != "metrics"),
        None => launch.arguments["plan"]["profile"].clone(),
    };
    if let Some(quality) = result.get("evidence_quality") {
        response["collector"] = quality["collector"].clone();
        response["evidence_quality"] = quality.clone();
    }
    if let Some(custom) = result.get("custom") {
        response["custom"] = custom.clone();
    }
    response["input"] = launch.arguments["input"].clone();
    response["source"] = json!(source);
    for key in [
        "cpu_ns",
        "cpu_scope",
        "elapsed_scope",
        "controller_elapsed_ns",
        "warnings",
    ] {
        response[key] = result[key].clone();
    }
    response["preparation"] = result["preparation"].clone();
    response["finalization_ms"] = result["finalization_ms"].clone();
    response["capture_elapsed_ns"] = result["elapsed_ns"].clone();
    response["collection_complete"] = result["collection_complete"].clone();
    response["application_success"] = result["application_success"].clone();
    response["events"] = json!(events);
    response["next"] = json!(page.continuation);
    Ok(response)
}
