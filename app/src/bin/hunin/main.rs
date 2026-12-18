#[path = "../common/mod.rs"]
mod common;
use hunin_app::{
    direct::NativeCommand,
    probe::{Collector, ProbePlan, read},
};
use hunin_core::{
    control::Controller,
    project::{Project, ProjectBinding},
    query::{CatalogCursor, Continuation, Query, QueryLimits},
};
use hunin_runtimes::sdk;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{cell::RefCell, env, fs, path::PathBuf, sync::mpsc, thread};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const USAGE: &str =
    "hunin sdk LANGUAGE NEW_DIRECTORY | hunin mcp [CONFIG.json] | hunin run CONFIG.json INPUT";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    data_root: PathBuf,
    project: String,
    probe: Plan,
}
#[derive(Deserialize)]
#[serde(untagged)]
enum Plan {
    Sdk(Box<ProbePlan>),
    Native(NativeCommand),
}

struct Server {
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
    fn open(path: PathBuf) -> Result<Self> {
        let config: Config = serde_json::from_slice(&fs::read(path)?)?;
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

    fn execute(&self, name: &str, args: Value) -> Result<Value> {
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
impl common::Tools for Server {
    fn list(&self) -> Vec<Value> {
        let tool = |name: &str, description: &str, properties: Value, required: &[&str]| json!({"name":name,"description":description,"inputSchema":{"type":"object","properties":properties,"required":required,"additionalProperties":false}});
        let key = json!({"project":{"type":"object"},"request_id":{"type":"string","pattern":"^[0-9a-f]{32}$"}});
        let mut start = key.clone();
        start["input"] = json!({"type":"string","minLength":1,"maxLength":256});
        if matches!(self.plan, Plan::Native(_)) {
            start["wait_for_profile"] = json!({"type":"boolean","default":true,"description":"false returns application status before import. recover the finished profile with request."});
        }
        if let Plan::Sdk(plan) = &self.plan {
            start["collector"] = json!({"type":"string","enum":plan.collectors(),"description":"Optional. Use prepare for scope and costs. Keep timing controls on metrics."});
            if plan.collectors().iter().any(|c| *c != Collector::Metrics) {
                start["function"] = json!({"type":"string","minLength":1,"maxLength":256,"description":"Exact observed name to check for presence. Required for monitor."});
            }
        }
        vec![
            tool(
                "prepare",
                "get the configured trusted probe, store binding and a fresh request_id. no execution.",
                json!({}),
                &[],
            ),
            tool(
                "measure",
                "run the configured probe. use prepare first. input labels the dataset. reuse the same arguments only to retry.",
                start,
                &["project", "request_id", "input"],
            ),
            tool(
                "request",
                "recover a prior measurement by its prepared identity.",
                key,
                &["project", "request_id"],
            ),
            tool(
                "measurements",
                "read a native launch result or SDK events. filter SDK events by name or pass next as cursor. use records for native samples.",
                json!({"run":{"type":"string"},"name":{"type":"string"},"cursor":{"type":"object"}}),
                &["run"],
            ),
            tool(
                "sources",
                "list resource, instrumentation and enabled profile sources for a run. pass continuation as cursor.",
                json!({"run":{"type":"string"},"cursor":{"type":"object"}}),
                &["run"],
            ),
            tool(
                "records",
                "read records by source and optional schema from sources. pass continuation as cursor.",
                json!({"run":{"type":"string"},"source":{"type":"string"},"schema":{"type":"string"},"cursor":{"type":"object"}}),
                &["run", "source"],
            ),
            tool(
                "runs",
                "find runs after a restart. pass continuation as cursor.",
                json!({"cursor":{"type":"object"}}),
                &[],
            ),
        ]
    }
    fn call(&self, name: &str, args: Value) -> Value {
        let request_id = args["request_id"].clone();
        let mut body = self
            .execute(name, args)
            .unwrap_or_else(|e| json!({"error":e.to_string(),"request_id":request_id}));
        if body.to_string().len() > 256 * 1024 {
            body = json!({"error":"result exceeds 256 KiB","run":body["run"]});
        }
        let failed = body.get("error").is_some()
            || body["collection_complete"] == false
            || body["application_success"] == false
            || matches!(
                body["state"].as_str(),
                Some("failed" | "uncertain" | "cancelled")
            );
        json!({"isError":failed,"structuredContent":body,"content":[{"type":"text","text":body.to_string()}]})
    }
}
fn main() -> Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["sdk", language, dir] => sdk::scaffold(language, std::path::Path::new(dir))?,
        ["__hunin_owner", path] => hunin_app::sidecar::owner(path.as_ref())?,
        ["mcp", ..] if args.len() <= 2 => {
            let path = if let Some(path) = args.get(1) {
                PathBuf::from(path)
            } else {
                common::config()?
            };
            if fs::read(&path)
                .ok()
                .and_then(|v| hunin_core::knowledge::parse(&v).ok())
                .is_some_and(|v| v.get("probe").is_some())
            {
                common::serve(Server::open(path)?)?
            } else {
                common::serve(hunin_app::sidecar::Server(path))?
            }
        }
        ["run", path, input] => {
            let server = Server::open(path.into())?;
            let prepared = server.execute("prepare", json!({}))?;
            let args = json!({
                "project": prepared["project"],
                "request_id": prepared["request_id"],
                "input": input
            });
            eprintln!("{args}");
            let result = server.execute("measure", args)?;
            println!("{result}");
            if result["state"] != "succeeded" {
                return Err("probe failed or collection incomplete".into());
            }
        }
        ["--help"] | [] => print!("{}", include_str!("help.txt")),
        ["--version"] => println!("hunin {}", env!("CARGO_PKG_VERSION")),
        _ => return Err(USAGE.into()),
    }
    Ok(())
}
