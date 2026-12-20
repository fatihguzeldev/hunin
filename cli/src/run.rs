use super::{Path, PathBuf, Result, Value, json};
use hunin_app::{
    direct::NativeCommand,
    probe::{ProbePlan, read},
};
use hunin_core::project::Project;
use serde::Deserialize;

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

pub(super) fn execute(
    path: &Path,
    input: String,
    key: Option<String>,
    quiet: bool,
    project_id: Option<&str>,
    settings: Option<&Path>,
) -> Result<Value> {
    let config: Config = serde_json::from_slice(&std::fs::read(path)?)?;
    if !config.data_root.is_absolute() {
        return Err("expected an absolute data_root".into());
    }
    if project_id.is_some_and(|id| id != config.project) {
        return Err("selected project conflicts with the probe project".into());
    }
    if let Some(path) = settings {
        hunin_app::sidecar::check_destination(path, &config.data_root, &config.project)?;
    }
    let project = Project::create(config.data_root, &config.project)?;
    let binding = project.binding();
    let key = match key {
        Some(key) => key,
        None => Project::new_id()?,
    };
    if !quiet {
        eprintln!(
            "{}",
            json!({"project":binding,"request_id":key,"input":input})
        );
    }
    let outcome = match config.probe {
        Plan::Sdk(plan) => plan.measure(&project, binding, key, input)?,
        Plan::Native(plan) => plan.measure(&project, binding, key, input)?,
    };
    Ok(read(&project, &outcome.run.id, None, None)?)
}
