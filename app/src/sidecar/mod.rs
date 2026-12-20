//! shared project operations, bindings and durable worker coordination.
mod admin;
mod binding;
mod contribution;
mod control;
mod evidence;
mod execution;
mod guide;
mod host;
mod import;
mod jobs;

mod profile;
#[cfg(test)]
#[path = "../../../tests/support/python.rs"]
mod python;
mod reply;
mod server;
mod state;
mod tools;
mod workspace;

use hunin_core::project::Project;
use reply::complete;
pub use reply::{MAX_BYTES, error, tool_error};
use serde_json::{Value, json};
use state::State;

pub use execution::{DirectProbe, Program, Record};
pub use jobs::{owner, success as trial_succeeded};
pub use server::Server;
pub use tools::{Operation, names, operations};

/// prioritize only operations that signal an existing owner.
pub fn is_live_control(args: &Value) -> bool {
    args["action"].as_str().is_some_and(control::is_live)
}

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub fn check_destination(
    settings: &std::path::Path,
    root: &std::path::Path,
    project: &str,
) -> Result<()> {
    let host = host::Config::load(Some(settings))?;
    if !host.allowed(project) || host.data_root != root {
        return Err("probe destination conflicts with the supplied host settings".into());
    }
    Ok(())
}

fn text<'a>(a: &'a Value, k: &str) -> Result<&'a str> {
    a[k].as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| format!("missing {k}").into())
}
fn only(a: &Value, fields: &str) -> Result<()> {
    for k in a.as_object().ok_or("expected object")?.keys() {
        if !fields.split_whitespace().any(|s| s == k) {
            return Err(format!("unexpected field {k}").into());
        }
    }
    Ok(())
}

fn prepare(name: &str, args: &mut Value) -> Result<Option<Value>> {
    let read = tools::validate(name, args)?;
    if name == "hunin_guide" {
        return Ok(Some(complete(guide::guide(args)?)));
    }
    if !read && name != "hunin_publish" && args.get("request_id").is_none() {
        args["request_id"] = json!(Project::new_id()?);
        let mut failure = tool_error(
            "request_id_required",
            "retain and submit these exact arguments before execution",
        );
        failure["next"] = json!({"name":name,"arguments":args});
        return Ok(Some(failure));
    }
    Ok(None)
}

pub fn config() -> Result<Option<std::path::PathBuf>> {
    if let Some(path) = std::env::var_os("HUNIN_CONFIG") {
        return Ok(Some(path.into()));
    }
    let path = std::env::home_dir()
        .ok_or("cannot find user home. specify an explicit configuration path and data_root")?
        .join(".config/hunin/config.json");
    // only an absent default selects built-ins. a dangling link is a broken configuration.
    match std::fs::symlink_metadata(&path) {
        Ok(_) => Ok(Some(path)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn prepare_has_no_effect() {
        let err = prepare(
            "hunin_measure",
            &mut json!({"project":{},"intent":{"kind":"method"}}),
        )
        .unwrap()
        .unwrap();
        assert_eq!(err["error"]["code"], "request_id_required");
        assert_eq!(
            err["next"]["arguments"]["request_id"]
                .as_str()
                .unwrap()
                .len(),
            32
        );
        assert!(
            prepare(
                "hunin_measure",
                &mut json!({"project":{},"intent":{},"dry_run":true})
            )
            .is_err()
        );
    }
    #[test]
    fn bundled_guides_without_a_store() {
        for language in [
            "typescript",
            "javascript",
            "python",
            "ruby",
            "php",
            "go",
            "rust",
            "java",
            "c",
            "cpp",
            "browser",
            "csharp",
        ] {
            let r = prepare("hunin_guide", &mut json!({"language":language}))
                .unwrap()
                .unwrap();
            assert_eq!(r["data"]["bundle"].as_str().unwrap().len(), 64);
            assert!(r.to_string().len() <= 4096);
        }
    }
}
