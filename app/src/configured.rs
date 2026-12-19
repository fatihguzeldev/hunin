//! a single probe configured locally, shared by terminal and stdio clients.

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
use crate::{
    direct::NativeCommand,
    probe::{Collector, ProbePlan, read},
};
use hunin_core::{
    control::Controller,
    project::{Project, ProjectBinding},
    query::{CatalogCursor, Continuation, Query, QueryLimits},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    fs,
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
};
#[derive(Deserialize)]
#[serde(
    tag = "name",
    content = "args",
    rename_all = "snake_case",
    deny_unknown_fields
)]
enum Tool {
    Prepare {},
    Measure {
        project: ProjectBinding,
        request_id: String,
        input: String,
        wait_for_profile: Option<bool>,
        collector: Option<Collector>,
        function: Option<String>,
    },
    Request {
        project: ProjectBinding,
        request_id: String,
    },
    Measurements {
        run: String,
        name: Option<String>,
        cursor: Option<Box<Continuation>>,
    },
    Sources {
        run: String,
        cursor: Option<CatalogCursor>,
    },
    Records {
        run: String,
        source: String,
        schema: Option<String>,
        cursor: Option<Box<Continuation>>,
    },
    Runs {
        cursor: Option<CatalogCursor>,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    data_root: PathBuf,
    project: String,
    probe: Plan,
}
#[derive(Deserialize)]
#[serde(untagged)]
pub enum Plan {
    Sdk(Box<ProbePlan>),
    Native(NativeCommand),
}

pub struct Server {
    project: Project,
    plan: Plan,
    finalizer: RefCell<Option<thread::JoinHandle<()>>>,
}

impl Drop for Server {
    fn drop(&mut self) {
        if let Some(job) = self.finalizer.take() {
            let _ = job.join();
        }
    }
}

impl Server {
    pub fn plan(&self) -> &Plan {
        &self.plan
    }
    pub fn configured(path: &Path) -> Result<Option<Self>> {
        let Ok(bytes) = fs::read(path) else {
            return Ok(None);
        };
        if !hunin_core::knowledge::parse(&bytes).is_ok_and(|v| v.get("probe").is_some()) {
            return Ok(None);
        }
        Self::open(&bytes).map(Some)
    }

    pub fn open(bytes: &[u8]) -> Result<Self> {
        let config: Config = serde_json::from_slice(bytes)?;
        if !config.data_root.is_absolute() {
            return Err("expected an absolute data_root".into());
        }
        Ok(Self {
            project: Project::create(config.data_root, &config.project)?,
            plan: config.probe,
            finalizer: RefCell::default(),
        })
    }

    // one worker per host. reads stay available during import. a subsequent
    // measurement waits for the previous owner to publish and clean up.
    fn early_exit(
        &self,
        plan: NativeCommand,
        binding: ProjectBinding,
        id: String,
        input: String,
    ) -> Result<Value> {
        let project = self.project.clone();
        let (send, receive) = mpsc::channel::<std::result::Result<Value, String>>();
        let job = thread::Builder::new()
            .name("native-command".into())
            .spawn(move || {
                let mut notified = false;
                let result = plan.measure_with_exit(&project, binding, id, input, |status| {
                    notified = true;
                    let _ = send.send(Ok(status));
                });
                if !notified {
                    let reply = result.and_then(|o| read(&project, &o.run.id, None, None));
                    let _ = send.send(reply.map_err(|e| e.to_string()));
                }
            })?;
        self.finalizer.replace(Some(job));
        Ok(receive.recv()??)
    }

    pub fn execute(&self, name: &str, args: Value) -> Result<Value> {
        let tool: Tool = serde_json::from_value(json!({"name":name,"args":args}))?;
        let project = &self.project;
        Ok(match tool {
            Tool::Prepare {} => {
                let probe = match &self.plan {
                    Plan::Sdk(plan) => json!(plan),
                    Plan::Native(plan) => {
                        json!({"language":plan.language,"executable":plan.executable,
                        "profile":true,"scope":"native command, root process only","timeout_ms":plan.timeout_ms})
                    }
                };
                let mut prepared = json!({"project":project.binding(),"request_id":Project::new_id()?,"probe":probe});
                if let Plan::Sdk(plan) = &self.plan {
                    prepared["default_collector"] = json!(plan.default_collector()?);
                    prepared["collectors"] = json!(
                        plan.collectors()
                            .iter()
                            .map(|c| c.describe())
                            .collect::<Vec<_>>()
                    );
                }
                prepared
            }
            Tool::Measure {
                project: binding,
                request_id,
                input,
                wait_for_profile,
                collector,
                function,
            } => {
                if matches!(self.plan, Plan::Native(_))
                    && (collector.is_some() || function.is_some())
                {
                    return Err("collector and function are SDK options".into());
                }
                if let Some(job) = self.finalizer.take() {
                    job.join()
                        .map_err(|_| "native finalizer interrupted, check the previous request")?;
                }
                if wait_for_profile == Some(false) {
                    let Plan::Native(plan) = &self.plan else {
                        return Err("early exit requires a native command".into());
                    };
                    return self.early_exit(plan.clone(), binding, request_id, input);
                }
                let outcome = match &self.plan {
                    Plan::Sdk(plan) => {
                        plan.measure_with(project, binding, request_id, input, collector, function)?
                    }
                    Plan::Native(plan) => plan.measure(project, binding, request_id, input)?,
                };
                read(project, &outcome.run.id, None, None)?
            }
            Tool::Request {
                project: binding,
                request_id,
            } => {
                project.check_binding(&binding)?;
                let outcome = Controller::new(project.clone()).lookup_request(&request_id)?;
                read(project, &outcome.run.id, None, None)?
            }
            Tool::Measurements { run, name, cursor } => {
                read(project, &run, name.as_deref(), cursor.as_deref())?
            }
            Tool::Sources { run, cursor } => json!(project.sources(
                &project.reference(run),
                QueryLimits {
                    max_rows: 12,
                    max_bytes: 96 * 1024
                },
                cursor.as_ref()
            )?),
            Tool::Records {
                run,
                source,
                schema,
                cursor,
            } => {
                let mut query = Query::new(project.reference(run));
                project.source(&query.run, &source)?;
                query.source = Some(source);
                query.schema = schema;
                json!(project.query(
                    &query,
                    QueryLimits {
                        max_rows: 32,
                        max_bytes: 96 * 1024
                    },
                    cursor.as_deref()
                )?)
            }
            Tool::Runs { cursor } => json!(project.all_runs(
                QueryLimits {
                    max_rows: 20,
                    max_bytes: 64 * 1024
                },
                cursor.as_ref()
            )?),
        })
    }
}
