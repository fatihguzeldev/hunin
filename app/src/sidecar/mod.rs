//! mcp argument and result boundary. local integration settings select the project store and drivers.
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
mod numbers;
#[cfg(test)]
#[path = "../../tests/support/python.rs"]
mod python;
mod reply;
mod server;
mod state;
mod tools;
mod workspace;

use hunin_core::project::Project;
use reply::{complete, error, render, tool_error};
use serde_json::{Value, json};
use state::State;

pub use jobs::owner;
pub use execution::{Program, Record};
pub use server::Server;
pub use tools::{list, names};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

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
    numbers::decode(args)?;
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
            assert!(render(r).get("structuredContent").is_none());
        }
    }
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
