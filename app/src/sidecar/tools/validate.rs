use super::{
    Result, actions, find,
    schema::{MAX_CONTROLS, MAX_WAIT_MS},
};
use serde_json::{Value, json};

fn valid_controls(value: &Value) -> bool {
    let Some(items) = value.as_array().filter(|v| v.len() <= MAX_CONTROLS) else {
        return false;
    };
    let mut seen = std::collections::BTreeSet::new();
    items
        .iter()
        .all(|v| v.as_str().is_some_and(|key| seen.insert(key)))
}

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
        let invalid = match k.as_str() {
            "selector" => hunin_core::knowledge::retrieval::validate_selector(v).is_err(),
            "controls" => !valid_controls(v),
            "baseline" | "changed" => !v.is_array() && !v.is_object(),
            _ => match spec["type"].as_str() {
                Some("string") => v.as_str().is_none_or(|s| {
                    s.trim().is_empty()
                        || s.contains(char::is_control)
                            && !matches!(k.as_str(), "text" | "population" | "boundary")
                }),
                Some("integer") => v.as_u64().is_none_or(|x| x > MAX_WAIT_MS),
                Some("array") => !v.is_array(),
                Some("object") => !v.is_object(),
                Some("boolean") => !v.is_boolean(),
                _ => false,
            },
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
        if name == "hunin_control"
            && args.get("wait_ms").is_some()
            && !crate::sidecar::control::is_live(action)
        {
            return Err(bad(
                "wait_ms",
                "only live controls can wait for acknowledgment".into(),
            ));
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn rejected(name: &str, args: &Value, field: &str) {
        let error = validate(name, args)
            .unwrap_err()
            .downcast::<crate::needs::Invalid>()
            .unwrap();
        assert_eq!(error.field, [json!(field)]);
    }

    #[test]
    fn compare_enforces_both_arm_shapes_and_distinct_bounded_controls() {
        let mut args = json!({"quantity":"duration","baseline":[],"changed":{}});
        for key in ["baseline", "changed"] {
            let mut invalid = args.clone();
            invalid[key] = json!("R");
            rejected("hunin_compare", &invalid, key);
        }
        for invalid in [json!(["a", "a"]), json!([1]), json!(false)] {
            args["controls"] = invalid;
            rejected("hunin_compare", &args, "controls");
        }
        args["controls"] = json!((0..MAX_CONTROLS).map(|i| i.to_string()).collect::<Vec<_>>());
        validate("hunin_compare", &args).unwrap();
        args["controls"]
            .as_array_mut()
            .unwrap()
            .push(json!("extra"));
        rejected("hunin_compare", &args, "controls");
    }

    #[test]
    fn find_checks_selector_shape_before_project_selection() {
        for kind in hunin_core::knowledge::retrieval::SELECTOR_KINDS {
            validate("hunin_find", &json!({"selector":{"kind":kind,"key":"x"}})).unwrap();
        }
        for selector in [
            json!({"kind":"test"}),
            json!({"kind":"other","key":"x"}),
            json!({"kind":"test","key":"x","extra":1}),
        ] {
            rejected("hunin_find", &json!({"selector":selector}), "selector");
        }
    }
}
