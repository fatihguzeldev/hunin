use super::{Backend, BeginCapture, BrowserCapturePlan, prepare_capture};
use crate::Error;
use hunin_core::{
    control::{Action, Controller, RequestId},
    project::{Project, Reference},
};
use hunin_runtimes::RuntimeKind;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

pub struct CapturePlan {
    pub request: RequestId,
    pub run: Reference,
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
    let cache = hunin_runtimes::prepared::BuildCache::for_project(&project);
    begin_with_cache(project, plan, &cache)
}

pub fn begin_with_cache(
    project: Project,
    plan: CapturePlan,
    cache: &hunin_runtimes::prepared::BuildCache,
) -> Result<BeginCapture, Error> {
    begin_runtime(project, plan, None, Some(cache))
}

/// run an existing python file as `__main__` with its normal arguments and project directory.
pub fn begin_python_script(
    project: Project,
    plan: CapturePlan,
    working_directory: &Path,
    arguments: &[String],
) -> Result<BeginCapture, Error> {
    if !matches!(plan.runtime, RuntimeKind::CPython | RuntimeKind::PyPy)
        || !working_directory.is_absolute()
    {
        return Err(Error::Invalid(
            "Python script capture needs a Python runtime and an absolute working directory",
        ));
    }
    begin_runtime(project, plan, Some((working_directory, arguments)), None)
}

fn begin_runtime(
    project: Project,
    plan: CapturePlan,
    python_script: Option<(&Path, &[String])>,
    cache: Option<&hunin_runtimes::prepared::BuildCache>,
) -> Result<BeginCapture, Error> {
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
    if let Some((directory, arguments)) = python_script {
        intent["python_script"] = json!({"working_directory":directory,"arguments":arguments});
    }
    let mut artifacts = vec![
        ("executable", plan.executable.clone()),
        ("workload", plan.workload.clone()),
    ];
    if let Some(extension) = &plan.xdebug_extension {
        artifacts.push(("xdebug", extension.clone()));
    }
    begin_with(
        project,
        &plan.request,
        &plan.run,
        intent,
        artifacts,
        |area| Backend::runtime(&plan, area, python_script, cache),
    )
}

pub fn begin_browser(project: Project, plan: BrowserCapturePlan) -> Result<BeginCapture, Error> {
    if ![&plan.browser, &plan.node, &plan.workload]
        .iter()
        .all(|path| path.is_absolute())
    {
        return Err(Error::Invalid(
            "browser capture needs absolute executable and workload paths",
        ));
    }
    let mut intent = json!({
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
    // older requests included the script fields for every browser. preserve their
    // exact identity on retry without adding those fields to new profiler runs.
    let with_scripts = match Controller::new(project.clone()).lookup(&plan.request) {
        Ok(previous) => previous.arguments.get("safari_scripts").is_some(),
        Err(hunin_core::project::Error::NotFound(_)) => false,
        Err(error) => return Err(error.into()),
    };
    #[cfg(target_os = "macos")]
    let with_scripts = with_scripts
        || plan.kind == hunin_runtimes::browser::BrowserKind::Safari
        || !plan.safari_scripts.is_empty()
        || plan.babel_root.is_some()
        || plan.babel_node.is_some();
    if with_scripts {
        #[cfg(target_os = "macos")]
        let (scripts, root, node) = (&plan.safari_scripts, &plan.babel_root, &plan.babel_node);
        #[cfg(not(target_os = "macos"))]
        let (scripts, root, node) = (Vec::<PathBuf>::new(), None::<PathBuf>, None::<PathBuf>);
        intent["safari_scripts"] = json!(scripts);
        intent["babel_root"] = json!(root);
        intent["babel_node"] = json!(node);
        intent["ownership"] = json!(
            "owned observer process group or job; shared Safari application remains borrowed; resource scope does not imply page cpu ownership"
        );
    }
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
    begin_with(
        project,
        &plan.request,
        &plan.run,
        intent,
        artifacts,
        |area| Backend::browser(&plan, area),
    )
}

pub(super) fn begin_with(
    project: Project,
    request: &RequestId,
    run: &Reference,
    intent: Value,
    artifacts: Vec<(&str, PathBuf)>,
    prepare: impl FnOnce(&Path) -> Result<Backend, Error>,
) -> Result<BeginCapture, Error> {
    let controller = Controller::new(project.clone());
    let accepted = controller.accept(request, run, Action::Launch, intent)?;
    if !accepted.newly_accepted {
        return Ok(BeginCapture::Existing(Box::new(accepted.outcome)));
    }
    let dispatched = controller.dispatch(request)?;
    prepare_capture(project, &controller, &dispatched, None, artifacts, prepare)
        .map(|capture| BeginCapture::Started(Box::new(capture)))
}
