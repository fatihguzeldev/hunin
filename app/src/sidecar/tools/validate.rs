use super::{Result, actions, find};
use serde_json::{Value, json};

pub(in crate::sidecar) fn validate(name: &str, args: &Value) -> Result<bool> {
    let tool = find(name)?;

    for k in tool.required.split_whitespace() {
        if args.get(k).is_none_or(Value::is_null) {
            return Err(bad(k, format!("missing {k}")));
        }
    }
    for (k, v) in args.as_object().ok_or("expected object")? {
        if !tool.keys().any(|key| key == k) {
            return Err(bad(k, format!("unexpected field {k}")));
        }
        let spec = tool.field(k);
        let invalid = match spec["type"].as_str() {
            Some("string") => v.as_str().is_none_or(|s| {
                s.trim().is_empty()
                    || s.contains(char::is_control)
                        && !matches!(k.as_str(), "text" | "population" | "boundary")
            }),
            Some("integer") => v.as_u64().is_none_or(|x| x > 2000),
            Some("array") => !v.is_array(),
            Some("object") => !v.is_object(),
            Some("boolean") => !v.is_boolean(),
            _ => false,
        };
        if let Some(choices) = spec["enum"].as_array()
            && !choices.contains(v)
        {
            return Err(bad(k, format!("expected one of {}", spec["enum"])));
        }
        if invalid {
            return Err(bad(k, format!("invalid {k}")));
        }
    }
    if let Some(id) = args["request_id"].as_str()
        && !hunin_core::control::is_sidecar_request_id(id)
    {
        return Err(bad(
            "request_id",
            "expected 32 lowercase hexadecimal characters".into(),
        ));
    }
    if let Some(action) = tool.action(args)? {
        let branch = actions::branch(name, action)?;
        if let Some(details) = args.get(branch.key) {
            let allowed = branch
                .required
                .split_whitespace()
                .chain(branch.optional.split_whitespace())
                .collect::<Vec<_>>();
            for key in details.as_object().ok_or("expected object")?.keys() {
                if !allowed.contains(&key.as_str()) {
                    return Err(crate::needs::Invalid {
                        field: vec![json!(branch.key), json!(key)],
                        message: format!("unexpected {} field {key}", branch.key),
                    }
                    .into());
                }
            }
            for key in branch.required.split_whitespace() {
                if details.get(key).is_none()
                    && (name != "hunin_measure" || args.get("request_id").is_some())
                {
                    return Err(crate::needs::Invalid {
                        field: vec![json!(branch.key), json!(key)],
                        message: format!("missing {key}"),
                    }
                    .into());
                }
            }
        } else if !branch.required.is_empty()
            && !(name == "hunin_save"
                && matches!(action, "note" | "question")
                && args.get("text").is_some())
            && !(name == "hunin_open"
                && action == "delivery"
                && args["lookup"].get("delivery").is_some())
        {
            return Err(bad(branch.key, format!("expected {}", branch.key)));
        }
        if name == "hunin_configure" && action != "create_project" && args.get("project").is_none()
        {
            return Err(bad("project", "missing project".into()));
        }
    }
    Ok(tool.read)
}

fn bad(field: &str, message: String) -> Box<dyn std::error::Error> {
    crate::needs::Invalid {
        field: vec![json!(field)],
        message,
    }
    .into()
}
