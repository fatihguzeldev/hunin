use super::{
    Backend, BeginCapture, BrowserCapturePlan, Capture, NativeCapturePlan, prepare_capture,
};
use crate::Error;
use hunin_core::{
    control::{Controller, RequestId, RequestOutcome, RunIntent},
    project::{Project, Reference},
};
use hunin_runtimes::RuntimeKind;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, atomic::AtomicBool},
};

pub struct CapturePlan {
    pub request: RequestId,
    pub run: Reference,
    pub target: CaptureTarget,
}

pub enum CaptureTarget {
    Runtime(RuntimeCapturePlan),
    Browser(BrowserCapturePlan),
    Native(NativeCapturePlan),
}

pub struct RuntimeCapturePlan {
    /// working directory and argv for a file executed as __main__.
    pub python_script: Option<(PathBuf, Vec<String>)>,
    pub runtime: RuntimeKind,
    pub executable: PathBuf,
    pub workload: PathBuf,
    pub conditions: Value,
    pub environment: BTreeMap<String, String>,
    pub read_paths: Vec<PathBuf>,
    pub write_paths: Vec<PathBuf>,
    pub xdebug_extension: Option<PathBuf>,
}

pub fn begin(project: Project, plan: CapturePlan) -> Result<BeginCapture, Error> {
    let controller = Controller::new(project.clone());
    if controller.request_key(&plan.request.id)? != plan.request {
        return Err(Error::Invalid("capture request is outside this project"));
    }
    let accepted = controller.submit_known(
        &plan.request.id,
        RunIntent::Launch {
            run: plan.run,
            arguments: plan.target.arguments()?,
        },
    )?;
    if !accepted.newly_accepted {
        return Ok(BeginCapture::Existing(Box::new(accepted.outcome)));
    }
    let dispatched = controller.dispatch(&plan.request)?;
    plan.target
        .prepare(&project, &controller, &dispatched, None)
        .map(|capture| BeginCapture::Started(Box::new(capture)))
}

impl CaptureTarget {
    fn arguments(&self) -> Result<Value, Error> {
        match self {
            Self::Runtime(plan) => {
                if !plan.executable.is_absolute() || !plan.workload.is_absolute() {
                    return Err(Error::Invalid(
                        "capture requires absolute executable and workload paths",
                    ));
                }
                let mut intent = json!({
                    "runtime": format!("{:?}", plan.runtime),
                    "executable": plan.executable,
                    "workload": plan.workload,
                    "conditions": plan.conditions,
                    "environment": plan.environment,
                    "read_paths": plan.read_paths,
                    "write_paths": plan.write_paths,
                    "xdebug_extension": plan.xdebug_extension,
                    "ownership": "new process group or job and its launched descendants"
                });
                if let Some((directory, arguments)) = &plan.python_script {
                    if !matches!(plan.runtime, RuntimeKind::CPython | RuntimeKind::PyPy)
                        || !directory.is_absolute()
                    {
                        return Err(Error::Invalid(
                            "Python script capture needs a Python runtime and an absolute working directory",
                        ));
                    }
                    intent["python_script"] =
                        json!({"working_directory":directory,"arguments":arguments});
                }

                Ok(intent)
            }
            Self::Browser(plan) => {
                if ![&plan.browser, &plan.node, &plan.workload]
                    .iter()
                    .all(|path| path.is_absolute())
                {
                    return Err(Error::Invalid(
                        "browser capture needs absolute executable and workload paths",
                    ));
                }
                let intent = json!({
                    "browser_kind": format!("{:?}", plan.kind),
                    "browser": plan.browser,
                    "node": plan.node,
                    "driver": plan.driver,
                    "driver_script": plan.driver_script,
                    "workload": plan.workload,
                    "conditions": plan.conditions,
                    "environment": plan.environment,
                    "read_paths": plan.read_paths,
                    "write_paths": plan.write_paths,
                    "ownership": "owned observer process group or job; resource scope does not imply page cpu ownership"
                });

                #[cfg(target_os = "macos")]
                if plan.kind == hunin_runtimes::browser::BrowserKind::Safari {
                    let mut intent = intent;
                    intent["safari_scripts"] = json!(plan.safari_scripts);
                    intent["babel_root"] = json!(plan.babel_root);
                    intent["babel_node"] = json!(plan.babel_node);
                    intent["ownership"] = json!(
                        "owned observer process group or job; shared Safari application remains borrowed; resource scope does not imply page cpu ownership"
                    );
                    return Ok(intent);
                } else if !plan.safari_scripts.is_empty()
                    || plan.babel_root.is_some()
                    || plan.babel_node.is_some()
                {
                    return Err(Error::Invalid("Safari instrumentation requires Safari"));
                }
                Ok(intent)
            }
            Self::Native(plan) => plan.arguments(),
        }
    }

    pub(crate) fn prepare(
        self,
        project: &Project,
        controller: &Controller,
        dispatched: &RequestOutcome,
        stop: Option<Arc<AtomicBool>>,
    ) -> Result<Capture, Error> {
        self.prepare_in(project, controller, dispatched, stop, None)
    }

    pub(crate) fn prepare_in(
        self,
        project: &Project,
        controller: &Controller,
        dispatched: &RequestOutcome,
        stop: Option<Arc<AtomicBool>>,
        context: Option<&hunin_runtimes::context::Context>,
    ) -> Result<Capture, Error> {
        let artifacts = match &self {
            Self::Runtime(plan) => {
                let mut artifacts = vec![
                    ("executable", plan.executable.clone()),
                    ("workload", plan.workload.clone()),
                ];
                if let Some(extension) = &plan.xdebug_extension {
                    artifacts.push(("xdebug", extension.clone()));
                }
                artifacts
            }
            Self::Browser(plan) => {
                let mut artifacts = vec![
                    ("browser", plan.browser.clone()),
                    ("node", plan.node.clone()),
                    ("workload", plan.workload.clone()),
                ];
                if let Some(driver) = &plan.driver {
                    artifacts.push(("browser_driver", driver.clone()));
                }
                if let Some(driver) = &plan.driver_script {
                    artifacts.push(("agent_driver", driver.clone()));
                }
                artifacts
            }
            Self::Native(plan) => plan.artifacts(),
        };
        prepare_capture(
            project.clone(),
            controller,
            dispatched,
            stop.clone(),
            artifacts,
            |area| match self {
                Self::Runtime(plan) => {
                    let mut backend = Backend::project_runtime(project, &plan, area, stop)?;
                    if let Some(cx) = context {
                        let launch = backend.apply_context(cx)?;
                        use hunin_runtimes::{RuntimeKind as K, sdk::Runtime as R};
                        let rt = match plan.runtime {
                            K::CPython => Some(R::Python),
                            K::PyPy => Some(R::Pypy),
                            K::Node => Some(R::Node),
                            K::Deno => Some(R::Deno),
                            K::Bun => Some(R::Bun),
                            K::CRuby => Some(R::Ruby),
                            K::PHP => Some(R::Php),
                            _ => None,
                        };
                        if let Some(rt) = rt {
                            hunin_runtimes::context::loader::configure(cx, rt, launch, area)?;
                        }
                    }
                    Ok(backend)
                }
                Self::Browser(plan) => {
                    let mut backend = Backend::browser(&plan, area, stop.as_deref())?;
                    if let Some(cx) = context {
                        backend.apply_context(cx)?;
                    }
                    if let Backend::Browser(browser) = &mut backend {
                        browser.sdk_output = dispatched.arguments["sdk"] == 1
                            && dispatched.arguments["measurement"]["driver"]["kind"] != "capture";
                    }
                    Ok(backend)
                }
                Self::Native(plan) => plan.prepare_backend(area),
            },
        )
    }
}
