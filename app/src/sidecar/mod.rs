//! MCP argument and result boundary. Hosts supply project access and effect policy.
mod jobs;
mod server;
pub use jobs::owner;
pub use server::Server;
mod admin;
mod binding;
mod execution;
mod host;
mod workspace;
use state::State;
mod control;
mod evidence;
mod guide;
mod import;
mod numbers;
mod state;
mod tools;
use hunin_core::project::Project;
use serde_json::{Value, json};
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
fn complete(data: Value) -> Value {
    json!({"status":"complete","data":data})
}
fn tool_error(code: &str, message: &str) -> Value {
    json!({"status":"error","error":{"code":code,"message":message,"commit":"none"}})
}

fn error(e: Box<dyn std::error::Error>) -> Value {
    if let Some(hunin_core::project::Error::RecordField {
        row,
        path,
        expected,
        ..
    }) = e.downcast_ref::<hunin_core::project::Error>()
    {
        let mut field = vec![
            json!("details"),
            json!("records"),
            json!(row),
            json!("payload"),
        ];
        field.extend_from_slice(path);
        let mut v = tool_error("invalid_argument", &format!("expected {expected}"));
        v["error"]["field"] = json!(field);
        return v;
    }
    let message = e.to_string();
    if message.contains("denied")
        || message.contains("foreign project")
        || message.contains("not found")
        || message.contains("unavailable")
    {
        return tool_error("unavailable", "unavailable in this host or project");
    }
    let code = [
        "binding_required",
        "stale_binding",
        "conflict",
        "busy",
        "limit",
        "closed",
        "unconfirmed",
    ]
    .into_iter()
    .find(|c| message.contains(c))
    .unwrap_or("invalid_argument");
    let mut v = tool_error(code, &message);
    if let Some(err) = e.downcast_ref::<crate::needs::Invalid>() {
        v["error"]["field"] = json!(err.field)
    }
    v
}

fn render(mut v: Value) -> Value {
    if numbers::encode(&mut v).is_err() || v.to_string().len() > 65536 {
        let mut small = tool_error(
            "limit",
            "reply exceeds 64 KiB. Narrow the selection or retrieve the receipt.",
        );
        if let Some(id) = v.get("receipt").and_then(|r| r.get("request_id")) {
            small["error"]["commit"] = json!("confirmed");
            small["request_id"] = id.clone();
        }
        v = small;
    }
    json!({"isError":v["status"]=="error","content":[{"type":"text","text":v.to_string()}]})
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
