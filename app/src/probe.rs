//! The host binds a trusted workload. A request selects measurement inputs,
//! never a command. Retries resolve before touching any runtime or probe files.
use crate::{Backend, Error, prepare_capture};
use hunin_core::{
    control::{
        Controller, Investigation, NewRun, RequestOutcome, RunIntent, RunRequest, Submission,
    },
    project::{Project, ProjectBinding},
};
use hunin_runtimes::{
    browser::BrowserKind,
    sdk::{self, Runtime},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{path::PathBuf, time::Duration};

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Browser {
    pub kind: BrowserKind,
    pub executable: PathBuf,
    pub driver: Option<PathBuf>,
    #[serde(default)]
    pub safari_scripts: Vec<PathBuf>,
    pub babel_root: Option<PathBuf>,
    pub babel_node: Option<PathBuf>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProbePlan {
    pub browser: Option<Browser>,
    pub runtime: Runtime,
    #[serde(default)]
    pub profile: bool,
    pub executable: PathBuf,
    pub workload: PathBuf,
}

impl ProbePlan {
    pub fn measure(
        &self,
        project: &Project,
        binding: ProjectBinding,
        request_id: String,
        input: String,
    ) -> Result<RequestOutcome, Error> {
        if !self.executable.is_absolute()
            || !self.workload.is_absolute()
            || input.trim().is_empty()
            || input.len() > 256
        {
            return Err(Error::Invalid(
                "expected absolute probe paths and a 1..256 byte input identity",
            ));
        }
        if self.runtime == Runtime::Executable && self.workload != self.executable {
            return Err(Error::Invalid("compiled probe must match its executable"));
        }
        if self.browser.is_some() && (self.runtime != Runtime::Node || !self.profile) {
            return Err(Error::Invalid(
                "browser capture requires the Node driver and profile=true",
            ));
        }
        if self.profile && !matches!(self.runtime, Runtime::Node | Runtime::Python) {
            return Err(Error::Invalid(
                "SDK profiling supports Node, CPython and browser drivers",
            ));
        }
        let controller = Controller::new(project.clone());
        let submission = controller.submit(RunRequest {
            project: binding,
            request_id: Some(request_id),
            intent: RunIntent::Capture {
                run: NewRun {
                    investigation: Investigation::New {
                        name: "SDK measurement".into(),
                        metadata: json!({}),
                    },
                    label: Some(input.clone()),
                    conditions: json!({"input":input, "profile":self.profile}),
                },
                arguments: json!({
                    "sdk":1,"plan":self,"input":input,
                    "scope":"one prepared process, resources and project instrumentation"
                }),
            },
        })?;
        let Submission::Accepted(accepted) = submission else {
            unreachable!("request id supplied")
        };
        let outcome = accepted.outcome;
        if !accepted.newly_accepted {
            return Ok(outcome);
        }
        let key = &outcome.request;
        let dispatched = controller.dispatch(key)?;
        let mut artifacts = vec![("workload", self.workload.clone())];
        if self.runtime != Runtime::Executable {
            artifacts.push(("executable", self.executable.clone()));
        }
        if let Some(browser) = &self.browser {
            artifacts.push(("browser", browser.executable.clone()));
            if let Some(driver) = &browser.driver {
                artifacts.push(("driver", driver.clone()));
            }
        }
        let mut capture = prepare_capture(
            project.clone(),
            &controller,
            key,
            &outcome.run,
            dispatched.generation,
            artifacts,
            |area| {
                if let Some(browser) = &self.browser {
                    let mut backend = Backend::browser(
                        &crate::BrowserCapturePlan {
                            request: key.clone(),
                            run: outcome.run.clone(),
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
                            safari_scripts: browser.safari_scripts.clone(),
                            babel_root: browser.babel_root.clone(),
                            babel_node: browser.babel_node.clone(),
                        },
                        area,
                    )?;
                    let Backend::Browser(prepared) = &mut backend else {
                        unreachable!()
                    };
                    prepared.sdk_output = true;
                    return Ok(backend);
                }
                if self.profile {
                    return Ok(Backend::Runtime(sdk::prepare_profile(
                        self.runtime,
                        &self.executable,
                        &self.workload,
                        area,
                    )?));
                }
                Ok(Backend::Probe(sdk::prepare(
                    self.runtime,
                    &self.executable,
                    &self.workload,
                    area,
                )?))
            },
        )?;
        capture.release()?;
        Ok(capture.finish(Duration::from_secs(60))?.request)
    }
}
