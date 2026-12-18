use super::numbers;
use hunin_core::project::Error;
use serde_json::{Value, json};

pub(super) const MAX_BYTES: usize = 64 * 1024;

pub(super) fn complete(data: Value) -> Value {
    json!({"status":"complete","data":data})
}
pub(super) fn tool_error(code: &str, message: &str) -> Value {
    json!({"status":"error","error":{"code":code,"message":message,"commit":"none"}})
}

fn unavailable() -> Value {
    tool_error("unavailable", "unavailable in this host or project")
}

fn invalid(field: &[Value], message: &str) -> Value {
    let mut v = tool_error("invalid_argument", message);
    v["error"]["field"] = json!(field);
    v
}

pub(super) fn error(e: Box<dyn std::error::Error>) -> Value {
    if let Some(err) = e.downcast_ref::<crate::needs::Invalid>() {
        return invalid(&err.field, &err.message);
    }
    let message = e.to_string();
    match e.downcast_ref::<Error>() {
        Some(Error::RecordField {
            row,
            path,
            expected,
            ..
        }) => {
            let mut field = vec![
                json!("details"),
                json!("records"),
                json!(row),
                json!("payload"),
            ];
            field.extend_from_slice(path);
            return invalid(&field, &format!("expected {expected}"));
        }
        Some(Error::ForeignProject | Error::NotFound(_)) => return unavailable(),
        Some(Error::Conflict(_)) => return tool_error("conflict", &message),
        Some(Error::Limit(_)) => return tool_error("limit", &message),
        Some(Error::Closed) => return tool_error("closed", &message),
        _ => (),
    }
    if message.contains("denied")
        || message.contains("foreign project")
        || message.contains("not found")
        || message.contains("unavailable")
    {
        return unavailable();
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
    tool_error(code, &message)
}

fn oversized(v: &Value) -> Value {
    let mut small = tool_error(
        "limit",
        "reply exceeds 64 KiB. Narrow the selection or retrieve the receipt.",
    );
    if let Some(id) = v["receipt"]["request_id"].as_str() {
        let commit = match v["status"].as_str() {
            Some("error") => v["error"]["commit"].as_str().unwrap_or("unknown"),
            Some("uncertain" | "pending") => "unknown",
            _ => "confirmed",
        };
        small["error"]["commit"] = json!(commit);
        small["request_id"] = json!(id);
    }
    small
}

pub(super) fn render(mut v: Value) -> Value {
    let text = numbers::encode(&mut v).ok().map(|()| v.to_string());
    let (is_error, text) = match text {
        Some(text) if text.len() <= MAX_BYTES => (v["status"] == "error", text),
        _ => (true, oversized(&v).to_string()),
    };
    json!({"isError":is_error,"content":[{"type":"text","text":text}]})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn field_names_cannot_reclassify_invalid_input() {
        for key in ["denied", "limit", "busy", "not found", "conflict"] {
            let err =
                super::super::tools::validate("hunin_find", &json!({(key):true})).unwrap_err();
            let reply = error(err);
            assert_eq!(reply["error"]["code"], "invalid_argument");
            assert_eq!(reply["error"]["field"], json!([key]));
        }
        assert_eq!(
            error(Error::Conflict("limit".into()).into())["error"]["code"],
            "conflict"
        );
        assert_eq!(error(Error::ForeignProject.into()), error("denied".into()));
    }

    #[test]
    fn truncation_retains_lookup_identity_and_commit_certainty() {
        for (status, expected) in [
            ("committed", "confirmed"),
            ("pending", "unknown"),
            ("uncertain", "unknown"),
            ("error", "none"),
        ] {
            let mut reply = tool_error("invalid_argument", "test");
            reply["status"] = json!(status);
            reply["receipt"] = json!({"request_id":"K"});
            reply["data"] = json!("x".repeat(MAX_BYTES));
            let wire = render(reply);
            assert_eq!(wire["isError"], true);
            let text = wire["content"][0]["text"].as_str().unwrap();
            assert!(text.len() <= MAX_BYTES);
            let v: Value = serde_json::from_str(text).unwrap();
            assert_eq!(v["request_id"], "K");
            assert_eq!(v["error"]["code"], "limit");
            assert_eq!(v["error"]["commit"], expected);
        }
    }
}
